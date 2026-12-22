mod common;
use common::*;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use stream_effects::streamerbot::{Config, Fault, Notice, observe};
use tokio_tungstenite::tungstenite::Message;

#[tokio::test(start_paused = true)]
async fn test_notice_is_not_an_operation() {
    let (client, mut ws) = pair().await;
    let c = settings("disabled");
    let server = async {
        send(&mut ws, &session()["Hello"]).await;
        metadata(&mut ws, session(), None).await;
        for mut frame in events().into_iter().take(2) {
            frame["data"]["isTest"] = json!(true);
            send(&mut ws, &frame).await;
        }
        ws.send(Message::Ping(Default::default())).await.unwrap();
        assert!(ws.next().await.unwrap().unwrap().is_pong());
        ws.close(None).await.unwrap();
    };
    let mut ignored = 0;
    let _ = tokio::join!(
        observe(client, &c, None, 1, |n| match n {
            Notice::TestIgnored => ignored += 1,
            Notice::Event(_) => panic!(),
            _ => {}
        }),
        server
    );
    assert_eq!(ignored, 2);
}

#[tokio::test(start_paused = true)]
async fn purchase_before_subscribe_response_is_not_lost() {
    let (client, mut ws) = pair().await;
    let c = settings("disabled");
    let mut seen = false;
    let server = async {
        let mut s = session();
        send(&mut ws, &s["Hello"]).await;
        for name in ["GetBroadcaster", "GetEvents", "GetActions", "Subscribe"] {
            let q = request(&mut ws, name).await;
            if name == "Subscribe" {
                send(&mut ws, &events()[0]).await;
            }
            s[name]["id"] = q["id"].clone();
            send(&mut ws, &s[name]).await;
        }
        ws.close(None).await.unwrap()
    };
    let _ = tokio::join!(
        observe(client, &c, None, 1, |n| seen |=
            matches!(n, Notice::Event(_))),
        server
    );
    assert!(seen);
}

#[tokio::test]
async fn outbound_actions_are_closed_and_never_qualified_by_config() {
    use stream_effects::{
        streamerbot::{action, decode},
        *,
    };
    let c = settings("disabled");
    let Some(Inbound::Purchase(p)) = decode(&events()[0].to_string(), &c).unwrap() else {
        panic!()
    };
    for (request, id) in [
        (Request::Pause, "a"),
        (
            Request::Unpause {
                owner: "own".into(),
            },
            "b",
        ),
        (Request::Change(p.clone(), Status::Canceled), "c"),
        (Request::Change(p.clone(), Status::Fulfilled), "d"),
    ] {
        let q = PlatformRequest {
            epoch: 3,
            id: 7,
            request,
        };
        assert!(action(&c, Profile::Unavailable, &q).is_none());
        let (mut client, mut server) = pair().await;
        send(&mut client, &action(&c, Profile::Synthetic, &q).unwrap()).await;
        let v = common::request(&mut server, "DoAction").await;
        assert_eq!(v["request"], "DoAction");
        assert_eq!(v["action"], json!({"id":id}));
        assert_eq!(v["id"], "3-7");
        if id == "c" || id == "d" {
            assert_eq!(
                v["args"],
                json!({"rewardId":"fake-reward","redemptionId":"fake-purchase"})
            )
        } else {
            assert!(v.get("args").is_none());
        }
        assert!(!v.to_string().contains("Toggle"));
    }
    for request in [Request::ReadPause, Request::Change(p, Status::Unfulfilled)] {
        assert!(
            action(
                &c,
                Profile::Synthetic,
                &PlatformRequest {
                    epoch: 1,
                    id: 1,
                    request
                }
            )
            .is_none()
        )
    }
}

fn settings(auth: &str) -> Config {
    let mut v = config();
    v["auth"] = json!(auth);
    Config::load(&directory(&v).path().join(".local/streamerbot/config.json")).unwrap()
}

async fn metadata(ws: &mut Socket, mut s: Value, old: Option<Value>) -> Value {
    let mut first = Value::Null;
    for name in ["GetBroadcaster", "GetEvents", "GetActions", "Subscribe"] {
        let q = request(ws, name).await;
        if name == "GetBroadcaster" {
            first = q["id"].clone();
            if let Some(ref stale) = old {
                assert_ne!(&first, stale);
                send(ws, &json!({"id":stale,"status":"error"})).await;
            }
        }
        if name == "Subscribe" {
            assert_eq!(
                q["events"]["Twitch"],
                json!(["RewardRedemption", "RewardRedemptionUpdated"])
            );
        }
        s[name]["id"] = q["id"].clone();
        send(ws, &s[name]).await;
    }
    first
}

#[tokio::test(start_paused = true)]
async fn auth_reentry_partial_and_ping() {
    let mut old = None;
    for epoch in 1..=2 {
        let (client, mut ws) = pair().await;
        let c = settings("required");
        let mut notices = Vec::new();
        let server = async {
            let mut s = session();
            s["Hello"]["authentication"] =
                json!({"salt":"-test-salt","challenge":"test-challenge"});
            send(&mut ws, &s["Hello"]).await;
            let q = request(&mut ws, "Authenticate").await;
            assert_eq!(
                q["authentication"],
                "MRrjENIc/VT4O6EvPveVjE+sm6dOg/vTTIkzX81VpyQ="
            );
            send(&mut ws, &json!({"id":q["id"],"status":"ok"})).await;
            if epoch == 2 {
                s["Subscribe"]["events"]["Twitch"] = json!(["RewardRedemption"]);
                s["GetActions"]["actions"][0]["enabled"] = json!(false);
            }
            let id = metadata(&mut ws, s, old.take()).await;
            ws.send(Message::Ping(Default::default())).await.unwrap();
            assert!(ws.next().await.unwrap().unwrap().is_pong());
            assert!(ws.next().await.unwrap().unwrap().is_ping());
            if epoch == 1 {
                ws.close(None).await.unwrap();
            }
            id
        };
        let (r, id) = tokio::join!(
            observe(client, &c, Some("fictional"), epoch, |n| notices.push(n)),
            server
        );
        assert_eq!(r, Err(Fault::Lost));
        old = Some(id);
        assert!(notices.iter().any(|n|matches!(n,Notice::Subscribed{complete,actions} if *complete==(epoch==1) && *actions==(epoch==1))));
    }
}

#[tokio::test(start_paused = true)]
async fn access_is_fail_closed() {
    for (mode, challenge) in [
        ("disabled", true),
        ("required", false),
        ("required", true),
        ("disabled", false),
    ] {
        let (client, mut ws) = pair().await;
        let c = settings(mode);
        let server = async {
            let mut hello = session()["Hello"].clone();
            if challenge {
                hello["authentication"] = json!({"salt":"x","challenge":"y"});
            }
            send(&mut ws, &hello).await;
            if mode == "required" && challenge {
                let q = request(&mut ws, "Authenticate").await;
                send(
                    &mut ws,
                    &json!({"id":q["id"],"status":"error","message":"fake-marker"}),
                )
                .await;
            }
            if mode == "disabled" && !challenge {
                let q = request(&mut ws, "GetBroadcaster").await;
                send(&mut ws,&json!({"id":q["id"],"status":"ok","connected":["twitch"],"platforms":{"twitch":{"broadcastUserId":"other"}}})).await;
            }
            assert!(!matches!(ws.next().await, Some(Ok(Message::Text(_)))));
        };
        let (r, _) = tokio::join!(observe(client, &c, Some("fictional"), 1, |_| {}), server);
        assert_eq!(r, Err(Fault::Access));
    }
}

#[tokio::test(start_paused = true)]
async fn timeout_is_absolute() {
    let (client, mut ws) = pair().await;
    let c = settings("disabled");
    send(&mut ws, &session()["Hello"]).await;
    let start = tokio::time::Instant::now();
    assert_eq!(observe(client, &c, None, 1, |_| {}).await, Err(Fault::Lost));
    assert_eq!(start.elapsed().as_secs(), 5);
}
