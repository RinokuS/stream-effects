mod common;
use common::*;
use serde_json::{Value, json};
use stream_effects::{
    Inbound, Kind, Status,
    streamerbot::{Config, decode},
};

#[test]
fn test_updates_never_confirm_on_normal_input() {
    let c = serde_json::from_value(config()).unwrap();
    for mut v in events().into_iter().take(2) {
        v["data"]["isTest"] = json!(true);
        assert!(decode(&v.to_string(), &c).unwrap().is_none());
    }
}

#[test]
fn pair_uses_only_bound_fields() {
    let c = Config::load(
        &directory(&config())
            .path()
            .join(".local/streamerbot/config.json"),
    )
    .unwrap();
    let mut e = events();
    let parse = |v: &Value| decode(&v.to_string(), &c);
    let Some(Inbound::Purchase(p)) = parse(&e[0]).unwrap() else {
        panic!()
    };
    assert_eq!(p.key.source, "twitch");
    assert_eq!(p.key.kind, Kind::Points);
    assert_eq!(p.key.operation_id, "fake-purchase");
    assert_eq!(p.reward_id.as_deref(), Some("fake-reward"));
    assert!(!format!("{p:?}").contains("fake-text"));
    assert!(matches!(parse(&e[1]),Ok(Some(Inbound::Update(q,Status::Canceled))) if p==q));
    e[0]["id"] = json!("different");
    assert!(matches!(parse(&e[0]),Ok(Some(Inbound::Purchase(q))) if p==q));
    assert!(parse(&e[2]).unwrap().is_none());
    assert!(parse(&e[3]).is_err());
    for (field, value) in [
        ("/isTest", json!(true)),
        ("/isFromSharedChatGuest", json!(true)),
        ("/reward/id", json!("other")),
    ] {
        let mut v = e[0].clone();
        *v["data"].pointer_mut(field).unwrap() = value;
        assert!(parse(&v).unwrap().is_none());
    }
    for (field, value) in [
        ("/reward/group", json!("other")),
        ("/reward/isOurs", json!(false)),
        ("/reward/skipsQueue", json!(true)),
        ("/status", json!("unknown")),
        ("/redemptionId", json!("")),
        ("/redemptionId", json!("x\n")),
        ("/isTest", Value::Null),
    ] {
        let mut v = e[0].clone();
        *v["data"].pointer_mut(field).unwrap() = value;
        assert!(parse(&v).is_err());
    }
    for field in [
        "redemptionId",
        "reward",
        "broadcaster",
        "isFromSharedChatGuest",
        "status",
    ] {
        let mut v = e[0].clone();
        v["data"].as_object_mut().unwrap().remove(field);
        assert!(parse(&v).is_err());
    }
    e[0]["text"] = json!("a".repeat(1 << 20));
    assert!(parse(&e[0]).is_err());
}
