mod common;
#[path = "common/cycle.rs"]
mod cycle;
use common::assert_row;
use cycle::*;
use std::time::Duration;
use stream_effects::{runtime::channels, *};

#[tokio::test(start_paused = true)]
async fn selecting_an_incoming_frame_does_not_consume_pending_change() {
    let mut r = Rig::limited_ready();
    r.buy("A");
    r.hold_manual();
    let (control, mut net, local) = channels();
    let script = async {
        net.fact(1, PlatformFact::Event(Inbound::Purchase(purchase("B"))));
        tokio::time::sleep(Duration::from_millis(1)).await;
        tokio::select! {
            biased;
            _=net.request()=>panic!(),
            _=std::future::ready(())=>{}
        }
        let q = tokio::time::timeout(Duration::from_secs(1), net.request())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(q.request, Request::Change(purchase("B"), Status::Canceled));
        control.line(None);
    };
    let _ = tokio::join!(local.serve(&mut r.cycle, &mut r.world), script);
}

#[tokio::test(start_paused = true)]
async fn conflicting_reward_revokes_only_its_buffered_change() {
    let mut r = Rig::limited_ready();
    r.buy("A");
    r.hold_manual();
    let (control, mut net, local) = channels();
    let script = async {
        for id in ["B", "C"] {
            net.fact(1, PlatformFact::Event(Inbound::Purchase(purchase(id))));
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
        net.fact(1, PlatformFact::OtherReward(purchase("B").key));
        let q = net.request().await.unwrap();
        assert_eq!(q.request, Request::Change(purchase("C"), Status::Canceled));
        control.line(None);
    };
    let _ = tokio::join!(local.serve(&mut r.cycle, &mut r.world), script);
    assert_row(&r.db, "SELECT manual_check FROM session");
}

#[tokio::test(start_paused = true)]
async fn terminal_event_revokes_buffered_first_change() {
    let mut r = Rig::limited_ready();
    r.buy("A");
    r.hold_manual();
    let (control, mut net, local) = channels();
    let script = async {
        net.fact(1, PlatformFact::Event(Inbound::Purchase(purchase("B"))));
        tokio::time::sleep(Duration::from_millis(1)).await;
        net.fact(
            1,
            PlatformFact::Event(Inbound::Update(purchase("B"), Status::Canceled)),
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(1), net.request())
                .await
                .is_err()
        );
        control.line(None);
    };
    let _ = tokio::join!(local.serve(&mut r.cycle, &mut r.world), script);
    assert_row(
        &r.db,
        "SELECT observed='CANCELED' FROM operations WHERE seq=2",
    );
}

#[tokio::test(start_paused = true)]
async fn two_losses_before_local_wakes_still_revoke_admission() {
    let mut r = Rig::ready();
    let (control, net, local) = channels();
    net.lost(1);
    net.fact(2, PlatformFact::Subscribed(Profile::Synthetic));
    net.lost(2);
    let script = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        control.line(None);
    };
    let (result, _) = tokio::join!(local.serve(&mut r.cycle, &mut r.world), script);
    assert!(result.is_err());
    assert_row(&r.db, "SELECT manual_check FROM session");
}

#[tokio::test(start_paused = true)]
async fn expired_outbound_does_not_escape_after_transport_recovers() {
    let mut r = Rig::ready();
    let (control, mut net, local) = channels();
    net.fact(1, PlatformFact::Event(Inbound::Purchase(purchase("A"))));
    let exercise = async {
        tokio::time::sleep(Duration::from_secs(6)).await;
        let next = tokio::time::timeout(Duration::from_secs(1), net.request()).await;
        assert!(next.is_err());
        control.line(None);
    };
    let (result, _) = tokio::join!(local.serve(&mut r.cycle, &mut r.world), exercise);
    assert!(result.is_err());
    assert_eq!(r.world.starts, 0);
}

#[tokio::test]
async fn queued_resume_cannot_clear_a_later_stop_on_a_running_clock() {
    let mut r = Rig::ready();
    let (control, mut net, local) = channels();
    control.line(Some("resume"));
    control.line(Some("stop"));
    let script = async {
        let q = net.request().await.unwrap();
        assert_eq!(q.request, Request::ReadPause);
        tokio::task::yield_now().await;
        control.line(None);
    };
    let _ = tokio::join!(local.serve(&mut r.cycle, &mut r.world), script);
    assert_row(&r.db, "SELECT stopped FROM session");
}

#[tokio::test(start_paused = true)]
async fn stop_outranks_loss_at_the_deadline_and_a_queued_resume() {
    for active in [true, false] {
        let mut r = Rig::ready();
        if active {
            r.start()
        }
        let (control, net, local) = channels();
        let exercise = async {
            if active {
                tokio::time::sleep(Duration::from_secs(10)).await;
                net.lost(1)
            }
            control.line(Some("resume"));
            control.line(Some("stop"));
            tokio::time::sleep(Duration::from_secs(1)).await;
            control.line(Some("quit"));
        };
        let _ = tokio::join!(biased; exercise,local.serve(&mut r.cycle,&mut r.world));
        assert_row(&r.db, "SELECT stopped FROM session");
        if active {
            assert_row(&r.db, "SELECT desired='CANCELED' FROM operations")
        }
    }
}

#[test]
fn stop_between_arm_and_apply_and_at_deadline() {
    for before in [true, false] {
        let mut r = Rig::ready();
        r.world.stop_before_apply = before;
        r.start();
        if !before {
            assert_eq!(r.cycle.next_deadline(), Some(Duration::from_secs(10)))
        }
        r.now = Duration::from_secs(10);
        r.step(Input::Stop);
        r.step(Input::Stop);
        r.buy("B");
        r.tick(20);
        assert_eq!(
            (r.world.screen, r.world.starts, r.world.restores),
            (37, usize::from(!before), usize::from(!before))
        );
        assert!(r.cycle.next_deadline().is_none());
        assert_row(&r.db, "SELECT stopped FROM session");
        assert_row(
            &r.db,
            "SELECT count(*)=2 FROM operations WHERE desired='CANCELED' AND phase='done'",
        );
    }
}

#[tokio::test(start_paused = true)]
async fn silent_and_stalled_transport_do_not_hold_deadline() {
    for disconnect in [true, false] {
        let mut r = Rig::ready();
        r.start();
        let (control, net, local) = channels();
        let exercise = async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            if disconnect {
                net.lost(1)
            } else {
                net.fact(1, PlatformFact::Event(Inbound::Purchase(purchase("B"))));
            }
            tokio::time::sleep(Duration::from_secs(8)).await;
            control.line(Some("quit"));
        };
        let (out, _) = tokio::join!(local.serve(&mut r.cycle, &mut r.world), exercise);
        assert!(out.is_err());
        assert_eq!((r.world.screen, r.world.restores), (37, 1));
        assert_row(
            &r.db,
            "SELECT phase='done' AND elapsed_ms=10000 AND desired='FULFILLED' AND observed IS NOT 'FULFILLED' FROM operations WHERE operation_id='A'",
        );
    }
}

#[tokio::test(start_paused = true)]
async fn overflow_signals_loss_and_stop_out_of_band() {
    let mut r = Rig::ready();
    r.start();
    let (control, net, local) = channels();
    for i in 0..65 {
        assert_eq!(
            net.fact(1, PlatformFact::Event(Inbound::Purchase(purchase("B")))),
            i < 64
        );
    }
    control.line(Some("stop"));
    let quit = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        control.line(None)
    };
    let (out, _) = tokio::join!(local.serve(&mut r.cycle, &mut r.world), quit);
    assert!(out.is_err());
    assert_row(&r.db, "SELECT stopped AND manual_check FROM session");
    assert_row(
        &r.db,
        "SELECT desired='CANCELED' AND elapsed_ms=0 FROM operations WHERE operation_id='A'",
    );
    assert_eq!((r.world.starts, r.world.restores), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn blocked_outbound_is_bounded() {
    let mut r = Rig::ready();
    r.start();
    let (control, net, local) = channels();
    let burst = async {
        for i in 0..70 {
            net.fact(
                1,
                PlatformFact::Event(Inbound::Purchase(purchase(&format!("B{i}")))),
            );
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_secs(11)).await;
        control.line(None);
    };
    let (out, _) = tokio::join!(local.serve(&mut r.cycle, &mut r.world), burst);
    assert!(out.is_err());
    assert_eq!(r.world.restores, 1);
    assert_row(&r.db, "SELECT manual_check FROM session");
    assert_row(
        &r.db,
        "SELECT desired='FULFILLED' FROM operations WHERE operation_id='A'",
    );
}

#[tokio::test]
#[ignore = "10 секунд реального времени, без платформы"]
async fn wall_clock_cycle() {
    let mut r = Rig::ready();
    let (ctrl, mut net, local) = channels();
    let clock = std::time::Instant::now();
    let script = async {
        net.fact(1, PlatformFact::Event(Inbound::Purchase(purchase("A"))));
        for answer in [
            Reply::Pause(pause(None)),
            Reply::Accepted,
            Reply::Pause(pause(Some("own"))),
            status("A", Status::Unfulfilled),
        ] {
            let q = net.request().await.unwrap();
            net.fact(1, PlatformFact::Reply(q.id, answer));
        }
        let q = net.request().await.unwrap();
        assert_eq!(q.request, Request::Read(purchase("A")));
        assert!(clock.elapsed() >= Duration::from_secs(10));
        ctrl.line(Some("quit"));
    };
    let (result, _) = tokio::join!(local.serve(&mut r.cycle, &mut r.world), script);
    assert!(result.is_err()); // Внешний итог намеренно не подтверждён.
    assert_eq!(
        (r.world.starts, r.world.screen, r.world.restores),
        (1, 37, 1)
    );
    assert_row(
        &r.db,
        "SELECT snapshot=37 AND phase='done' AND desired='FULFILLED' AND elapsed_ms>=10000 FROM operations",
    );
    println!("Опыт: {:?}, восстановлено 37", clock.elapsed());
}
