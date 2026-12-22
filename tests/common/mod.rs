#![allow(dead_code)]
use futures_util::{SinkExt, StreamExt};
use rusqlite::Connection;
use serde_json::{Value, json};
use stream_effects::{Event, Kind, RawPurchase};
use tokio::io::DuplexStream;
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::Role},
};

pub fn config() -> Value {
    json!({"port":8080,"auth":"disabled","broadcaster_id":"42","reward_id":"fake-reward",
           "group":"fake-group","preset":"blur","actions":{"pause":"a","unpause":"b","cancel":"c","fulfill":"d"}})
}

pub fn directory(value: &Value) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(".local/streamerbot");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.json"), value.to_string()).unwrap();
    root
}

pub fn session() -> Value {
    serde_json::from_str(include_str!("../fixtures/streamerbot/session.json")).unwrap()
}

pub fn events() -> Vec<Value> {
    serde_json::from_str(include_str!("../fixtures/streamerbot/events.json")).unwrap()
}

pub type Socket = WebSocketStream<DuplexStream>;

pub async fn pair() -> (Socket, Socket) {
    let (a, b) = tokio::io::duplex(8192);
    (
        Socket::from_raw_socket(a, Role::Client, None).await,
        Socket::from_raw_socket(b, Role::Server, None).await,
    )
}

pub async fn send(ws: &mut Socket, v: &Value) {
    ws.send(Message::Text(v.to_string().into())).await.unwrap();
}

pub async fn request(ws: &mut Socket, name: &str) -> Value {
    let frame = ws.next().await.unwrap().unwrap();
    let v: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert_eq!(v["request"], name);
    v
}

pub async fn advance(seconds: u64) {
    tokio::time::advance(std::time::Duration::from_secs(seconds)).await;
}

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
