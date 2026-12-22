mod common;
#[path = "common/cycle.rs"]
mod cycle;
use common::assert_row;
use cycle::*;
use stream_effects::*;

#[test]
fn active_before_disconnect_never_sends_after_manual_reconnect_even_with_by_id() {
    let mut r = Rig::limited_ready();
    r.buy("A");
    r.hold_manual();
    r.tick(3);
    r.fact(PlatformFact::Disconnected);
    r.epoch += 1;
    r.fact(PlatformFact::Subscribed(limited(true, false)));
    r.answer(Request::ReadPause, Reply::Pause(held()));
    r.tick(10);
    assert!(r.cycle.pop().is_none());
    r.review();
    r.line("resolve 2 1 FULFILLED");
    r.release(2);
    assert_eq!(r.world.restores, 1);
    assert_row(
        &r.db,
        "SELECT manual_result='FULFILLED' AND observed IS NULL FROM operations",
    );
}

#[test]
fn newly_observed_pending_invalidates_queue_review() {
    let mut r = Rig::new();
    r.fact(PlatformFact::Subscribed(limited(false, false)));
    r.answer(Request::ReadPause, Reply::Pause(held()));
    r.review();
    r.update("late", Status::Unfulfilled);
    r.line("checked 1");
    r.line("resume 1");
    assert!(r.cycle.pop().is_none());
    assert_row(
        &r.db,
        "SELECT reason='missed' AND desired='CANCELED' FROM operations",
    );
}

#[test]
fn missing_either_read_needs_review_and_separate_permission() {
    for (by_id, queue) in [(true, false), (false, true), (false, false)] {
        let mut r = Rig::new();
        r.fact(PlatformFact::Subscribed(limited(by_id, queue)));
        r.answer(Request::ReadPause, Reply::Pause(pause(None)));
        r.answer(Request::Pause, Reply::Accepted);
        r.answer(Request::ReadPause, Reply::Pause(held()));
        for line in ["checked", "resume"] {
            r.line(line);
        }
        assert!(!r.cycle.ready().unwrap());
        r.buy("missed");
        assert_row(
            &r.db,
            "SELECT reason='missed' AND desired='CANCELED' FROM operations",
        );
        r.review();
        assert!(r.cycle.log().join(" ").contains("seq=1 CANCELED"));
        for line in [
            "resolve 1 77 CANCELED",
            "resolve 1 1 FULFILLED",
            "checked 1",
            "resume 1",
        ] {
            r.line(line);
        }
        assert!(r.cycle.pop().is_none());
        assert_row(&r.db, "SELECT manual_result IS NULL FROM operations");
        r.line("resolve 1 1 CANCELED");
        r.line("resolve 1 1 CANCELED");
        assert_row(
            &r.db,
            "SELECT manual_result='CANCELED' AND observed IS NULL FROM operations",
        );
        let log = r.cycle.log().join(" ");
        assert!(log.contains("manual CANCELED") && !log.contains("confirmed"));
        r.line("resume 1");
        assert!(r.cycle.pop().is_none());
        r.release(1);
        r.buy("missed");
        assert!(r.cycle.pop().is_none());
        r.buy("new");
        r.hold_manual();
        if by_id {
            r.answer(
                Request::Read(purchase("new")),
                status("new", Status::Unfulfilled),
            );
        }
        assert_eq!(r.world.starts, 1);
        r.update("missed", Status::Canceled);
        r.update("missed", Status::Canceled);
        assert_eq!(r.cycle.log().join(" ").matches("confirmed").count(), 1);
    }
}

#[test]
fn new_event_stop_epoch_or_failed_boundary_invalidates_review() {
    for cause in ["purchase", "stop", "epoch", "boundary", "check"] {
        let mut r = Rig::new();
        r.fact(PlatformFact::Subscribed(limited(false, false)));
        r.answer(Request::ReadPause, Reply::Pause(held()));
        r.review();
        r.line("checked 1");
        match cause {
            "purchase" => r.buy("gap"),
            "stop" => r.step(Input::Stop),
            "epoch" => {
                r.fact(PlatformFact::Disconnected);
                r.epoch += 1;
                r.fact(PlatformFact::Subscribed(limited(false, false)));
                r.answer(Request::ReadPause, Reply::Pause(held()));
            }
            "boundary" => {
                r.line("resume 1");
                r.answer(Request::ReadPause, Reply::Pause(pause(None)));
                r.answer(Request::Boundary, Reply::Unavailable);
            }
            _ => r.review(),
        }
        r.line("resolve 1 1 CANCELED");
        r.line("resume 1");
        assert!(!r.cycle.ready().unwrap());
        assert!(r.cycle.pop().is_none());
        assert_eq!(r.world.starts, 0);
    }
}

#[test]
fn pending_after_manual_cancel_blocks_automatic_admission_without_resending() {
    for late_final in [false, true] {
        let mut r = Rig::new();
        r.fact(PlatformFact::Subscribed(limited(false, false)));
        r.answer(Request::ReadPause, Reply::Pause(held()));
        r.buy("A");
        r.review();
        r.line("resolve 1 1 CANCELED");
        r.release(1);

        r.fact(PlatformFact::Disconnected);
        r.epoch += 1;
        r.fact(PlatformFact::Subscribed(Profile::Synthetic));
        r.answer(Request::ReadPause, Reply::Pause(pause(None)));
        if late_final {
            r.update("A", Status::Canceled);
            r.answer(Request::Pending(None), page(&[], None));
        }
        r.answer(Request::Pending(None), page(&["A"], None));
        r.line("checked");
        r.line("resume");
        assert!(!r.cycle.ready().unwrap());
        assert!(r.cycle.pop().is_none());
        assert_row(
            &r.db,
            if late_final {
                "SELECT manual_result='CANCELED' AND observed='CANCELED' FROM operations"
            } else {
                "SELECT manual_result='CANCELED' AND observed IS NULL FROM operations"
            },
        );
    }
}

#[test]
fn manual_note_and_conflict_survive_restart() {
    let mut r = Rig::new();
    r.fact(PlatformFact::Subscribed(limited(false, false)));
    r.answer(Request::ReadPause, Reply::Pause(held()));
    r.buy("A");
    r.review();
    r.line("resolve 1 1 CANCELED");
    r.release(1);
    r.step(Input::Quit);
    let dir = r.root.path().join(".local/streamerbot");
    for epoch in 2..=3 {
        drop(r.cycle);
        r.cycle = Cycle::open(
            &dir,
            streamerbot::Config::load(&dir.join("config.json")).unwrap(),
            &mut r.world,
        )
        .unwrap();
        r.epoch = epoch;
        r.fact(PlatformFact::Subscribed(limited(false, false)));
        r.answer(Request::ReadPause, Reply::Pause(held()));
        if epoch == 2 {
            r.update("A", Status::Fulfilled);
        }
        r.review();
        r.line(&format!("checked {epoch}"));
        r.line(&format!("resume {epoch}"));
        assert!(!r.cycle.ready().unwrap());
        assert!(r.cycle.pop().is_none());
        assert_row(
            &r.db,
            "SELECT manual_result='CANCELED' AND desired='CANCELED' AND observed='FULFILLED' FROM operations",
        );
        assert!(r.cycle.step(r.now, Input::Quit, &mut r.world).is_err());
    }
}
