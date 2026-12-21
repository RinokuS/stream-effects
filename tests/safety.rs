use rusqlite::Connection;
use std::time::Duration;
use stream_effects::{Engine, Event, Resource, Status, World};

mod common;
use common::{assert_row, reward};

#[test]
fn stop_at_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        mouse: 37,
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(
            Duration::ZERO,
            &[reward("r1", "reward-sensitivity")],
            &mut world,
        )
        .unwrap();
    let t = Duration::from_secs(10);
    let events = [reward("r2", "reward-blur"), Event::Stop, Event::Resume];
    engine.advance_to(t, &events, &mut world).unwrap();
    assert_eq!(world.mouse, 37);
    assert_eq!(world.restores, 1);
    assert_eq!(world.starts, 1);
    assert_eq!(world.rewards["r1"], Status::Canceled);
    assert_eq!(world.rewards["r2"], Status::Canceled);
    assert!(world.paused);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT phase = 'done' AND reason = 'stopped' AND ended_ms = 10000
         AND desired = 'CANCELED' AND observed = 'CANCELED' FROM operations WHERE operation_id = 'r1'",
    );
    engine.advance_to(t, &[Event::Stop], &mut world).unwrap();
    engine.shutdown(&mut world).unwrap();
    drop(engine);
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(Duration::ZERO, &[reward("r3", "reward-blur")], &mut world)
        .unwrap();
    assert_eq!(world.rewards["r3"], Status::Canceled);
    assert_eq!(world.restores, 1);
    engine.advance_to(t, &[Event::Resume], &mut world).unwrap();
    assert!(!world.paused);
    engine
        .advance_to(t, &[reward("r4", "reward-blur")], &mut world)
        .unwrap();
    assert_eq!(world.starts, 2);
}

#[test]
fn late_stop_does_not_cancel_earlier_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(Duration::ZERO, &[reward("r1", "reward-blur")], &mut world)
        .unwrap();
    engine
        .advance_to(Duration::from_secs(11), &[Event::Stop], &mut world)
        .unwrap();
    assert_eq!(world.rewards["r1"], Status::Fulfilled);
    assert_eq!(world.restores, 1);
    assert!(world.paused);
}

#[test]
fn failed_deadline_confirmation_does_not_skip_later_stop() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(Duration::ZERO, &[reward("r1", "reward-blur")], &mut world)
        .unwrap();
    world.rewards.insert("r1".into(), Status::Canceled);
    let error = engine
        .advance_to(Duration::from_secs(11), &[Event::Stop], &mut world)
        .unwrap_err();
    assert!(error.to_string().contains("не совпадает"), "{error}");
    assert_eq!(world.restores, 1);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT phase = 'done' AND ended_ms = 10000 AND reason IS NULL
         AND desired = 'FULFILLED' AND observed = 'CANCELED' FROM operations WHERE operation_id = 'r1'",
    );
    engine
        .advance_to(
            Duration::from_secs(12),
            &[reward("r2", "reward-blur")],
            &mut world,
        )
        .unwrap();
    assert_eq!(world.starts, 1);
    assert_eq!(world.rewards["r2"], Status::Canceled);
    assert!(engine.stopped().unwrap());
    assert!(world.paused);
}

#[test]
fn invalid_event_does_not_prevent_stop_or_later_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(Duration::ZERO, &[reward("r1", "reward-blur")], &mut world)
        .unwrap();
    let events = [
        reward("", "reward-blur"),
        Event::Stop,
        reward("r2", "reward-blur"),
    ];
    engine
        .advance_to(Duration::from_secs(1), &events, &mut world)
        .unwrap_err();
    assert_eq!(world.restores, 1);
    assert_eq!(world.rewards["r1"], Status::Canceled);
    assert_eq!(world.rewards["r2"], Status::Canceled);
}

#[test]
fn rejected_stop_write_still_restores_and_prevents_new_starts() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(Duration::ZERO, &[reward("r1", "reward-blur")], &mut world)
        .unwrap();
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_stop BEFORE UPDATE ON session
         WHEN NEW.stopped BEGIN SELECT RAISE(ABORT, 'stop'); END;",
    )
    .unwrap();
    let t = Duration::from_secs(1);
    engine
        .advance_to(t, &[Event::Stop], &mut world)
        .unwrap_err();
    assert_eq!(world.screen, 0);
    assert_eq!(world.restores, 1);
    assert!(world.paused);
    engine
        .advance_to(t, &[reward("r2", "reward-blur")], &mut world)
        .unwrap_err();
    assert_eq!(world.starts, 1);
}

#[test]
fn stop_before_apply() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        stop_before_apply: true,
        screen: 37,
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let events = [
        reward("r1", "reward-blur"),
        Event::Resume,
        reward("r2", "reward-sensitivity"),
    ];
    engine
        .advance_to(Duration::ZERO, &events, &mut world)
        .unwrap();
    let writes = world.starts + world.restores;
    assert_eq!(writes, 0);
    assert!(world.paused);
    assert_eq!(world.rewards["r1"], Status::Canceled);
    assert_eq!(world.rewards["r2"], Status::Canceled);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT phase = 'done' AND snapshot = 37 AND started_ms IS NULL AND reason = 'stopped'
         FROM operations WHERE operation_id = 'r1'",
    );
}

#[test]
fn partial_then_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        mouse: 37,
        partial_apply: Some(Resource::Mouse),
        fail_restore: Some(Resource::Mouse),
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let events = [
        reward("r1", "reward-sensitivity"),
        reward("r2", "reward-blur"),
    ];
    engine
        .advance_to(Duration::ZERO, &events, &mut world)
        .unwrap();
    assert_ne!(world.mouse, 37);
    assert_ne!(world.mouse, 80);
    assert_eq!(world.rewards["r1"], Status::Canceled);
    assert_eq!(world.rewards["r2"], Status::Canceled);
    assert!(
        engine
            .log
            .iter()
            .any(|line| line.contains("blocked") && line.contains("r1"))
    );
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    let blocked = "SELECT phase = 'blocked' AND snapshot = 37 AND reason = 'partial_apply'
                   AND desired = 'CANCELED' AND observed = 'CANCELED'
                   FROM operations WHERE operation_id = 'r1'";
    assert_row(&db, blocked);
    let retry = Event::RetryRestore(Resource::Mouse);
    let t = Duration::from_secs(2);
    engine
        .advance_to(t, &[retry.clone(), Event::Resume], &mut world)
        .unwrap();
    assert_row(&db, blocked);
    assert!(world.paused);
    world.fail_restore = None;
    engine
        .advance_to(t, &[Event::RetryRestore(Resource::Screen)], &mut world)
        .unwrap();
    assert_row(&db, blocked);
    engine
        .advance_to(t, &[retry.clone(), retry], &mut world)
        .unwrap();
    assert_eq!(world.mouse, 37);
    assert_eq!(world.restores, 1);
    assert!(!world.paused);
    assert_row(
        &db,
        "SELECT phase = 'done' AND snapshot = 37 AND reason = 'partial_apply' AND ended_ms = 0
         AND desired = 'CANCELED' AND observed = 'CANCELED' FROM operations WHERE operation_id = 'r1'",
    );
    engine
        .advance_to(t, &[reward("r3", "reward-blur")], &mut world)
        .unwrap();
    assert_eq!(world.starts, 2);
}

#[test]
fn failed_verification_restores_before_next_purchase() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        screen: 37,
        fail_verify: Some(Resource::Screen),
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let events = [
        reward("r1", "reward-blur"),
        reward("r2", "reward-sensitivity"),
    ];
    engine
        .advance_to(Duration::ZERO, &events, &mut world)
        .unwrap();
    assert_eq!(world.screen, 37);
    assert_eq!(world.restores, 1);
    assert_eq!(world.rewards["r1"], Status::Canceled);
    assert_eq!(world.rewards["r2"], Status::Unfulfilled);
    assert_eq!(world.starts, 2);
}

#[test]
fn failed_activation_uses_the_same_rollback_and_stops_the_batch() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_active BEFORE UPDATE ON operations
         WHEN NEW.phase = 'active' BEGIN SELECT RAISE(ABORT, 'activation'); END;",
    )
    .unwrap();
    let events = [reward("r1", "reward-blur"), reward("r2", "reward-blur")];
    let error = engine
        .advance_to(Duration::ZERO, &events, &mut world)
        .unwrap_err();
    assert!(error.is::<rusqlite::Error>());
    assert_eq!(world.screen, 0);
    assert_eq!(world.restores, 1);
    assert!(!world.rewards.contains_key("r2"));
    assert_eq!(world.rewards["r1"], Status::Canceled);
    assert_row(
        &db,
        "SELECT phase = 'done' AND desired = 'CANCELED' AND reason IS NOT NULL
         FROM operations WHERE operation_id = 'r1'",
    );
}

#[test]
fn failed_deadline_restore_cancels_and_manual_fix_needs_verification() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        fail_restore: Some(Resource::Screen),
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(Duration::ZERO, &[reward("r1", "reward-blur")], &mut world)
        .unwrap();
    let t = Duration::from_secs(10);
    engine
        .advance_to(t, &[reward("r2", "reward-sensitivity")], &mut world)
        .unwrap();
    assert_eq!(world.rewards["r1"], Status::Canceled);
    assert_eq!(world.rewards["r2"], Status::Canceled);
    world.screen = 0;
    let restores = world.restores;
    engine
        .advance_to(t, &[reward("r3", "reward-blur")], &mut world)
        .unwrap();
    assert_eq!(world.rewards["r3"], Status::Canceled);
    engine
        .advance_to(t, &[Event::RetryRestore(Resource::Screen)], &mut world)
        .unwrap();
    assert_eq!(world.restores, restores);
    assert!(!world.paused);
    assert_eq!(world.rewards["r1"], Status::Canceled);
}
