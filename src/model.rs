use std::time::Duration;

pub type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Points,
    Donation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Resource {
    Screen,
    Mouse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Blur,
    Sensitivity,
}

impl Preset {
    pub fn resource(self) -> Resource {
        match self {
            Self::Blur => Resource::Screen,
            Self::Sensitivity => Resource::Mouse,
        }
    }

    pub fn duration(self) -> Duration {
        Duration::from_secs(10)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Key {
    pub source: String,
    pub kind: Kind,
    pub operation_id: String,
}

impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{}",
            self.kind.name(),
            self.operation_id.escape_debug()
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Purchase {
    pub key: Key,
    pub reward_id: Option<String>,
    pub preset: Preset,
}

pub struct Review {
    pub key: Key,
    pub preset: String,
    pub reason: String,
    pub elapsed_ms: Option<i64>,
}

#[derive(Clone)]
pub struct RawPurchase {
    pub source: String,
    pub kind: Kind,
    pub operation_id: String,
    pub reward_id: Option<String>,
    pub preset: Option<String>,
    pub text: String,
    pub transport_id: String,
}

#[derive(Clone)]
pub enum Event {
    Purchase(RawPurchase),
    Stop,
    Resume,
    RetryRestore(Resource),
    Disconnect,
    Reconnect,
    ManualCheckComplete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Reserved,
    Waiting,
    Canceled,
    Review,
    Duplicate,
    Conflict,
}

pub fn normalize(raw: RawPurchase) -> Result<Option<Purchase>, Error> {
    if raw.operation_id.trim().is_empty() {
        return Err("Пустой ID операции".into());
    }

    let preset = match (raw.kind, raw.source.as_str()) {
        (Kind::Points, "twitch-sim") => {
            let id = raw.reward_id.as_deref().ok_or("Нет ID награды")?;
            let configured = match id {
                "reward-blur" => Preset::Blur,
                "reward-sensitivity" => Preset::Sensitivity,
                _ if id.trim().is_empty() => return Err("Пустой ID награды".into()),
                _ => return Ok(None),
            };
            if raw.preset.is_some() {
                return Err("Пресет награды определяется только её ID".into());
            }
            configured
        }
        (Kind::Donation, "payment-sim") => {
            if raw.reward_id.is_some() {
                return Err("У доната не может быть ID награды".into());
            }
            match raw.preset.as_deref() {
                Some("blur") => Preset::Blur,
                Some("sensitivity") => Preset::Sensitivity,
                _ => return Err("Неизвестный пресет доната".into()),
            }
        }
        _ => return Err("Неверный источник покупки".into()),
    };

    Ok(Some(Purchase {
        key: Key {
            source: raw.source,
            kind: raw.kind,
            operation_id: raw.operation_id,
        },
        reward_id: raw.reward_id,
        preset,
    }))
}
