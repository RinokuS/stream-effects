use rusqlite::Connection;
use std::time::Duration;
use stream_effects::{Engine, Event, Kind, RawPurchase, Resource, Status, World};

fn reward(id: &str, reward: &str) -> Event {
    Event::Purchase(RawPurchase {
        source: "twitch-sim".into(),
        kind: Kind::Points,
        operation_id: id.into(),
        reward_id: Some(reward.into()),
        preset: None,
        text: String::new(),
        transport_id: String::new(),
    })
}

#[track_caller]
fn assert_row(db: &Connection, sql: &str) {
    let matches: bool = db.query_row(sql, [], |r| r.get(0)).unwrap();
    assert!(matches, "{sql}");
}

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
}

#[test]
fn unsupported_events_are_explicit_errors() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let donation = Event::Purchase(RawPurchase {
        source: "payment-sim".into(),
        kind: Kind::Donation,
        operation_id: "p1".into(),
        reward_id: None,
        preset: Some("blur".into()),
        text: String::new(),
        transport_id: String::new(),
    });
    for event in [
        Event::Stop,
        Event::Resume,
        Event::RetryRestore(Resource::Screen),
        donation,
        Event::Disconnect,
        Event::Reconnect,
        Event::ManualCheckComplete,
    ] {
        assert!(
            engine
                .advance_to(Duration::ZERO, &[event], &mut world)
                .is_err()
        );
    }
    assert_eq!(world.starts, 0);
}
