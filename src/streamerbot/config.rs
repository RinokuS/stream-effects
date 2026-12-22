use crate::{Error, Preset};
use serde::{Deserialize, Deserializer};
use std::{num::NonZeroU16, path::Path};

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Auth {
    Required,
    Disabled,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Actions {
    pub(super) pause: String,
    pub(super) unpause: String,
    pub(super) cancel: String,
    pub(super) fulfill: String,
}

impl Actions {
    pub(super) fn ids(&self) -> [&str; 4] {
        [&self.pause, &self.unpause, &self.cancel, &self.fulfill]
    }
}

fn actions<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Actions>, D::Error> {
    Actions::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub(super) port: NonZeroU16,
    pub(super) auth: Auth,
    pub(crate) broadcaster_id: String,
    pub(crate) reward_id: String,
    pub(crate) group: String,
    pub(crate) preset: Preset,
    #[serde(default, deserialize_with = "actions")]
    pub(super) actions: Option<Actions>,
}

pub(crate) fn valid(s: &str) -> bool {
    !s.trim().is_empty() && !s.chars().any(char::is_control)
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, Error> {
        let error = "Проверьте .local/streamerbot/config.json";
        let c: Self =
            serde_json::from_slice(&std::fs::read(path).map_err(|_| error)?).map_err(|_| error)?;
        if ![&c.broadcaster_id, &c.reward_id, &c.group]
            .iter()
            .all(|s| valid(s))
        {
            return Err(error.into());
        }
        if let Some(a) = &c.actions {
            let ids = a.ids();
            if ids
                .iter()
                .enumerate()
                .any(|(i, id)| !valid(id) || ids[..i].contains(id))
            {
                return Err(error.into());
            }
        }
        Ok(c)
    }
}
