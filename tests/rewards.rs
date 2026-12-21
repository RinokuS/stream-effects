use rusqlite::Connection;
use std::time::Duration;
use stream_effects::{Engine, Event, Status, World};

mod common;
use common::{assert_row, reward};

#[test]
fn one_winner() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let first = reward("r1", "reward-blur");
    let changed = reward("r1", "reward-sensitivity");
    let second = reward("r2", "reward-sensitivity");
    engine
        .advance_to(
            Duration::ZERO,
            &[first.clone(), changed, second],
            &mut world,
        )
        .unwrap_err();
    assert_eq!(world.starts, 1);
    assert!(world.paused);
    assert_eq!(world.rewards.get("r2"), Some(&Status::Canceled));
    assert_eq!(world.rewards["r1"], Status::Unfulfilled);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT phase = 'done' AND desired = 'CANCELED' AND observed = 'CANCELED'
         FROM operations WHERE operation_id = 'r2'",
    );

    engine
        .advance_to(Duration::ZERO, &[first], &mut world)
        .unwrap();
    assert_eq!(world.rewards["r1"], Status::Unfulfilled);
    engine
        .advance_to(Duration::from_secs(13), &[], &mut world)
        .unwrap();
    assert_eq!(world.starts, 1);
    assert_eq!(world.restores, 1);
    assert!(!world.paused);
    assert_eq!(world.rewards["r1"], Status::Fulfilled);
    assert_row(
        &db,
        "SELECT reward_id = 'reward-blur' AND preset = 'blur' AND ended_ms = 10000
         FROM operations WHERE operation_id = 'r1'",
    );
    assert!(engine.advance_to(Duration::ZERO, &[], &mut world).is_err());
}

#[test]
fn late_final_rewards_are_recorded_without_effect_or_platform_command() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    for (id, status) in [("c", Status::Canceled), ("f", Status::Fulfilled)] {
        world.add_reward(id, "reward-blur");
        world.rewards.insert(id.into(), status);
    }
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let events = [reward("c", "reward-blur"), reward("f", "reward-blur")];
    engine
        .advance_to(Duration::ZERO, &events, &mut world)
        .unwrap_err();
    assert_eq!((world.starts, world.commands), (0, 0));
    assert_eq!(world.rewards["c"], Status::Canceled);
    assert_eq!(world.rewards["f"], Status::Fulfilled);
    assert!(engine.manual_check().unwrap());
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT count(*) = 2 FROM operations WHERE phase = 'done' AND snapshot IS NULL
         AND desired = 'CANCELED' AND observed = CASE operation_id WHEN 'c' THEN 'CANCELED' ELSE 'FULFILLED' END",
    );
    engine
        .advance_to(Duration::ZERO, &[Event::ManualCheckComplete], &mut world)
        .unwrap();
    let mut empty = World::default();
    engine
        .advance_to(Duration::ZERO, &events, &mut empty)
        .unwrap();
    assert_eq!((empty.starts, empty.commands), (0, 0));
    assert!(empty.rewards.is_empty());
}

#[test]
fn mismatched_platform_reward_is_not_applied_or_canceled() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    world.add_reward("other", "foreign");
    let events = [reward("other", "reward-blur")];
    engine
        .advance_to(Duration::ZERO, &events, &mut world)
        .unwrap_err();
    assert_eq!((world.starts, world.commands), (0, 0));
    assert_eq!(world.reward_ids["other"], "foreign");
    assert_eq!(world.rewards["other"], Status::Unfulfilled);
    assert!(engine.manual_check().unwrap());
}

#[test]
fn invalid_purchase_does_not_skip_later_rewards() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let events = [
        reward("", "reward-blur"),
        reward("r1", "reward-blur"),
        reward("r2", "reward-sensitivity"),
    ];
    engine
        .advance_to(Duration::ZERO, &events, &mut world)
        .unwrap_err();
    assert_eq!(world.starts, 1);
    assert_eq!(world.rewards["r1"], Status::Unfulfilled);
    assert_eq!(world.rewards["r2"], Status::Canceled);
}

#[test]
fn restore_before_confirm() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        mouse: 37,
        paused: true,
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let event = reward("r1", "reward-sensitivity");
    engine
        .advance_to(Duration::ZERO, &[event], &mut world)
        .unwrap();
    engine
        .advance_to(Duration::from_millis(9999), &[], &mut world)
        .unwrap();
    assert_ne!(world.mouse, 37);
    assert_eq!(world.rewards["r1"], Status::Unfulfilled);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT phase = 'active' AND snapshot = 37 AND desired IS NULL AND observed IS NULL
         FROM operations WHERE operation_id = 'r1'",
    );
    engine
        .advance_to(Duration::from_secs(10), &[], &mut world)
        .unwrap();
    assert_eq!(world.mouse, 37);
    assert_eq!(world.restores, 1);
    assert!(world.paused);
    assert_eq!(world.rewards["r1"], Status::Fulfilled);
    assert_row(
        &db,
        "SELECT phase = 'done' AND desired = 'FULFILLED' AND observed = 'FULFILLED'
         AND started_ms = 0 AND ended_ms = 10000 AND elapsed_ms = 10000
         FROM operations WHERE operation_id = 'r1'",
    );
    engine.shutdown(&mut world).unwrap();
    assert!(world.paused);
}

#[test]
fn already_restored_is_not_written_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        screen: 37,
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(Duration::ZERO, &[reward("r1", "reward-blur")], &mut world)
        .unwrap();
    assert_ne!(world.screen, 37);
    world.screen = 37;
    engine
        .advance_to(Duration::from_secs(10), &[], &mut world)
        .unwrap();
    assert_eq!(world.restores, 0);
    assert_eq!(world.rewards["r1"], Status::Fulfilled);
}

#[test]
fn no_application_without_a_committed_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_snapshot BEFORE UPDATE ON operations
         WHEN NEW.phase = 'armed' BEGIN SELECT RAISE(ABORT, 'snapshot'); END;",
    )
    .unwrap();
    let events = [
        reward("", "reward-blur"),
        reward("r1", "reward-blur"),
        reward("r2", "reward-sensitivity"),
    ];
    let error = engine
        .advance_to(Duration::ZERO, &events, &mut world)
        .unwrap_err();
    assert!(error.is::<rusqlite::Error>(), "{error}");
    assert!(!world.rewards.contains_key("r2"));
    assert_eq!(world.starts, 0);
    assert!(world.paused);
    assert_row(
        &db,
        "SELECT phase = 'reserved' AND snapshot IS NULL FROM operations WHERE operation_id = 'r1'",
    );
}

#[test]
fn unsupported_deadline_does_not_change_device() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    assert!(
        engine
            .advance_to(Duration::MAX, &[reward("r1", "reward-blur")], &mut world)
            .is_err()
    );
    assert_eq!(world.starts, 0);
    assert!(!world.paused);
    assert_eq!(world.rewards.get("r1"), Some(&Status::Canceled));
    let events = [
        reward("r1", "reward-blur"),
        reward("r2", "reward-blur"),
        Event::Stop,
    ];
    engine
        .advance_to(Duration::MAX, &events, &mut world)
        .unwrap();
    assert_eq!(world.rewards["r2"], Status::Canceled);
    assert_eq!((world.starts, world.commands), (0, 2));
    assert!(world.paused);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT count(*) = 2 FROM operations WHERE phase = 'done' AND snapshot IS NULL
         AND desired = 'CANCELED' AND observed = 'CANCELED'
         AND reason = CASE operation_id WHEN 'r1' THEN 'start_failed' ELSE 'stopped' END",
    );
}

#[test]
fn connection_events_do_not_start_effects() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    for event in [
        Event::Disconnect,
        Event::Reconnect,
        Event::ManualCheckComplete,
    ] {
        engine
            .advance_to(Duration::ZERO, &[event], &mut world)
            .unwrap();
    }
    assert_eq!(world.starts, 0);
}
