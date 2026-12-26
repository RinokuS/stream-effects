mod config;
pub(crate) mod donations;
mod protocol;
pub mod sandbox;
use crate::{Error, Inbound, PlatformFact, Profile, Reply, Request, runtime::Network};
use config::Auth;
pub use config::Config;
pub(crate) use config::valid;
use futures_util::{SinkExt, StreamExt};
use protocol::{LIMIT, TYPES};
pub use protocol::{action, decode};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::{Duration, Instant, sleep, sleep_until, timeout},
};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Error as WsError, Message, Utf8Bytes, protocol::WebSocketConfig},
};

const WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq)]
pub enum Fault {
    Access,
    Lost,
    Schema,
}

pub enum Notice {
    TestIgnored,
    Version(String),
    Subscribed { complete: bool, actions: bool },
    Event(Inbound),
    Reconnecting,
}

struct Connection<S> {
    ws: WebSocketStream<S>,
    epoch: u64,
    seq: u64,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Connection<S> {
    async fn receive(&mut self, waiting_pong: bool) -> Result<Option<Value>, Fault> {
        self.text(waiting_pong)
            .await?
            .map(|t| serde_json::from_str(&t).map_err(|_| Fault::Schema))
            .transpose()
    }

    async fn text(&mut self, waiting_pong: bool) -> Result<Option<Utf8Bytes>, Fault> {
        loop {
            match self.ws.next().await {
                Some(Ok(Message::Text(t))) if t.len() <= LIMIT => return Ok(Some(t)),
                Some(Ok(Message::Ping(_))) => self.ws.flush().await.map_err(|_| Fault::Lost)?,
                Some(Ok(Message::Pong(data))) if waiting_pong && data.is_empty() => {
                    return Ok(None);
                }
                Some(Ok(Message::Pong(_))) => {}
                Some(Ok(Message::Close(_))) => {
                    let _ = self.ws.flush().await;
                    return Err(Fault::Lost);
                }
                _ => return Err(Fault::Lost),
            }
        }
    }

    async fn query(&mut self, q: Value) -> Result<Value, Fault> {
        self.query_with_events(q, |_| Ok(())).await
    }

    async fn query_with_events(
        &mut self,
        mut q: Value,
        mut event: impl FnMut(Value) -> Result<(), Fault>,
    ) -> Result<Value, Fault> {
        self.seq += 1;
        let id = format!("{}-{}", self.epoch, self.seq);
        q["id"] = json!(id);
        timeout(WAIT, async {
            self.ws
                .send(Message::Text(q.to_string().into()))
                .await
                .map_err(|_| Fault::Lost)?;
            loop {
                let v = self.receive(false).await?.ok_or(Fault::Schema)?;
                if v.get("event").is_some() {
                    event(v)?;
                } else if v["id"] == id {
                    return if v["status"] == "ok" {
                        Ok(v)
                    } else {
                        Err(Fault::Access)
                    };
                }
            }
        })
        .await
        .map_err(|_| Fault::Lost)?
    }
}

fn types(v: &Value) -> Vec<&'static str> {
    let e = &v["events"];
    let list = e
        .get("Twitch")
        .or_else(|| e.get("twitch"))
        .and_then(Value::as_array);
    TYPES
        .into_iter()
        .filter(|t| list.is_some_and(|a| a.iter().any(|v| v == t)))
        .collect()
}

async fn login<S: AsyncRead + AsyncWrite + Unpin>(
    link: &mut Connection<S>,
    auth: &Auth,
    password: Option<&str>,
    version_notice: impl FnOnce(&str),
) -> Result<(), Fault> {
    let hello = timeout(WAIT, link.receive(false))
        .await
        .map_err(|_| Fault::Lost)??
        .ok_or(Fault::Schema)?;
    let version = hello["info"]["version"]
        .as_str()
        .filter(|v| {
            v.len() <= 32
                && v.split('.').count() >= 2
                && v.split('.')
                    .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .ok_or(Fault::Schema)?;
    if hello["request"] != "Hello" {
        return Err(Fault::Schema);
    }
    version_notice(version);
    match (auth, hello.get("authentication")) {
        (Auth::Required, Some(auth)) => {
            let salt = auth["salt"]
                .as_str()
                .filter(|s| valid(s))
                .ok_or(Fault::Access)?;
            let challenge = auth["challenge"]
                .as_str()
                .filter(|s| valid(s))
                .ok_or(Fault::Access)?;
            let secret = password.filter(|p| !p.is_empty()).ok_or(Fault::Access)?;
            link.query(json!({"request":"Authenticate","authentication":protocol::response(secret,salt,challenge)})).await?;
        }
        (Auth::Disabled, None) => {}
        _ => return Err(Fault::Access),
    }
    Ok(())
}

async fn subscribe<S: AsyncRead + AsyncWrite + Unpin>(
    link: &mut Connection<S>,
    c: &Config,
    password: Option<&str>,
    emit: &mut impl FnMut(Notice),
    event: impl FnMut(Value) -> Result<(), Fault>,
) -> Result<bool, Fault> {
    login(link, &c.auth, password, |v| emit(Notice::Version(v.into()))).await?;
    let b = link.query(json!({"request":"GetBroadcaster"})).await?;
    let id = &b["platforms"]["twitch"]["broadcastUserId"];
    if !b["connected"]
        .as_array()
        .is_some_and(|a| a.iter().any(|p| p == "twitch"))
        || !(id == &c.broadcaster_id
            || id
                .as_u64()
                .is_some_and(|n| n.to_string() == c.broadcaster_id))
    {
        return Err(Fault::Access);
    }
    let available = types(&link.query(json!({"request":"GetEvents"})).await?);
    if available.is_empty() {
        return Err(Fault::Schema);
    }
    let mut actions = false;
    if let Some(expected) = &c.actions {
        let list = link.query(json!({"request":"GetActions"})).await?;
        actions = list["actions"].as_array().is_some_and(|a| {
            expected
                .ids()
                .iter()
                .all(|id| a.iter().any(|v| v["id"] == *id && v["enabled"] == true))
        });
    }
    let accepted = types(
        &link
            .query_with_events(
                json!({"request":"Subscribe","events":{"Twitch":available}}),
                event,
            )
            .await?,
    );
    let subscribed: Vec<_> = available
        .into_iter()
        .filter(|t| accepted.contains(t))
        .collect();
    if subscribed.is_empty() {
        return Err(Fault::Schema);
    }
    emit(Notice::Subscribed {
        complete: subscribed.len() == 2,
        actions,
    });
    Ok(subscribed.len() == 2 && actions)
}

pub async fn observe<S: AsyncRead + AsyncWrite + Unpin>(
    ws: WebSocketStream<S>,
    c: &Config,
    password: Option<&str>,
    epoch: u64,
    mut emit: impl FnMut(Notice),
) -> Result<(), Fault> {
    let mut link = Connection { ws, epoch, seq: 0 };
    let event = |v: Value, emit: &mut dyn FnMut(Notice)| -> Result<(), Fault> {
        if protocol::test_event(&v) {
            emit(Notice::TestIgnored);
        } else if v.get("event").is_some()
            && let Some(PlatformFact::Event(e)) =
                protocol::decode_value(&v, c, false).map_err(|_| Fault::Schema)?
        {
            emit(Notice::Event(e))
        }
        Ok(())
    };
    let mut early = Vec::new();
    subscribe(&mut link, c, password, &mut emit, |v| {
        if early.len() >= 64 {
            return Err(Fault::Lost);
        }
        event(v, &mut |n| early.push(n))
    })
    .await?;
    for n in early {
        emit(n);
    }
    listen(&mut link, |text| {
        event(
            serde_json::from_str(text).map_err(|_| Fault::Schema)?,
            &mut emit,
        )
    })
    .await
}

async fn listen<S: AsyncRead + AsyncWrite + Unpin>(
    link: &mut Connection<S>,
    mut event: impl FnMut(&str) -> Result<(), Fault>,
) -> Result<(), Fault> {
    loop {
        match timeout(Duration::from_secs(15), link.text(false)).await {
            Ok(frame) => event(&frame?.ok_or(Fault::Schema)?)?,
            Err(_) => timeout(WAIT, async {
                link.ws
                    .send(Message::Ping(Default::default()))
                    .await
                    .map_err(|_| Fault::Lost)?;
                while let Some(v) = link.text(true).await? {
                    event(&v)?
                }
                Ok::<_, Fault>(())
            })
            .await
            .map_err(|_| Fault::Lost)??,
        }
    }
}

// До квалификации реального профиля отправка доступна только на паре в памяти.
async fn process(
    ws: WebSocketStream<tokio::io::DuplexStream>,
    c: &Config,
    net: &mut Network,
    epoch: u64,
    profile: Profile,
    mut read: impl FnMut(&Request) -> Reply,
) -> Result<(), Fault> {
    let mut link = Connection { ws, epoch, seq: 0 };
    let decode = |v: &Value| protocol::decode_value(v, c, true).map_err(|_| Fault::Schema);
    let mut early = Vec::new();
    if profile == Profile::Unavailable
        || !subscribe(&mut link, c, None, &mut |_| {}, |v| {
            if early.len() >= 64 {
                return Err(Fault::Lost);
            }
            if let Some(e) = decode(&v)? {
                early.push(e);
            }
            Ok(())
        })
        .await?
    {
        return Err(Fault::Access);
    }
    let fact = |net: &Network, f| net.fact(epoch, f).then_some(()).ok_or(Fault::Lost);
    fact(net, PlatformFact::Subscribed(profile))?;
    for event in early {
        fact(net, event)?;
    }
    let mut pending = std::collections::HashMap::new();
    let mut ping = false;
    let idle = Duration::from_secs(15);
    let mut deadline = Instant::now() + idle;
    loop {
        if net.expired(epoch) {
            return Err(Fault::Lost);
        }
        tokio::select! {
            biased;
            _ = sleep_until(deadline) => {
                if ping { return Err(Fault::Lost); }
                ping=true;
                deadline=Instant::now()+WAIT;
                timeout(WAIT, link.ws.send(Message::Ping(Default::default()))).await.map_err(|_|Fault::Lost)?.map_err(|_|Fault::Lost)?;
            }
            frame = link.receive(ping) => {
                if let Some(v) = frame? {
                    if v.get("event").is_some() {
                        if let Some(e) = decode(&v)? { fact(net,e)?; }
                    } else if let Some(id) = v["id"].as_str().and_then(|id| pending.remove(id)) {
                        if v["status"] != "ok" { return Err(Fault::Access); }
                        fact(net,PlatformFact::Reply(id,Reply::Accepted))?;
                    }
                } else { ping=false; }
                if !ping { deadline=Instant::now()+idle; }
            }
            request = net.request() => {
                let Some(q) = request else { return Ok(()); };
                if q.epoch != epoch || net.expired(epoch) { return Err(Fault::Lost); }
                if matches!(q.request,Request::ReadPause|Request::Pending(_)|Request::Read(_)|Request::Boundary) {
                    fact(net,PlatformFact::Reply(q.id,read(&q.request)))?;
                } else {
                    let mut v = action(c,profile,&q).ok_or(Fault::Access)?;
                    if pending.len() >= 64 { return Err(Fault::Lost); }
                    // Счётчик запросов входа не совпадает с локальным счётчиком Cycle.
                    link.seq+=1;
                    let id = format!("{epoch}-{}",link.seq);
                    v["id"]=json!(id);
                    pending.insert(id,q.id);
                    timeout(WAIT,link.ws.send(Message::Text(v.to_string().into()))).await.map_err(|_|Fault::Lost)?.map_err(|_|Fault::Lost)?;
                }
            }
        }
    }
}

fn socket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(LIMIT))
        .max_frame_size(Some(LIMIT))
}

async fn connect(port: std::num::NonZeroU16) -> Result<WebSocketStream<TcpStream>, Fault> {
    timeout(WAIT, async {
        let tcp = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port.get()))
            .await
            .map_err(|_| Fault::Lost)?;
        client_async_with_config(
            format!("ws://127.0.0.1:{port}/"),
            tcp,
            Some(socket_config()),
        )
        .await
        .map(|(ws, _)| ws)
        .map_err(|error| match error {
            WsError::Http(response) if matches!(response.status().as_u16(), 401 | 403) => {
                Fault::Access
            }
            _ => Fault::Lost,
        })
    })
    .await
    .map_err(|_| Fault::Lost)?
}

fn password() -> Result<String, Error> {
    std::env::var("STREAMERBOT_WS_PASSWORD")
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Задайте STREAMERBOT_WS_PASSWORD".into())
}

pub(crate) async fn probe(c: Config, mut emit: impl FnMut(Notice)) -> Result<(), Error> {
    let password = if c.auth == Auth::Required {
        Some(password()?)
    } else {
        None
    };
    let mut delay = 1;
    for epoch in 1.. {
        let result = match connect(c.port).await {
            Ok(ws) => {
                observe(ws, &c, password.as_deref(), epoch, |n| {
                    if matches!(n, Notice::Subscribed { .. }) {
                        delay = 1
                    }
                    emit(n)
                })
                .await
            }
            Err(error) => Err(error),
        };
        match result {
            Err(Fault::Access) => {
                return Err("Проверьте аутентификацию, канал и права; повтор отключён".into());
            }
            Err(Fault::Schema) => {
                return Err("Проверьте версию, подписки и поля событий; приём закрыт".into());
            }
            _ => {}
        }
        emit(Notice::Reconnecting);
        sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(30);
    }
    unreachable!()
}
