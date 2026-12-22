use super::{Config, Fault, process};
use crate::{
    Cycle, Error, Pause, Profile, Reply, Request, Status, World,
    runtime::{Network, channels},
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{cell::Cell, time::Duration};
use tokio::{
    io::DuplexStream,
    sync::{Notify, watch},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::Role},
};

type Socket = WebSocketStream<DuplexStream>;

pub async fn session(
    ws: Socket,
    c: &Config,
    net: &mut Network,
    epoch: u64,
    profile: Profile,
    read: impl FnMut(&Request) -> Reply,
) -> Result<(), Fault> {
    let result = tokio::select! {
        biased;
        _=net.until_lost(epoch)=>Err(Fault::Lost),
        result=process(ws,c,net,epoch,profile,read)=>result,
    };
    if result.is_err() {
        net.lost(epoch);
    }
    result
}

async fn send(ws: &mut Socket, v: Value) -> Result<(), Error> {
    ws.send(Message::Text(v.to_string().into())).await?;
    Ok(())
}

async fn request(ws: &mut Socket, name: &str) -> Result<Value, Error> {
    let msg = ws.next().await.ok_or("Разрыв")??;
    let q: Value = serde_json::from_str(msg.to_text()?)?;
    if q["request"] != name || !q["id"].is_string() {
        return Err("Неожиданный запрос".into());
    }
    Ok(q)
}

fn event(id: &str, status: &str) -> Value {
    let kind = if status == "UNFULFILLED" {
        "RewardRedemption"
    } else {
        "RewardRedemptionUpdated"
    };
    json!({"event":{"source":"Twitch","type":kind},"data":{
        "broadcaster":{"id":"sandbox-channel"},"reward":{"id":"sandbox-reward","group":"sandbox-group","isOurs":true,"skipsQueue":false},
        "redemptionId":id,"status":status,"isTest":true,"isFromSharedChatGuest":false
    }})
}

#[derive(Clone, Copy, Default)]
struct Progress {
    ready: bool,
    restored: bool,
    confirmations: usize,
}

async fn scenario(
    mut ws: Socket,
    held: &Cell<bool>,
    scanned: &Notify,
    mut progress: watch::Receiver<Progress>,
    console: crate::runtime::Console,
) -> Result<(), Error> {
    let types = json!({"Twitch":["RewardRedemption","RewardRedemptionUpdated"]});
    send(
        &mut ws,
        json!({"request":"Hello","info":{"version":"1.0.0"}}),
    )
    .await?;
    for (name, mut reply) in [
        (
            "GetBroadcaster",
            json!({"connected":["twitch"],"platforms":{"twitch":{"broadcastUserId":"sandbox-channel"}}}),
        ),
        ("GetEvents", json!({"events":types})),
        (
            "GetActions",
            json!({"actions":(["hold","release","cancel","fulfill"].map(|id|json!({"id":id,"enabled":true})))}),
        ),
        ("Subscribe", json!({"events":types})),
    ] {
        let q = request(&mut ws, name).await?;
        if name == "Subscribe" && q["events"] != types {
            return Err("Неполная подписка".into());
        }
        reply["id"] = q["id"].clone();
        reply["status"] = json!("ok");
        send(&mut ws, reply).await?;
    }
    scanned.notified().await;
    console.line(Some("checked"));
    progress.wait_for(|p| p.ready).await?;
    for id in ["A", "B", "A"] {
        send(&mut ws, event(id, "UNFULFILLED")).await?;
    }
    let mut canceled = false;
    let mut fulfilled = false;
    for _ in 0..4 {
        let q = request(&mut ws, "DoAction").await?;
        let args = |id: &str| json!({"rewardId":"sandbox-reward","redemptionId":id});
        let state = *progress.borrow();
        let update = match q["action"]["id"].as_str() {
            Some("hold") if !held.get() && !state.restored => {
                held.set(true);
                None
            }
            Some("release") if held.get() && state.restored => {
                held.set(false);
                None
            }
            Some("cancel") if q["args"] == args("B") && !canceled && !state.restored => {
                canceled = true;
                Some(event("B", "CANCELED"))
            }
            Some("fulfill")
                if q["args"] == args("A") && canceled && state.restored && !fulfilled =>
            {
                fulfilled = true;
                Some(event("A", "FULFILLED"))
            }
            _ => return Err("Нарушена адресация или порядок действий".into()),
        };
        send(&mut ws, json!({"id":q["id"],"status":"ok"})).await?;
        if let Some(update) = update {
            send(&mut ws, update).await?;
        }
    }
    progress
        .wait_for(|p| p.ready && p.restored && p.confirmations == 2)
        .await?;
    if !fulfilled || held.get() {
        return Err("Незавершённый сценарий".into());
    }
    console.line(None);
    // Не закрывать сокет до обработки локального quit.
    std::future::pending().await
}

pub async fn run() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let config = || {
        serde_json::from_value::<Config>(json!({
            "port":1,"auth":"disabled","broadcaster_id":"sandbox-channel","reward_id":"sandbox-reward",
            "group":"sandbox-group","preset":"blur",
            "actions":{"pause":"hold","unpause":"release","cancel":"cancel","fulfill":"fulfill"}
        }))
    };
    let mut world = World {
        screen: 37,
        ..World::default()
    };
    let mut cycle = Cycle::open(dir.path(), config()?, &mut world)?;
    let c = config()?;
    let (a, b) = tokio::io::duplex(8192);
    let client = Socket::from_raw_socket(a, Role::Client, None).await;
    let server = Socket::from_raw_socket(b, Role::Server, None).await;
    let (console, mut net, mut local) = channels();
    let (tx, rx) = watch::channel(Progress::default());
    let mut confirmations = 0;
    local.report(move |cycle, world| {
        for line in cycle.log() {
            if line.ends_with(" restored") {
                println!("TEST {line} {}", world.screen);
            } else {
                println!("TEST {line}");
            }
            confirmations += usize::from(line.ends_with(" confirmed"));
        }
        tx.send_replace(Progress {
            ready: cycle.ready().unwrap_or(false),
            restored: world.screen == 37 && world.restores == 1,
            confirmations,
        });
    });
    let held = Cell::new(false);
    let scanned = Notify::new();
    let read = |q: &Request| match q {
        Request::ReadPause => Reply::Pause(Pause {
            group: "sandbox-group".into(),
            isolated: true,
            paused: held.get(),
            ours: held.get(),
            owner: held.get().then(|| "sandbox-owner".into()),
            protected: true,
        }),
        Request::Pending(None) => {
            scanned.notify_one();
            Reply::Page {
                pending: vec![],
                next: None,
                complete: true,
            }
        }
        Request::Read(p) if matches!(p.key.operation_id.as_str(), "A" | "B") => Reply::Status {
            purchase: p.clone(),
            status: Status::Unfulfilled,
            settled: true,
        },
        _ => Reply::Unavailable,
    };
    tokio::select! {
        result=local.serve(&mut cycle,&mut world)=>result?,
        result=scenario(server,&held,&scanned,rx,console)=>return result,
        _=session(client,&c,&mut net,1,Profile::Synthetic,read)=>return Err("Сеанс прерван".into()),
        _=tokio::time::sleep(Duration::from_secs(20))=>return Err("Истекло время сценария".into()),
    }
    if (world.starts, world.restores, world.screen) != (1, 1, 37)
        || cycle.now() < Duration::from_secs(10)
    {
        return Err("Неверный результат репетиции".into());
    }
    drop(cycle);
    dir.close()?;
    Ok(())
}
