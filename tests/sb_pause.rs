mod common;
#[path = "common/cycle.rs"]
mod cycle;
use common::assert_row;
use cycle::*;
use stream_effects::*;

#[test]
fn manual_hold_needs_transition_from_free_and_never_releases() {
    for initial in [
        Reply::Unavailable,
        Reply::Pause(held()),
        Reply::Pause(pause(None)),
    ] {
        let mut r = Rig::new();
        r.fact(PlatformFact::Subscribed(limited(true, true)));
        r.answer(Request::ReadPause, Reply::Pause(pause(None)));
        r.answer(Request::Pending(None), page(&[], None));
        r.step(Input::Checked);
        r.buy("A");
        let free = matches!(&initial,Reply::Pause(p) if !p.paused);
        r.answer(Request::ReadPause, initial);
        if free {
            r.answer(Request::Pause, Reply::Accepted);
            assert_eq!(r.world.starts, 0);
            r.answer(Request::ReadPause, Reply::Pause(held()));
            r.answer(
                Request::Read(purchase("A")),
                status("A", Status::Unfulfilled),
            );
            r.tick(10);
            r.next(Request::Read(purchase("A")));
            assert_row(
                &r.db,
                "SELECT pause_phase='held_manual' AND owner IS NULL FROM binding",
            );
        }
        assert_eq!(r.world.starts, usize::from(free));
        assert!(!r.cycle.ready().unwrap());
        assert!(r.cycle.pop().is_none());
    }
}

#[test]
fn another_author_winning_the_race_is_not_our_pause() {
    let mut r = Rig::ready();
    r.buy("A");
    r.answer(Request::ReadPause, Reply::Pause(pause(None)));
    r.answer(Request::Pause, Reply::Accepted);
    r.answer(Request::ReadPause, Reply::Pause(pause(Some("external"))));
    assert_row(&r.db, "SELECT pause_phase='uncertain' FROM binding");
    assert_row(&r.db, "SELECT desired='CANCELED' FROM operations");
}

#[test]
fn release_needs_unchanged_ownership_and_guard() {
    for case in 0..5 {
        let mut r = Rig::ready();
        r.start();
        r.tick(10);
        r.next(Request::Read(purchase("A")));
        let mut state = pause(Some("own"));
        match case {
            1 => state.owner = Some("foreign".into()),
            2 => state.owner = None,
            3 => state.group = "changed".into(),
            4 => state.protected = false,
            _ => {}
        }
        r.answer(Request::ReadPause, Reply::Pause(state));
        if case == 0 {
            assert_row(
                &r.db,
                "SELECT original_pause=0 AND pause_phase='releasing' FROM binding",
            );
            r.answer(
                Request::Unpause {
                    owner: "own".into(),
                },
                Reply::Accepted,
            );
            r.answer(Request::ReadPause, Reply::Pause(pause(None)));
            assert_row(&r.db, "SELECT pause_phase='none' FROM binding");
        } else {
            assert!(!r.cycle.ready().unwrap());
            assert_row(&r.db, "SELECT pause_phase='uncertain' FROM binding");
        }
        assert!(r.cycle.pop().is_none());
    }
}

#[test]
fn never_claim_previous_unknown_or_unverified_pause() {
    for case in 0..4 {
        let mut r = Rig::ready();
        r.buy("A");
        match case {
            0 => r.answer(Request::ReadPause, Reply::Pause(pause(Some("external")))),
            1 => r.answer(Request::ReadPause, Reply::Unavailable),
            _ => {
                r.answer(Request::ReadPause, Reply::Pause(pause(None)));
                assert_row(
                    &r.db,
                    "SELECT pause_phase='requesting' AND original_pause=0 FROM binding",
                );
                if case == 2 {
                    r.next(Request::Pause);
                    r.fact(PlatformFact::Disconnected)
                } else {
                    r.answer(Request::Pause, Reply::Accepted);
                    let mut state = pause(None);
                    state.paused = true;
                    r.answer(Request::ReadPause, Reply::Pause(state));
                }
            }
        }
        assert!(!r.cycle.ready().unwrap());
        assert_eq!(r.world.starts, 0);
        assert_row(
            &r.db,
            "SELECT phase='done' AND desired='CANCELED' FROM operations",
        );
        assert_row(&r.db, "SELECT pause_phase='uncertain' FROM binding");
        while let Some(q) = r.cycle.pop() {
            assert!(!matches!(q.request, Request::Unpause { .. }));
        }
    }
}
