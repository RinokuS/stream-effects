use super::{Config, config::valid};
use crate::{Error, Inbound, Key, Kind, Purchase, Status};
use crate::{PlatformFact, PlatformRequest, Profile, Request};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use serde_json::json;
use sha2::{Digest, Sha256};

impl Config {
    pub(crate) fn matches(&self, p: &Purchase) -> bool {
        p.key.kind == Kind::Points
            && p.key.source == "twitch"
            && valid(&p.key.operation_id)
            && p.preset == self.preset
            && p.reward_id.as_ref() == Some(&self.reward_id)
    }

    pub(crate) fn purchase(&self, key: Key) -> Purchase {
        Purchase {
            key,
            reward_id: Some(self.reward_id.clone()),
            preset: self.preset,
        }
    }
}

// Синтетический профиль позволяет проверить форму, но не открывает сетевую отправку.
pub fn action(c: &Config, profile: Profile, q: &PlatformRequest) -> Option<Value> {
    if profile == Profile::Unavailable {
        return None;
    }
    let a = c.actions.as_ref()?;
    let mut v = json!({"request":"DoAction","id":format!("{}-{}",q.epoch,q.id)});
    let id = match &q.request {
        Request::Pause => &a.pause,
        Request::Unpause { owner } if profile.protected() && valid(owner) => &a.unpause,
        Request::Change(p, status) if c.matches(p) => {
            v["args"] = json!({"rewardId":c.reward_id,"redemptionId":p.key.operation_id});
            match status {
                Status::Canceled => &a.cancel,
                Status::Fulfilled => &a.fulfill,
                _ => return None,
            }
        }
        _ => return None,
    };
    v["action"] = json!({"id":id});
    Some(v)
}

pub(super) const LIMIT: usize = 1 << 20;
pub(super) const TYPES: [&str; 2] = ["RewardRedemption", "RewardRedemptionUpdated"];

pub(super) fn test_event(v: &Value) -> bool {
    v["event"]["source"] == "Twitch"
        && v["event"]["type"]
            .as_str()
            .is_some_and(|t| TYPES.contains(&t))
        && v["data"]["isTest"] == true
}

pub(super) fn response(password: &str, salt: &str, challenge: &str) -> String {
    let hash = |a: &str, b: &str| {
        STANDARD.encode(Sha256::new().chain_update(a).chain_update(b).finalize())
    };
    hash(&hash(password, salt), challenge)
}

pub fn decode(text: &str, c: &Config) -> Result<Option<Inbound>, Error> {
    if text.len() > LIMIT {
        return Err("Превышен размер кадра".into());
    }
    let v: Value = serde_json::from_str(text).map_err(|_| "Неверный JSON")?;
    match decode_value(&v, c, false)? {
        Some(PlatformFact::Event(event)) => Ok(Some(event)),
        _ => Ok(None),
    }
}

pub(super) fn decode_value(
    v: &Value,
    c: &Config,
    isolated: bool,
) -> Result<Option<PlatformFact>, Error> {
    let event = &v["event"];
    let kind = event["type"].as_str().ok_or("Нет типа события")?;
    if event["source"].as_str().ok_or("Нет источника")? != "Twitch" || !TYPES.contains(&kind)
    {
        return Ok(None);
    }
    let d = &v["data"];
    let r = &d["reward"];
    let id = |v: &Value| {
        v.as_str()
            .filter(|s| valid(s))
            .map(str::to_owned)
            .ok_or("Нет идентификатора")
    };
    if id(&d["broadcaster"]["id"])? != c.broadcaster_id
        || (!isolated && d["isTest"] == true)
        || d["isFromSharedChatGuest"] == true
    {
        return Ok(None);
    }
    let key = id(&d["redemptionId"]).map(|operation_id| Key {
        source: "twitch".into(),
        kind: Kind::Points,
        operation_id,
    });
    if id(&r["id"])? != c.reward_id {
        // Только диспетчер знает, встречался ли этот ключ у нашей награды.
        return Ok(key.ok().map(PlatformFact::OtherReward));
    }
    if r["group"] != c.group
        || r["isOurs"] != true
        || r["skipsQueue"] != false
        || !d["isTest"].is_boolean()
        || d["isFromSharedChatGuest"] != false
    {
        return Err("Проверьте принадлежность и ограничения награды".into());
    }
    let p = c.purchase(key?);
    let event = match d["status"].as_str() {
        Some("UNFULFILLED") if kind == TYPES[0] => Inbound::Purchase(p),
        Some("UNFULFILLED") => Inbound::Update(p, Status::Unfulfilled),
        Some("FULFILLED") => Inbound::Update(p, Status::Fulfilled),
        Some("CANCELED") => Inbound::Update(p, Status::Canceled),
        _ => return Err("Неизвестный статус".into()),
    };
    Ok(Some(PlatformFact::Event(event)))
}
