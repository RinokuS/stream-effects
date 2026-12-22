mod common;
#[path = "common/cycle.rs"]
mod cycle;
use common::assert_row;
use cycle::*;
use stream_effects::{
    runtime::{channels, command},
    *,
};

#[tokio::test(start_paused = true)]
async fn resubscription_drops_old_buffered_requests_and_requires_manual_check() {
    let mut r = Rig::ready();
    let (control, mut net, local) = channels();
    let script = async {
        net.fact(1, PlatformFact::Event(Inbound::Purchase(purchase("A"))));
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        net.lost(1);
        net.fact(2, PlatformFact::Subscribed(Profile::Synthetic));
        for (request, reply) in [
            (Request::ReadPause, Reply::Pause(pause(None))),
            (Request::Read(purchase("A")), status("A", Status::Canceled)),
            (Request::Pending(None), page(&[], None)),
        ] {
            let q = tokio::time::timeout(std::time::Duration::from_secs(1), net.request())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(q.epoch, 2);
            assert_eq!(q.request, request);
            net.fact(2, PlatformFact::Reply(q.id, reply));
        }
        control.line(Some("checked"));
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        control.line(Some("quit"));
    };
    let (result, _) = tokio::join!(local.serve(&mut r.cycle, &mut r.world), script);
    assert!(result.is_ok());
    assert_eq!(r.world.starts, 0);
    assert_row(
        &r.db,
        "SELECT observed='CANCELED' AND desired='CANCELED' FROM operations",
    );
}

#[test]
fn review_commands_only_accept_positive_local_numbers() {
    for line in [
        "checked 1",
        "resume 2",
        "resolve 5 2 CANCELED",
        "resolve 3 6 FULFILLED",
    ] {
        assert!(command(Some(line)).is_some());
    }
    for line in [
        "checked 0",
        "checked +2",
        "resume 1 2",
        "resolve 0 1 CANCELED",
        "resolve 2 -1 CANCELED",
        "resolve 1 3 UNFULFILLED",
        "resolve 1 2 CANCELED x",
        "checked 9999999999999999999999",
    ] {
        assert!(command(Some(line)).is_none());
    }
    let mut r = Rig::new();
    r.fact(PlatformFact::Subscribed(limited(false, false)));
    r.answer(Request::ReadPause, Reply::Pause(held()));
    r.review();
    r.review();
    r.line("checked 1");
    r.line("resume 1");
    assert!(r.cycle.pop().is_none());
    assert!(!r.cycle.ready().unwrap());
    r.release(2);
}

#[test]
fn only_local_lines_can_control_a_session() {
    let mut r = Rig::ready();
    assert!(command(Some("DoAction")).is_none());
    assert!(matches!(command(None), Some(Input::Quit)));
    for name in ["check", "checked", "retry", "resume", "stop", "quit"] {
        assert!(command(Some(name)).is_some());
    }
    r.buy("stop");
    r.hold();
    r.answer(
        Request::Read(purchase("stop")),
        status("stop", Status::Unfulfilled),
    );
    assert_eq!(r.world.starts, 1);
    r.fact(PlatformFact::Disconnected);
    for line in ["stop", "check", "checked", "retry", "resume"] {
        r.step(command(Some(line)).unwrap());
    }
    assert_row(&r.db, "SELECT manual_check AND stopped FROM session");
    assert!(!r.cycle.ready().unwrap());
    assert!(!r.cycle.log().join(" ").contains("fake-"));
}

#[tokio::test(start_paused = true)]
async fn clean_quit_and_eof_with_outstanding_result() {
    for active in [false, true] {
        let mut r = Rig::ready();
        if active {
            r.start()
        }
        let (control, _net, local) = channels();
        control.line(Some("unknown"));
        control.line((!active).then_some("quit"));
        let result = local.serve(&mut r.cycle, &mut r.world).await;
        assert_eq!(result.is_err(), active);
        assert_row(&r.db, "SELECT clean_exit FROM session");
        if active {
            assert_row(
                &r.db,
                "SELECT desired='CANCELED' AND phase='done' FROM operations",
            );
            assert_eq!(r.world.screen, 37);
        }
        assert!(r.cycle.step(r.now, Input::Resume, &mut r.world).is_err());
    }
}
