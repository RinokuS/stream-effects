mod common;
#[path = "common/cycle.rs"]
mod cycle;
use common::assert_row;
use cycle::*;
use stream_effects::*;

#[test]
fn first_change_needs_continuity_not_invented_reads() {
    for lost in [false, true] {
        let mut r = Rig::limited_ready();
        r.buy("A");
        r.buy("B");
        r.buy("A");
        let pause_id = r.next(Request::ReadPause);
        r.answer(
            Request::Change(purchase("B"), Status::Canceled),
            Reply::Accepted,
        );
        r.update("B", Status::Canceled);
        r.fact(PlatformFact::Reply(pause_id, Reply::Pause(pause(None))));
        r.answer(Request::Pause, Reply::Accepted);
        assert_eq!(r.world.starts, 0);
        r.answer(Request::ReadPause, Reply::Pause(held()));
        assert_eq!(r.world.starts, 1);
        assert_row(
            &r.db,
            "SELECT pause_phase='held_manual' AND owner IS NULL AND original_pause=0 FROM binding",
        );
        if lost {
            r.fact(PlatformFact::Disconnected);
            r.epoch += 1;
            r.fact(PlatformFact::Subscribed(limited(false, false)));
            r.answer(Request::ReadPause, Reply::Pause(held()));
        }
        r.tick(10);
        assert_eq!((r.world.screen, r.world.restores), (37, 1));
        if !lost {
            r.answer(
                Request::Change(purchase("A"), Status::Fulfilled),
                Reply::Accepted,
            );
            r.buy("A");
            r.tick(15);
        }
        assert_row(
            &r.db,
            "SELECT desired='FULFILLED' AND observed IS NOT 'FULFILLED' FROM operations WHERE seq=1",
        );
        assert!(!r.cycle.ready().unwrap());
        assert!(r.cycle.pop().is_none());
    }
}

#[test]
fn early_final_blocks_first_change_and_start() {
    let mut r = Rig::limited_ready();
    r.buy("A");
    r.answer(Request::ReadPause, Reply::Pause(pause(None)));
    r.answer(Request::Pause, Reply::Accepted);
    r.update("A", Status::Fulfilled);
    r.answer(Request::ReadPause, Reply::Pause(held()));
    assert_eq!(r.world.starts, 0);
    assert!(r.cycle.pop().is_none());
    assert!(!r.cycle.ready().unwrap());
}

#[test]
fn terminal_before_add_does_not_even_reserve() {
    let mut r = Rig::ready();
    r.update("late", Status::Canceled);
    r.buy("late");
    assert!(r.cycle.pop().is_none());
    assert_row(&r.db, "SELECT count(*)=0 FROM operations");
}

#[test]
fn stop_during_freshness_read_can_only_cancel_once() {
    let mut r = Rig::ready();
    r.buy("A");
    r.hold();
    let read = r.next(Request::Read(purchase("A")));
    r.step(Input::Stop);
    r.fact(PlatformFact::Reply(read, status("A", Status::Unfulfilled)));
    let mut changes = 0;
    while let Some(q) = r.cycle.pop() {
        match q.request {
            Request::Read(_) => r.fact(PlatformFact::Reply(q.id, status("A", Status::Unfulfilled))),
            Request::Change(_, Status::Canceled) => changes += 1,
            _ => panic!("допуск потерян"),
        }
    }
    assert_eq!(changes, 1);
    assert_eq!(r.world.starts, 0);
}

#[test]
fn ok_without_observation_eventually_requires_review() {
    let mut r = Rig::ready();
    r.start();
    r.buy("B");
    r.answer(
        Request::Read(purchase("B")),
        status("B", Status::Unfulfilled),
    );
    r.answer(
        Request::Change(purchase("B"), Status::Canceled),
        Reply::Accepted,
    );
    r.tick(6);
    assert_row(&r.db, "SELECT manual_check FROM session");
    r.tick(10);
    assert_eq!(r.world.restores, 1);
    assert!(r.cycle.pop().is_none());
}

#[test]
fn reserve_before_io_competitor_and_duplicate() {
    let mut r = Rig::ready();
    r.buy("A");
    r.buy("A");
    r.buy("B");
    assert_row(
        &r.db,
        "SELECT count(*)=2 AND sum(phase='reserved')=1 AND sum(desired='CANCELED')=1 FROM operations",
    );
    let id = r.next(Request::ReadPause);
    r.answer(
        Request::Read(purchase("B")),
        status("B", Status::Unfulfilled),
    );
    r.answer(
        Request::Change(purchase("B"), Status::Canceled),
        Reply::Accepted,
    );
    assert!(r.cycle.pop().is_none());
    assert_row(
        &r.db,
        "SELECT observed='UNFULFILLED' FROM operations WHERE operation_id='B'",
    );
    r.update("B", Status::Canceled);
    r.fact(PlatformFact::Reply(id, Reply::Pause(pause(None))));
    r.answer(Request::Pause, Reply::Accepted);
    r.answer(Request::ReadPause, Reply::Pause(pause(Some("own"))));
    assert_eq!(r.world.starts, 0);
    r.tick(2);
    r.answer(
        Request::Read(purchase("A")),
        status("A", Status::Unfulfilled),
    );
    r.tick(11);
    assert_eq!((r.world.screen, r.world.starts), (1, 1));
    assert_row(
        &r.db,
        "SELECT snapshot=37 AND desired IS NULL AND phase='active' FROM operations WHERE operation_id='A'",
    );
    assert!(r.cycle.pop().is_none());
    r.tick(12);
    assert_eq!((r.world.screen, r.world.restores), (37, 1));
    assert_row(
        &r.db,
        "SELECT elapsed_ms=10000 AND started_ms=2000 AND desired='FULFILLED' AND phase='done' FROM operations WHERE operation_id='A'",
    );
    r.answer(
        Request::Read(purchase("A")),
        status("A", Status::Unfulfilled),
    );
    r.next(Request::ReadPause);
    let change = r.next(Request::Change(purchase("A"), Status::Fulfilled));
    r.update("A", Status::Fulfilled);
    r.update("A", Status::Fulfilled);
    r.fact(PlatformFact::Reply(change, Reply::Accepted));
    r.update("A", Status::Unfulfilled);
    assert_row(
        &r.db,
        "SELECT count(*)=2 FROM operations WHERE desired=observed",
    );
    assert_eq!(
        r.cycle
            .log()
            .iter()
            .filter(|s| s.contains("FULFILLED confirmed"))
            .count(),
        1
    );
    assert!(r.cycle.pop().is_none());
    assert!(r.world.rewards.is_empty() && r.world.commands == 0);
    r.update("A", Status::Canceled);
    assert!(!r.cycle.ready().unwrap());
    assert_row(
        &r.db,
        "SELECT observed='FULFILLED' FROM operations WHERE operation_id='A'",
    );
}

#[test]
fn conflict_or_terminal_before_start_cannot_run() {
    for changed in [true, false] {
        let mut r = Rig::ready();
        r.buy("A");
        r.hold();
        let id = r.next(Request::Read(purchase("A")));
        if changed {
            let mut other = purchase("A");
            other.preset = Preset::Sensitivity;
            r.fact(PlatformFact::Event(Inbound::Purchase(other)));
        } else {
            r.update("A", Status::Fulfilled)
        }
        r.fact(PlatformFact::Reply(id, status("A", Status::Unfulfilled)));
        assert_eq!(r.world.starts, 0);
        assert!(!r.cycle.ready().unwrap());
        assert_row(
            &r.db,
            "SELECT count(*)=1 AND desired='CANCELED' AND phase='done' FROM operations",
        );
    }
}

#[test]
fn partial_apply_and_failed_restore_keep_cancel() {
    for failed in [false, true] {
        let mut r = Rig::ready();
        if failed {
            r.world.fail_restore = Some(Resource::Screen)
        } else {
            r.world.partial_apply = Some(Resource::Screen)
        }
        r.start();
        r.tick(10);
        assert_row(
            &r.db,
            "SELECT desired='CANCELED' AND snapshot=37 FROM operations",
        );
        if failed {
            assert_row(&r.db, "SELECT phase='blocked' FROM operations");
            assert!(!r.cycle.ready().unwrap());
            r.world.fail_restore = None;
        }
        r.step(Input::Retry);
        r.step(Input::Retry);
        assert_row(
            &r.db,
            "SELECT phase='done' AND desired='CANCELED' FROM operations",
        );
        assert_eq!((r.world.screen, r.world.restores), (37, 1));
    }
}
