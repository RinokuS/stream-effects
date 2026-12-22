mod common;
#[path = "common/cycle.rs"]
mod cycle;
use common::assert_row;
use cycle::*;
use stream_effects::*;

#[test]
fn incomplete_scan_requests_protection_when_group_is_still_verified() {
    let mut r = Rig::ready();
    reconnect(&mut r);
    r.answer(Request::Pending(None), Reply::Unavailable);
    r.answer(Request::ReadPause, Reply::Pause(pause(None)));
    r.answer(Request::Pause, Reply::Accepted);
    r.answer(Request::ReadPause, Reply::Pause(pause(Some("own"))));
    assert!(!r.cycle.ready().unwrap());
    assert!(r.cycle.pop().is_none());
}

#[test]
fn pending_read_contradicted_by_complete_empty_page_requires_review() {
    let mut r = Rig::ready();
    r.start();
    r.tick(10);
    reconnect(&mut r);
    r.answer(
        Request::Read(purchase("A")),
        status("A", Status::Unfulfilled),
    );
    r.answer(Request::Pending(None), page(&[], None));
    while let Some(q) = r.cycle.pop() {
        assert!(!matches!(q.request, Request::Change(..)))
    }
    r.step(Input::Checked);
    assert!(!r.cycle.ready().unwrap());
}

fn reconnect(r: &mut Rig) {
    r.fact(PlatformFact::Disconnected);
    r.epoch += 1;
    r.fact(PlatformFact::Subscribed(Profile::Synthetic));
    r.answer(Request::ReadPause, Reply::Pause(pause(None)));
}

#[test]
fn loss_of_request_or_only_response_rechecks_before_retry() {
    for (state, settled, retry) in [
        (Status::Unfulfilled, true, true),
        (Status::Fulfilled, true, false),
        (Status::Canceled, true, false),
        (Status::Unfulfilled, false, false),
    ] {
        let mut r = Rig::ready();
        r.start();
        r.tick(10);
        r.answer(
            Request::Read(purchase("A")),
            status("A", Status::Unfulfilled),
        );
        r.next(Request::ReadPause);
        let previous = r.next(Request::Change(purchase("A"), Status::Fulfilled));
        reconnect(&mut r);
        r.step(Input::Network(
            1,
            PlatformFact::Reply(previous, Reply::Accepted),
        ));
        r.answer(
            Request::Read(purchase("A")),
            Reply::Status {
                purchase: purchase("A"),
                status: state,
                settled,
            },
        );
        let pending = if state == Status::Unfulfilled {
            vec!["A"]
        } else {
            vec![]
        };
        r.answer(Request::Pending(None), page(&pending, None));
        if retry {
            r.answer(
                Request::Change(purchase("A"), Status::Fulfilled),
                Reply::Accepted,
            );
            r.update("A", Status::Fulfilled);
        }
        assert!(r.cycle.pop().is_none());
        r.step(Input::Checked);
        assert_eq!(
            r.cycle.ready().unwrap(),
            retry || state == Status::Fulfilled
        );
        assert_row(&r.db, "SELECT desired='FULFILLED' FROM operations");
        assert_eq!(r.world.starts, 1);
    }
}

#[test]
fn complete_pages_and_events_are_united_before_changing_results() {
    let mut r = Rig::new();
    r.fact(PlatformFact::Subscribed(Profile::Synthetic));
    r.answer(Request::ReadPause, Reply::Pause(pause(None)));
    r.answer(Request::Pending(None), page(&["A"], Some("next")));
    let next = r.next(Request::Pending(Some("next".into())));
    r.buy("B");
    r.buy("B");
    let mut foreign = purchase("foreign");
    foreign.reward_id = Some("other".into());
    r.fact(PlatformFact::Event(Inbound::Purchase(foreign)));
    assert!(r.cycle.pop().is_none());
    assert_row(&r.db, "SELECT count(*)=0 FROM operations");
    r.fact(PlatformFact::Reply(next, page(&["C"], None)));
    r.answer(Request::Pending(None), page(&["A", "B", "C"], None));
    assert_row(
        &r.db,
        "SELECT count(*)=3 FROM operations WHERE reason='missed' AND desired='CANCELED' AND phase='done'",
    );
    for id in ["A", "B", "C"] {
        r.answer(Request::Read(purchase(id)), status(id, Status::Unfulfilled));
    }
    for id in ["A", "B", "C"] {
        r.answer(
            Request::Change(purchase(id), Status::Canceled),
            Reply::Accepted,
        );
        r.update(id, Status::Canceled);
    }
    r.step(Input::Checked);
    assert!(r.cycle.ready().unwrap());
    assert_eq!(r.world.starts, 0);
    r.buy("A");
    assert!(r.cycle.pop().is_none());
}

#[test]
fn incomplete_lists_repeat_or_drop_never_open() {
    for case in 0..5 {
        let mut r = Rig::ready();
        reconnect(&mut r);
        r.answer(Request::Pending(None), page(&["A"], Some("cursor")));
        let id = r.next(Request::Pending(Some("cursor".into())));
        match case {
            0 => r.fact(PlatformFact::Reply(id, page(&["B"], Some("cursor")))),
            1 => r.fact(PlatformFact::Reply(id, page(&["A"], Some("changed")))),
            2 => r.fact(PlatformFact::Reply(id, Reply::Unavailable)),
            3 => r.fact(PlatformFact::Reply(
                id,
                Reply::Page {
                    pending: vec![],
                    next: None,
                    complete: false,
                },
            )),
            _ => {
                r.fact(PlatformFact::Disconnected);
                r.fact(PlatformFact::Reply(id, page(&[], None)))
            }
        }
        r.step(Input::Checked);
        r.step(Input::Resume);
        assert!(!r.cycle.ready().unwrap());
        assert_row(&r.db, "SELECT count(*)=0 FROM operations");
        assert_row(&r.db, "SELECT manual_check FROM session");
        while let Some(q) = r.cycle.pop() {
            assert!(matches!(q.request, Request::ReadPause | Request::Pause));
        }
    }
}

#[test]
fn active_key_during_reconciliation_keeps_original_deadline() {
    let mut r = Rig::ready();
    r.start();
    r.tick(3);
    r.fact(PlatformFact::Disconnected);
    r.epoch += 1;
    r.fact(PlatformFact::Subscribed(Profile::Synthetic));
    r.answer(Request::ReadPause, Reply::Pause(pause(Some("own"))));
    r.answer(Request::Pending(None), page(&["A"], None));
    assert!(r.cycle.pop().is_none());
    r.tick(9);
    assert_eq!((r.world.screen, r.world.starts), (1, 1));
    r.tick(10);
    assert_eq!(r.world.restores, 1);
    assert_row(
        &r.db,
        "SELECT desired='FULFILLED' AND elapsed_ms=10000 FROM operations",
    );
    assert!(!r.cycle.ready().unwrap());
}

#[test]
fn no_profile_cannot_be_overridden() {
    let mut r = Rig::new();
    r.fact(PlatformFact::Subscribed(Profile::Unavailable));
    r.step(Input::Check);
    r.step(Input::Checked);
    r.step(Input::Resume);
    r.buy("A");
    assert!(r.cycle.pop().is_none());
    assert_row(&r.db, "SELECT count(*)=0 FROM operations");
}
