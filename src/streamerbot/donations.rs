use super::{AsyncRead, AsyncWrite, Auth, Connection, Fault, WebSocketStream, listen, login};
use crate::Error;
use serde::Deserialize;
use serde_json::json;
use std::num::NonZeroU16;
use tokio::{
    sync::oneshot,
    time::{Duration, sleep},
};

pub(crate) async fn probe(quit: oneshot::Receiver<()>) -> Result<(), Error> {
    let config = std::fs::read(".local/donations/config.json").map_err(|_| CONFIG_ERROR)?;
    let port = port(&config)?;
    watch(|| super::connect(port), &super::password()?, quit).await
}

async fn watch<S, F>(
    mut connect: impl FnMut() -> F,
    password: &str,
    mut quit: oneshot::Receiver<()>,
) -> Result<(), Error>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: Future<Output = Result<WebSocketStream<S>, Fault>>,
{
    let mut delay = 1;
    for epoch in 1.. {
        let mut delivered = false;
        let session = async {
            let mut link = Connection {
                ws: connect().await?,
                epoch,
                seq: 0,
            };
            login(&mut link, &Auth::Required, Some(password), |v| {
                println!("Streamer.bot {v}")
            })
            .await?;
            let reply = link
                .query(json!({"request":"Subscribe","events":{"General":["Custom"]}}))
                .await?;
            let events = &reply["events"];
            if !events
                .get("General")
                .or_else(|| events.get("general"))
                .and_then(serde_json::Value::as_array)
                .is_some_and(|a| a.iter().any(|e| e == "Custom"))
            {
                return Err(Fault::Schema);
            }
            delay = 1;
            println!("Подписка General.Custom подтверждена; вызовите действие, выход: quit");
            listen(&mut link, |text| {
                if let Some(fields) = report(text) {
                    delivered = true;
                    println!("NO-GO DonationAlerts: {fields}");
                }
                Ok(())
            })
            .await
        };
        let result = tokio::select! {
            biased;
            result = session => result,
            exit = &mut quit => {
                if exit.is_ok() && delivered {
                    return Ok(());
                }
                return Err("Наблюдение не завершено: нужен отчёт и quit".into());
            }
        };
        match result {
            Err(Fault::Access) => return Err("Проверьте пароль и права; повтор отключён".into()),
            Err(Fault::Schema) => return Err("Проверьте версию и подписку General.Custom".into()),
            _ => {}
        }
        eprintln!("Нет связи, результат сброшен; переподключение через {delay} с");
        tokio::select! {
            _ = &mut quit => return Err("Нет текущего отчёта".into()),
            _ = sleep(Duration::from_secs(delay)) => {}
        }
        delay = (delay * 2).min(30);
    }
    unreachable!()
}

const CONFIG_ERROR: &str = "Проверьте .local/donations/config.json";

fn port(bytes: &[u8]) -> Result<NonZeroU16, Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Config {
        port: NonZeroU16,
    }
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(CONFIG_ERROR.into());
    }
    Ok(serde_json::from_slice::<Config>(bytes)
        .map_err(|_| CONFIG_ERROR)?
        .port)
}

// flatten требует объект: обычный derive(Deserialize) допускает и массив по позиции.
type Extra = std::collections::HashMap<String, serde::de::IgnoredAny>;

#[derive(Deserialize)]
struct Frame {
    event: Event,
    data: Data,
    #[serde(flatten)]
    _metadata: Extra,
}

#[derive(Deserialize)]
struct Event {
    source: String,
    r#type: String,
    #[serde(flatten)]
    _metadata: Extra,
}

#[derive(Deserialize)]
struct Data {
    kind: String,
    provider: String,
    amount: String,
    currency: String,
    payment_id: String,
    test_flag: String,
    #[serde(flatten)]
    extra: Extra,
}

fn report(text: &str) -> Option<String> {
    let Frame { event, data, .. } = serde_json::from_str(text).ok()?;
    let known = |s: &str| matches!(s, "present" | "missing");
    if event.source != "General"
        || event.r#type != "Custom"
        || data.kind != "stream-effects.donations.v1"
        || data.provider != "DonationAlerts"
        || !data.extra.is_empty()
        || !known(&data.amount)
        || !known(&data.currency)
        || !(known(&data.payment_id) || data.payment_id == "unmapped")
        || !(known(&data.test_flag) || data.test_flag == "unmapped")
    {
        return None;
    }
    Some(format!(
        "amount={} currency={} payment_id={} test_flag={}",
        data.amount, data.currency, data.payment_id, data.test_flag
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use tokio::{
        io::DuplexStream,
        time::{Duration, Instant},
    };
    use tokio_tungstenite::tungstenite::{Message, protocol::Role};

    type Socket = WebSocketStream<DuplexStream>;

    async fn pair() -> (Socket, Socket) {
        let (a, b) = tokio::io::duplex(8192);
        (
            Socket::from_raw_socket(a, Role::Client, Some(super::super::socket_config())).await,
            Socket::from_raw_socket(b, Role::Server, None).await,
        )
    }

    #[tokio::test]
    async fn donation_socket_limits_frame_and_reassembled_message_to_one_mib() {
        use tokio::io::AsyncWriteExt;
        use tokio_tungstenite::tungstenite::Error::Capacity;

        for fragmented in [false, true] {
            let (mut client, mut server) = pair().await;
            let send = async move {
                let stream = server.get_mut();
                // Один кадр отвергается уже по заголовку. В паре оба кадра допустимы.
                let size = 1_u64 << 20;
                stream
                    .write_all(&[if fragmented { 0x01 } else { 0x81 }, 127])
                    .await
                    .unwrap();
                stream
                    .write_u64(if fragmented { size } else { size + 1 })
                    .await
                    .unwrap();
                if fragmented {
                    stream.write_all(&vec![b'x'; size as usize]).await.unwrap();
                    stream.write_all(&[0x80, 1, b'x']).await.unwrap();
                }
            };
            let (result, ()) = tokio::join!(async move { client.next().await }, send);
            assert!(
                matches!(result, Some(Err(Capacity(_)))),
                "fragmented={fragmented}"
            );
        }
    }

    async fn send(ws: &mut Socket, v: Value) {
        ws.send(Message::Text(v.to_string().into())).await.unwrap();
    }

    async fn request(ws: &mut Socket) -> Value {
        let msg = ws.next().await.unwrap().unwrap();
        serde_json::from_str(msg.to_text().unwrap()).unwrap()
    }

    fn hello() -> Value {
        json!({"request":"Hello","info":{"version":"1.0"},"authentication":{"salt":"fake","challenge":"fake"}})
    }

    async fn subscribe(ws: &mut Socket, epoch: u64) {
        send(ws, hello()).await;
        let auth = request(ws).await;
        assert_eq!(auth["request"], "Authenticate");
        assert!(auth["authentication"].is_string());
        send(ws, frame()).await;
        send(ws, json!({"status":"ok","id":auth["id"]})).await;
        assert_eq!(
            request(ws).await,
            json!({"request":"Subscribe","events":{"General":["Custom"]},"id":format!("{epoch}-2")})
        );
        send(
            ws,
            json!({"id":"wrong","status":"ok","events":{"General":["Custom"]}}),
        )
        .await;
        send(ws, frame()).await;
    }

    async fn sync(ws: &mut Socket) {
        ws.send(Message::Ping(Default::default())).await.unwrap();
        assert!(ws.next().await.unwrap().unwrap().is_pong());
    }

    #[tokio::test(start_paused = true)]
    async fn donation_quit_requires_current_report_and_eof_never_succeeds() {
        for (valid, quit) in [(true, true), (false, true), (true, false)] {
            let (client, mut ws) = pair().await;
            let (tx, rx) = oneshot::channel();
            let mut socket = Some(client);
            let server = async move {
                subscribe(&mut ws, 1).await;
                send(
                    &mut ws,
                    json!({"id":"1-2","status":"ok","events":{"general":["Custom"]}}),
                )
                .await;
                send(
                    &mut ws,
                    json!({"event":{"source":"Twitch","type":"Custom"},"data":frame()["data"]}),
                )
                .await;
                if valid {
                    send(&mut ws, frame()).await;
                }
                sync(&mut ws).await;
                if quit {
                    tx.send(()).unwrap();
                } else {
                    drop(tx);
                }
                ws
            };
            let (result, _ws) = tokio::join!(
                watch(
                    || std::future::ready(Ok(socket.take().unwrap())),
                    "fixture",
                    rx
                ),
                server
            );
            assert_eq!(result.is_ok(), valid && quit);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn donation_refuses_unprotected_access_denial_or_incomplete_subscription_without_retry() {
        for case in ["unprotected", "denied", "incomplete"] {
            let (client, mut ws) = pair().await;
            let (_tx, rx) = oneshot::channel();
            let server = async {
                if case == "unprotected" {
                    send(&mut ws, json!({"request":"Hello","info":{"version":"1.0"}})).await;
                } else if case == "denied" {
                    send(&mut ws, hello()).await;
                    let auth = request(&mut ws).await;
                    send(
                        &mut ws,
                        json!({"status":"error","id":auth["id"],"error":"marker"}),
                    )
                    .await;
                } else {
                    subscribe(&mut ws, 1).await;
                    send(
                        &mut ws,
                        json!({"id":"1-2","status":"ok","events":{"General":[]}}),
                    )
                    .await;
                }
            };
            let mut socket = Some(client);
            let (result, _) = tokio::join!(
                watch(
                    || std::future::ready(Ok(socket.take().unwrap())),
                    "fixture",
                    rx
                ),
                server
            );
            assert!(socket.is_none());
            assert!(!result.unwrap_err().to_string().contains("marker"));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn donation_timeout_backoff_reset_and_new_session_clear_delivery() {
        let (first, mut ws) = pair().await;
        let (second, mut next) = pair().await;
        let (tx, rx) = oneshot::channel();
        let start = Instant::now();
        let mut times = vec![];
        let mut sockets = [first, second].into_iter();
        let connect = || {
            times.push(start.elapsed().as_secs());
            std::future::ready(if times.len() <= 6 {
                Err(Fault::Lost)
            } else {
                Ok(sockets.next().unwrap())
            })
        };
        let server = async {
            subscribe(&mut ws, 7).await;
            send(
                &mut ws,
                json!({"id":"7-2","status":"ok","events":{"General":["Custom"]}}),
            )
            .await;
            send(&mut ws, frame()).await;
            assert!(ws.next().await.unwrap().unwrap().is_ping());
            assert_eq!(start.elapsed().as_secs(), 76);
            subscribe(&mut next, 8).await;
            send(
                &mut next,
                json!({"id":"8-2","status":"ok","events":{"General":["Custom"]}}),
            )
            .await;
            sync(&mut next).await;
            tx.send(()).unwrap();
        };
        let (result, _) = tokio::join!(watch(connect, "fixture", rx), server);
        assert!(result.is_err());
        assert_eq!(times, [0, 1, 3, 7, 15, 31, 61, 82]);
    }

    #[tokio::test(start_paused = true)]
    async fn donation_quit_interrupts_backoff_after_hello_timeout() {
        let (client, _server) = pair().await;
        let mut socket = Some(client);
        let (tx, rx) = oneshot::channel();
        let quit = async {
            sleep(Duration::from_millis(5500)).await;
            tx.send(()).unwrap();
        };
        let (result, _) = tokio::join!(
            watch(
                || std::future::ready(Ok(socket.take().unwrap())),
                "fixture",
                rx
            ),
            quit
        );
        assert_eq!(result.unwrap_err().to_string(), "Нет текущего отчёта");
    }

    fn frame() -> Value {
        json!({
            "timeStamp":"marker",
            "event":{"source":"General","type":"Custom"},
            "data":{"kind":"stream-effects.donations.v1","provider":"DonationAlerts",
                "amount":"present","currency":"present","payment_id":"unmapped","test_flag":"unmapped"}
        })
    }

    #[test]
    fn donation_report_only_displays_four_validated_statuses() {
        let mut v = frame();
        assert_eq!(
            report(&v.to_string()).as_deref(),
            Some("amount=present currency=present payment_id=unmapped test_flag=unmapped")
        );
        v["data"]["payment_id"] = json!("present");
        v["data"]["test_flag"] = json!("missing");
        v["data"]["currency"] = json!("missing");
        assert_eq!(
            report(&v.to_string()).as_deref(),
            Some("amount=present currency=missing payment_id=present test_flag=missing")
        );
        assert!(report(&v["data"].to_string()).is_none());
        assert!(report(&json!([v["event"], v["data"]]).to_string()).is_none());
        assert!(
            report(&json!({"event":["General","Custom"],"data":v["data"]}).to_string()).is_none()
        );
        assert!(report(&json!({"event":v["event"],"data":["stream-effects.donations.v1","DonationAlerts","present","present","present","present"]}).to_string()).is_none());
        for field in v["data"].as_object().unwrap().keys() {
            let mut bad = v.clone();
            bad["data"].as_object_mut().unwrap().remove(field);
            assert!(report(&bad.to_string()).is_none());
            bad["data"][field] = json!("marker");
            assert!(report(&bad.to_string()).is_none());
        }
        for (section, key, val) in [
            ("event", "source", json!("Twitch")),
            ("event", "type", json!("Other")),
            ("data", "extra", json!("marker")),
            ("data", "test_flag", json!(false)),
            ("data", "amount", json!("unmapped")),
            ("data", "currency", json!("unmapped")),
        ] {
            let mut bad = v.clone();
            bad[section][key] = val;
            assert!(report(&bad.to_string()).is_none());
        }
        let duplicate = v
            .to_string()
            .replace("\"amount\":", "\"amount\":\"marker\",\"amount\":");
        assert!(report(&duplicate).is_none());
    }

    #[test]
    fn donation_config_only_accepts_a_port_object() {
        for n in [1, 8080, 65535] {
            assert_eq!(
                port(format!(r#"{{"port":{n}}}"#).as_bytes()).unwrap().get(),
                n
            );
        }
        for bad in [
            "{}",
            "[8080]",
            r#"{"port":"marker"}"#,
            r#"{"port":1,"marker":true}"#,
            r#"{"port":0}"#,
            r#"{"port":65536}"#,
            r#"{"port":1,"port":2}"#,
        ] {
            assert!(
                !port(bad.as_bytes())
                    .unwrap_err()
                    .to_string()
                    .contains("marker")
            );
        }
    }
}
