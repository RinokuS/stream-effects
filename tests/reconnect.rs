use rusqlite::Connection;
use std::time::Duration;
use stream_effects::{Engine, Event, Kind, RawPurchase, Status, World};

mod common;
use common::{assert_row, reward};

const END: Duration = Duration::from_secs(10);

fn payment() -> Event {
    Event::Purchase(RawPurchase {
        source: "payment-sim".into(),
        kind: Kind::Donation,
        operation_id: "payment".into(),
        reward_id: None,
        preset: Some("blur".into()),
        text: String::new(),
        transport_id: String::new(),
    })
}

#[test]
fn reward_id_is_escaped_only_for_display() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let id = "р\n1\t\x1b";
    engine
        .advance_to(Duration::ZERO, &[reward(id, "reward-blur")], &mut world)
        .unwrap();
    assert_eq!(world.rewards[id], Status::Unfulfilled);
    world.rewards.remove(id);
    let error = engine.advance_to(END, &[], &mut world).unwrap_err();
    let key = r"points:р\n1\t\u{1b}";
    assert!(error.to_string().contains(key));
    assert!(
        engine
            .log
            .iter()
            .all(|line| !line.contains(char::is_control))
    );
    assert!(
        engine
            .log
            .iter()
            .any(|line| line.contains(key) && line.contains("started"))
    );
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    let stored: String = db
        .query_row("SELECT operation_id FROM operations", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored, id);
}

#[test]
fn lost_request_vs_reply() {
    for (lost_request, commands) in [(true, 2), (false, 1)] {
        let dir = tempfile::tempdir().unwrap();
        let mut world = World {
            lose_request: lost_request,
            lose_reply: !lost_request,
            ..World::default()
        };
        let mut engine = Engine::open(dir.path(), &mut world).unwrap();
        engine
            .advance_to(Duration::ZERO, &[reward("r", "reward-blur")], &mut world)
            .unwrap();
        engine.advance_to(END, &[], &mut world).unwrap();
        let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
        assert_row(
            &db,
            "SELECT phase = 'done' AND desired = 'FULFILLED' AND observed IS NOT 'FULFILLED'
             AND ended_ms = 10000 FROM operations",
        );
        assert!(world.disconnected);
        assert_eq!(world.commands, 1);
        assert_eq!(world.rewards["r"] == Status::Unfulfilled, lost_request);
        assert!(!engine.log.iter().any(|line| line.contains("confirmed")));
        engine
            .advance_to(END * 2, &[Event::Reconnect, Event::Reconnect], &mut world)
            .unwrap();
        let mut confirmations = engine.log.iter().filter(|line| line.ends_with("confirmed"));
        assert_eq!(
            confirmations.next().map(String::as_str),
            Some("20s points:r FULFILLED confirmed")
        );
        assert_eq!(confirmations.next(), None);
        assert_eq!(world.starts, 1);
        assert_eq!(world.restores, 1);
        assert_eq!(world.commands, commands);
        assert!(!world.paused);
        assert_row(&db, "SELECT observed = 'FULFILLED' FROM operations");
        engine.shutdown(&mut world).unwrap();
    }
}

#[test]
fn missed_rewards() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    world.add_reward("early", "reward-blur");
    world.add_reward("foreign", "other");
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    assert_eq!(world.starts, 0);
    assert_eq!(world.rewards["early"], Status::Canceled);
    engine
        .advance_to(
            Duration::ZERO,
            &[reward("live", "reward-blur"), Event::Disconnect],
            &mut world,
        )
        .unwrap();
    world.add_reward("missed", "reward-sensitivity");
    engine
        .advance_to(Duration::from_secs(3), &[Event::Reconnect], &mut world)
        .unwrap();
    assert!(world.paused);
    assert_eq!(world.rewards["live"], Status::Unfulfilled);
    assert_eq!(world.rewards["missed"], Status::Canceled);
    assert_eq!(world.rewards["foreign"], Status::Unfulfilled);
    for expected in [
        "0s points:early CANCELED confirmed",
        "3s points:missed CANCELED confirmed",
    ] {
        assert!(engine.log.iter().any(|line| line == expected));
    }
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT count(*) = 2 AND count(started_ms) = 0 FROM operations
         WHERE desired = 'CANCELED' AND observed = 'CANCELED'",
    );
    assert_row(&db, "SELECT count(*) = 3 FROM operations");
    engine
        .advance_to(END, &[reward("missed", "reward-sensitivity")], &mut world)
        .unwrap();
    assert_eq!(world.rewards["live"], Status::Fulfilled);
    assert_eq!(world.starts, 1);
    assert_eq!(world.restores, 1);
}

#[test]
fn offline_deadline_releases_resource_and_keeps_later_purchases() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        paused: true,
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(
            Duration::ZERO,
            &[reward("live", "reward-blur"), Event::Disconnect],
            &mut world,
        )
        .unwrap();
    engine
        .advance_to(END, &[reward("late", "reward-blur"), payment()], &mut world)
        .unwrap();
    assert_eq!((world.restores, world.starts, world.commands), (1, 2, 0));
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT ended_ms = 10000 AND desired = 'FULFILLED' AND observed IS NULL
         FROM operations WHERE operation_id = 'live'",
    );
    engine
        .advance_to(END * 2, &[Event::Reconnect], &mut world)
        .unwrap();
    assert_eq!(world.restores, 2);
    assert_eq!(world.rewards["live"], Status::Fulfilled);
    assert_eq!(world.rewards["late"], Status::Canceled);
    assert_eq!(world.commands, 2);
    assert!(world.paused);
    assert_eq!(world.unpause_commands, 0);
}

#[test]
fn unknown_pause() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        pause_unavailable: true,
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    assert!(world.paused);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT original_pause IS NULL AND NOT own_pause AND manual_check FROM session",
    );
    world.pause_unavailable = false;
    engine
        .advance_to(Duration::ZERO, &[Event::Reconnect, payment()], &mut world)
        .unwrap();
    assert_row(
        &db,
        "SELECT original_pause IS NULL AND NOT own_pause FROM session",
    );
    engine
        .advance_to(
            END,
            &[Event::ManualCheckComplete, Event::Resume],
            &mut world,
        )
        .unwrap();
    assert_eq!(world.unpause_commands, 0);
    assert!(world.paused);
}

#[test]
fn unknown_status_does_not_hide_other_unconfirmed_results() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let events = [
        reward("r", "reward-blur"),
        Event::Disconnect,
        reward("later", "reward-blur"),
    ];
    engine
        .advance_to(Duration::ZERO, &events, &mut world)
        .unwrap();
    world.rewards.remove("r");
    let error = engine
        .advance_to(END, &[Event::Reconnect], &mut world)
        .unwrap_err();
    assert!(error.to_string().contains("points:r"), "{error}");
    assert_eq!(world.commands, 1);
    assert_eq!(world.rewards["later"], Status::Canceled);
    assert!(
        engine
            .log
            .iter()
            .any(|line| line == "10s points:later CANCELED confirmed")
    );
    assert!(world.paused);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT desired = 'FULFILLED' AND observed IS NULL FROM operations WHERE operation_id = 'r'",
    );
    world.rewards.insert("r".into(), Status::Fulfilled);
    engine
        .advance_to(END, &[Event::Reconnect], &mut world)
        .unwrap();
    assert_row(&db, "SELECT manual_check FROM session");
    assert_eq!(world.commands, 1);
    assert!(world.paused);
}

#[test]
fn pause_query_failure_before_first_reward_prevents_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    world.pause_unavailable = true;
    engine
        .advance_to(Duration::ZERO, &[reward("r", "reward-blur")], &mut world)
        .unwrap();
    assert_eq!(world.starts, 0);
    assert_eq!(world.rewards["r"], Status::Canceled);
    assert!(world.paused);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(&db, "SELECT manual_check AND NOT own_pause FROM session");
    assert_row(
        &db,
        "SELECT phase = 'done' AND snapshot IS NULL AND desired = 'CANCELED'
         AND observed = 'CANCELED' FROM operations WHERE operation_id = 'r'",
    );
}

#[test]
fn pause_query_failure_during_reservation_keeps_admission_closed() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    world.pause_unavailable = true;
    engine
        .advance_to(Duration::ZERO, &[payment()], &mut world)
        .unwrap();
    world.pause_unavailable = false;
    engine
        .advance_to(END, &[reward("late", "reward-blur")], &mut world)
        .unwrap();
    assert_eq!(world.rewards["late"], Status::Canceled);
    assert_eq!(world.unpause_commands, 0);
    assert_eq!((world.starts, world.restores), (1, 1));
}

#[test]
fn unavailable_list_requires_manual_check_separate_from_stop() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        list_unavailable: true,
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    assert!(world.paused);
    assert!(engine.log.iter().any(|line| line.contains("список")));
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(&db, "SELECT manual_check AND NOT stopped FROM session");
    world.list_unavailable = false;
    let events = [
        Event::Reconnect,
        Event::Resume,
        reward("closed", "reward-blur"),
        payment(),
    ];
    engine
        .advance_to(Duration::ZERO, &events, &mut world)
        .unwrap();
    assert_eq!(world.rewards["closed"], Status::Canceled);
    assert_eq!(world.starts, 1);
    engine
        .advance_to(END, &[Event::Stop, Event::ManualCheckComplete], &mut world)
        .unwrap();
    assert_row(&db, "SELECT NOT manual_check AND stopped FROM session");
    assert!(world.paused);
    engine
        .advance_to(
            END,
            &[Event::Resume, reward("ok", "reward-blur")],
            &mut world,
        )
        .unwrap();
    assert_eq!(world.starts, 2);
}

#[test]
fn failed_reconnect_keeps_the_external_pause_and_reports_each_issue() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        paused: true,
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let events = [
        Event::Disconnect,
        reward("missing", "reward-blur"),
        reward("contradiction", "reward-blur"),
    ];
    engine
        .advance_to(Duration::ZERO, &events, &mut world)
        .unwrap();
    world.rewards.remove("missing");
    world
        .rewards
        .insert("contradiction".into(), Status::Fulfilled);
    world.list_unavailable = true;
    engine
        .advance_to(END, &[Event::Reconnect], &mut world)
        .unwrap_err();
    for issue in ["points:missing", "points:contradiction", "список"] {
        assert!(
            engine
                .log
                .iter()
                .any(|s| s.contains(issue) && s.contains("ручная")),
            "{issue}"
        );
    }
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT manual_check AND original_pause IS 1 AND NOT own_pause FROM session",
    );
    assert_eq!(world.commands, 0);
    assert_eq!(world.unpause_commands, 0);
}

#[test]
fn conflicting_status() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(
            Duration::ZERO,
            &[reward("bad", "reward-blur"), Event::Disconnect],
            &mut world,
        )
        .unwrap();
    world.rewards.insert("bad".into(), Status::Canceled);
    world.add_reward("missed", "reward-blur");
    let events = [Event::Reconnect, reward("late", "reward-blur"), payment()];
    let error = engine.advance_to(END, &events, &mut world).unwrap_err();
    assert!(error.to_string().contains("не совпадает"), "{error}");
    assert!(
        engine
            .log
            .iter()
            .any(|s| s.contains("bad") && s.contains("CANCELED"))
    );
    assert!(
        !engine
            .log
            .iter()
            .any(|s| s.contains("bad") && s.contains("confirmed"))
    );
    assert_eq!(world.commands, 2);
    assert_eq!(world.rewards["bad"], Status::Canceled);
    assert_eq!(world.rewards["missed"], Status::Canceled);
    assert_eq!(world.rewards["late"], Status::Canceled);
    assert_eq!(world.starts, 2);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(&db, "SELECT manual_check FROM session");
    assert_row(
        &db,
        "SELECT desired = 'FULFILLED' AND observed = 'CANCELED'
         FROM operations WHERE operation_id = 'bad'",
    );
}

#[test]
fn delivery_alone_does_not_confirm_or_skip_the_next_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        delivery_only: true,
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let events = [
        reward("live", "reward-blur"),
        reward("first", "reward-blur"),
        reward("next", "reward-blur"),
    ];
    engine
        .advance_to(Duration::ZERO, &events, &mut world)
        .unwrap_err();
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT desired = 'CANCELED' AND observed = 'UNFULFILLED'
         FROM operations WHERE operation_id = 'first'",
    );
    assert_eq!(world.rewards["next"], Status::Canceled);
    engine
        .advance_to(END, &[Event::Reconnect], &mut world)
        .unwrap();
    assert_eq!(world.rewards["first"], Status::Canceled);
    assert_eq!(world.rewards["live"], Status::Fulfilled);
    assert_eq!(world.restores, 1);
}
