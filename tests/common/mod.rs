use rusqlite::Connection;
use stream_effects::{Event, Kind, RawPurchase};

pub fn reward(id: &str, reward: &str) -> Event {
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
pub fn assert_row(db: &Connection, sql: &str) {
    let matches: bool = db.query_row(sql, [], |r| r.get(0)).unwrap();
    assert!(matches, "{sql}");
}
