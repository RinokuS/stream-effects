mod common;
#[path = "common/cycle.rs"]
mod cycle;
use common::*;
use cycle::*;
use serde_json::{Value, json};
use std::{cell::Cell, time::Duration};
use stream_effects::{
    runtime::channels,
    streamerbot::{Config, sandbox},
    *,
};

async fn login(ws: &mut Socket) {
    let mut s = session();
    send(ws, &s["Hello"]).await;
    for name in ["GetBroadcaster", "GetEvents", "GetActions", "Subscribe"] {
        let q = request(ws, name).await;
        if name == "Subscribe" {
            assert_eq!(
                q["events"],
                json!({"Twitch":["RewardRedemption","RewardRedemptionUpdated"]})
            );
        }
        s[name]["id"] = q["id"].clone();
        send(ws, &s[name]).await;
    }
    settle().await;
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(1)).await;
}

fn event(id: &str, status: &str) -> Value {
    let mut v = events()[usize::from(status != "UNFULFILLED")].clone();
    v["data"]["redemptionId"] = json!(id);
    v["data"]["status"] = json!(status);
    v
}

fn read(q: &Request, held: bool) -> Reply {
    match q {
        Request::ReadPause => Reply::Pause(pause(held.then_some("own"))),
        Request::Pending(None) => page(&[], None),
        Request::Read(p) => status(&p.key.operation_id, Status::Unfulfilled),
        _ => panic!("unexpected internal request: {q:?}"),
    }
}

async fn ok(ws: &mut Socket, q: &Value) {
    send(ws, &json!({"id":q["id"], "status":"ok"})).await;
}

fn settings() -> Config {
    serde_json::from_value(config()).unwrap()
}

#[tokio::test(start_paused = true)]
async fn round_trip() {
    let mut r = Rig::new();
    let (control, mut net, local) = channels();
    let (client, mut ws) = pair().await;
    let held = Cell::new(false);
    let c = settings();
    let server = async {
        login(&mut ws).await;
        control.line(Some("checked"));
        for id in ["A", "B", "A"] {
            send(&mut ws, &event(id, "UNFULFILLED")).await;
        }
        let mut ids = std::collections::HashSet::new();
        for _ in 0..4 {
            let q = request(&mut ws, "DoAction").await;
            assert!(ids.insert(q["id"].as_str().unwrap().to_owned()));
            match q["action"]["id"].as_str().unwrap() {
                "a" => assert!(!held.replace(true)),
                "b" => assert!(held.replace(false)),
                "c" => {
                    assert_eq!(
                        q["args"],
                        json!({"rewardId":"fake-reward","redemptionId":"B"})
                    );
                    assert_row(
                        &r.db,
                        "SELECT desired IS NULL FROM operations WHERE operation_id='A'",
                    );
                    send(&mut ws, &event("B", "CANCELED")).await;
                }
                "d" => {
                    assert_eq!(
                        q["args"],
                        json!({"rewardId":"fake-reward","redemptionId":"A"})
                    );
                    assert_row(
                        &r.db,
                        "SELECT snapshot=37 AND phase='done' AND desired='FULFILLED' AND elapsed_ms=10000 AND observed='UNFULFILLED' FROM operations WHERE operation_id='A'",
                    );
                    send(&mut ws, &event("A", "FULFILLED")).await;
                }
                _ => panic!(),
            }
            ok(&mut ws, &q).await;
        }
        settle().await;
        assert_row(
            &r.db,
            "SELECT count(*)=2 FROM operations WHERE desired=observed",
        );
        assert!(!held.get());
        control.line(None);
    };
    let run = async {
        tokio::select! {
            res = sandbox::session(client,&c,&mut net,1,Profile::Synthetic,|q| read(q,held.get())) => panic!("{res:?}"),
            _ = server => {}
        }
    };
    let (out, _) = tokio::join!(local.serve(&mut r.cycle, &mut r.world), run);
    out.unwrap();
    assert_eq!(
        (r.world.starts, r.world.restores, r.world.screen),
        (1, 1, 37)
    );
}

#[tokio::test(start_paused = true)]
async fn reward_mismatch_for_reserved_redemption_blocks_start() {
    let mut r = Rig::new();
    let (control, mut net, local) = channels();
    let (client, mut ws) = pair().await;
    let c = settings();
    let held = Cell::new(false);
    let server = async {
        login(&mut ws).await;
        control.line(Some("checked"));
        let mut other = event("unrelated", "UNFULFILLED");
        other["data"]["reward"]["id"] = json!("other-reward");
        other["data"]["reward"]["group"] = json!("other-group");
        send(&mut ws, &other).await;
        send(&mut ws, &event("A", "UNFULFILLED")).await;
        let pause = request(&mut ws, "DoAction").await;
        assert_eq!(pause["action"]["id"], "a");
        other["data"]["redemptionId"] = json!("A");
        send(&mut ws, &other).await;
        held.set(true);
        ok(&mut ws, &pause).await;
        settle().await;
        assert_row(&r.db, "SELECT manual_check FROM session");
        assert_row(
            &r.db,
            "SELECT count(*)=1 AND operation_id='A' AND desired='CANCELED' FROM operations",
        );
        control.line(None);
    };
    let run = async {
        tokio::select! {
            res = sandbox::session(client,&c,&mut net,1,Profile::Synthetic,|q| read(q,held.get())) => panic!("{res:?}"),
            _ = server => {}
        }
    };
    let (out, _) = tokio::join!(local.serve(&mut r.cycle, &mut r.world), run);
    assert!(out.is_err());
    assert_eq!(r.world.starts, 0);
}

#[tokio::test(start_paused = true)]
async fn partial_apply_early_update_or_only_ok() {
    for update in [true, false] {
        let mut r = Rig::new();
        r.world.partial_apply = Some(Resource::Screen);
        let (control, mut net, local) = channels();
        let (client, mut ws) = pair().await;
        let held = Cell::new(false);
        let c = settings();
        let server = async {
            login(&mut ws).await;
            control.line(Some("checked"));
            let mut buy = event("A", "UNFULFILLED");
            buy["data"]["isTest"] = json!(true);
            send(&mut ws, &buy).await;
            send(&mut ws, &buy).await;
            for _ in 0..3 {
                let q = request(&mut ws, "DoAction").await;
                match q["action"]["id"].as_str().unwrap() {
                    "a" => held.set(true),
                    "b" => held.set(false),
                    "c" => {
                        assert_eq!(
                            q["args"],
                            json!({"rewardId":"fake-reward","redemptionId":"A"})
                        );
                        assert_row(
                            &r.db,
                            "SELECT reason='partial_apply' AND desired='CANCELED' FROM operations",
                        );
                        send(&mut ws, &event("other", "CANCELED")).await;
                        if update {
                            send(&mut ws, &event("A", "CANCELED")).await;
                            send(&mut ws, &event("A", "CANCELED")).await;
                        }
                    }
                    _ => panic!(),
                }
                ok(&mut ws, &q).await;
            }
            settle().await;
            send(&mut ws, &buy).await;
            assert_row(
                &r.db,
                if update {
                    "SELECT observed='CANCELED' FROM operations"
                } else {
                    "SELECT observed='UNFULFILLED' FROM operations"
                },
            );
            if !update {
                let start = tokio::time::Instant::now();
                use futures_util::StreamExt;
                assert!(!matches!(ws.next().await, Some(Ok(_))));
                assert!(start.elapsed() <= Duration::from_secs(5));
            }
            control.line(None);
        };
        let run = async {
            tokio::join!(
                async {
                    tokio::select! {
                        _=sandbox::session(client,&c,&mut net,1,Profile::Synthetic,|q|read(q,held.get()))=>{},
                        _=tokio::time::sleep(Duration::from_secs(7))=>{}
                    }
                },
                server
            );
        };
        let (out, _) = tokio::join!(local.serve(&mut r.cycle, &mut r.world), run);
        assert_eq!(out.is_ok(), update);
        assert_eq!(
            (r.world.screen, r.world.restores, r.world.starts),
            (37, 1, 1)
        );
    }
}

#[test]
fn failed_rehearsal_exits_without_success_or_path_leak() {
    let root = tempfile::tempdir().unwrap();
    let bad = root.path().join("fake-marker");
    std::fs::write(&bad, "not a directory").unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_stream-effects"))
        .current_dir(root.path())
        .args(["streamerbot", "test"])
        .env("TMPDIR", &bad)
        .env("TEMP", &bad)
        .env("TMP", &bad)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.starts_with("TEST ") && !err.contains("fake-marker"));
    assert!(out.stdout.is_empty());
}

#[tokio::test(start_paused = true)]
async fn loss_on_three_then_deadline_or_stop_before_new_subscription() {
    for stop in [false, true] {
        let mut r = Rig::new();
        let (control, mut net, local) = channels();
        let c = settings();
        let (client, mut ws) = pair().await;
        let held_now = Cell::new(false);
        let exercise = async {
            let server = async {
                login(&mut ws).await;
                control.line(Some("checked"));
                send(&mut ws, &event("A", "UNFULFILLED")).await;
                let q = request(&mut ws, "DoAction").await;
                assert_eq!(q["action"]["id"], "a");
                held_now.set(true);
                ok(&mut ws, &q).await;
                let start = tokio::time::Instant::now();
                tokio::time::sleep_until(start + Duration::from_secs(3)).await;
                assert_row(&r.db, "SELECT phase='active' FROM operations");
                ws.close(None).await.unwrap();
                start
            };
            let (loss, start) = tokio::join!(
                sandbox::session(client, &c, &mut net, 1, Profile::Synthetic, |q| read(
                    q,
                    held_now.get()
                )),
                server
            );
            assert!(loss.is_err());
            tokio::time::sleep_until(start + Duration::from_secs(10)).await;
            if stop {
                control.line(Some("stop"));
            }
            settle().await;
            assert_row(&r.db, "SELECT manual_check FROM session");
            let target = if stop { "CANCELED" } else { "FULFILLED" };
            assert_row(
                &r.db,
                &format!(
                    "SELECT snapshot=37 AND elapsed_ms=10000 AND phase='done' AND desired='{target}' AND observed IS NOT desired FROM operations"
                ),
            );
            let (next, mut peer) = pair().await;
            let profile = if stop {
                limited(false, false)
            } else {
                Profile::Synthetic
            };
            let facts = |q: &Request| match q {
                Request::ReadPause if stop => {
                    Reply::Pause(if held_now.get() { held() } else { pause(None) })
                }
                Request::ReadPause => Reply::Pause(pause(None)),
                Request::Boundary if stop => Reply::Boundary,
                Request::Read(_) if !stop => status("A", Status::Unfulfilled),
                Request::Pending(None) if !stop => page(&["A"], None),
                _ => panic!("unsupported read: {q:?}"),
            };
            let server = async {
                login(&mut peer).await;
                if stop {
                    control.line(Some("check"));
                    settle().await;
                    control.line(Some("resolve 1 1 CANCELED"));
                    control.line(Some("checked 1"));
                    settle().await;
                    send(&mut peer, &event("late", "UNFULFILLED")).await;
                    settle().await;
                    control.line(Some("resume 1"));
                    control.line(Some("check"));
                    settle().await;
                    assert_row(
                        &r.db,
                        "SELECT reason='missed' AND desired='CANCELED' FROM operations WHERE seq=2",
                    );
                    control.line(Some("resolve 2 2 CANCELED"));
                    control.line(Some("checked 2"));
                    held_now.set(false);
                    control.line(Some("resume 2"));
                    settle().await;
                    assert_row(
                        &r.db,
                        "SELECT count(*)=2 FROM operations WHERE manual_result='CANCELED' AND observed IS NOT desired",
                    );
                    assert_row(
                        &r.db,
                        "SELECT NOT stopped AND NOT manual_check FROM session",
                    );
                } else {
                    let q = request(&mut peer, "DoAction").await;
                    assert!(q["id"].as_str().unwrap().starts_with("2-"));
                    assert_eq!(q["action"]["id"], "d");
                    assert_eq!(
                        q["args"],
                        json!({"rewardId":"fake-reward","redemptionId":"A"})
                    );
                    ok(&mut peer, &q).await;
                    send(&mut peer, &event("A", "FULFILLED")).await;
                    settle().await;
                    control.line(Some("checked"));
                }
                send(&mut peer, &event("A", "UNFULFILLED")).await;
                assert!(
                    tokio::time::timeout(Duration::from_millis(10), request(&mut peer, "DoAction"))
                        .await
                        .is_err()
                );
                control.line(None);
            };
            tokio::select! {
                out=sandbox::session(next,&c,&mut net,2,profile,facts)=>panic!("{out:?}"),
                _=server=>{}
            }
        };
        let (_, result) = tokio::join!(biased; exercise,local.serve(&mut r.cycle,&mut r.world));
        result.unwrap();
        assert_eq!(
            (r.world.screen, r.world.restores, r.world.starts),
            (37, 1, 1)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn restart_after_lost_reply_reads_final_without_replaying() {
    let mut r = Rig::new();
    let (control, mut net, local) = channels();
    let c = settings();
    let (client, mut ws) = pair().await;
    let held = Cell::new(false);
    let server = async {
        login(&mut ws).await;
        control.line(Some("checked"));
        send(&mut ws, &event("A", "UNFULFILLED")).await;
        let q = request(&mut ws, "DoAction").await;
        held.set(true);
        ok(&mut ws, &q).await;
        loop {
            let q = request(&mut ws, "DoAction").await;
            if q["action"]["id"] == "d" {
                break;
            }
            assert_eq!(q["action"]["id"], "b");
            held.set(false);
            ok(&mut ws, &q).await;
        }
        ws.close(None).await.unwrap();
    };
    tokio::select! {
        _=local.serve(&mut r.cycle,&mut r.world)=>panic!(),
        _=async{tokio::join!(server,sandbox::session(client,&c,&mut net,1,Profile::Synthetic,|q|read(q,held.get()))).1.unwrap_err();}=>{}
    }
    drop(r.cycle);
    let dir = r.root.path().join(".local/streamerbot");
    let mut cycle = Cycle::open(&dir, settings(), &mut r.world).unwrap();
    let (control, mut net, local) = channels();
    let (client, mut ws) = pair().await;
    let script = async {
        let server = async {
            login(&mut ws).await;
            assert_row(&r.db, "SELECT stopped AND manual_check FROM session");
            assert_row(
                &r.db,
                "SELECT desired='FULFILLED' AND observed=desired FROM operations",
            );
            control.line(Some("checked"));
            control.line(Some("resume"));
            send(&mut ws, &event("A", "UNFULFILLED")).await;
            assert!(
                tokio::time::timeout(Duration::from_secs(1), request(&mut ws, "DoAction"))
                    .await
                    .is_err()
            );
            control.line(None);
        };
        tokio::select! {
            _=server=>{}
            result=sandbox::session(client,&c,&mut net,2,Profile::Synthetic,|q| match q {
                Request::Read(_)=>status("A",Status::Fulfilled),
                _=>read(q,false),
            })=>panic!("{result:?}")
        }
    };
    let (result, _) = tokio::join!(local.serve(&mut cycle, &mut r.world), script);
    result.unwrap();
    assert_eq!(
        (r.world.starts, r.world.restores, r.world.screen),
        (1, 1, 37)
    );
}
