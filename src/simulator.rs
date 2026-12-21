use crate::{Kind, Preset, RawPurchase, Resource};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Unfulfilled,
    Canceled,
    Fulfilled,
}

#[derive(Default)]
pub struct World {
    pub screen: i32,
    pub mouse: i32,
    pub starts: usize,
    pub restores: usize,
    pub paused: bool,
    pub rewards: HashMap<String, Status>,
    pub reward_ids: HashMap<String, String>,
    pub commands: usize,
    pub unpause_commands: usize,
    pub disconnected: bool,
    pub lose_request: bool,
    pub lose_reply: bool,
    pub delivery_only: bool,
    pub list_unavailable: bool,
    pub pause_unavailable: bool,
    pub stop_before_apply: bool,
    pub partial_apply: Option<Resource>,
    pub fail_verify: Option<Resource>,
    pub fail_restore: Option<Resource>,
}

impl World {
    pub(crate) fn knows_reward(&self, id: &str) -> bool {
        self.reward_ids.contains_key(id) || self.rewards.contains_key(id)
    }

    pub fn add_reward(&mut self, id: &str, reward_id: &str) {
        self.reward_ids
            .entry(id.into())
            .or_insert_with(|| reward_id.into());
        self.rewards.entry(id.into()).or_insert(Status::Unfulfilled);
    }

    pub(crate) fn group_pause(&self) -> Option<bool> {
        (!self.disconnected && !self.pause_unavailable).then_some(self.paused)
    }

    pub(crate) fn set_pause(&mut self, paused: bool) {
        if !self.disconnected {
            self.paused = paused;
            self.unpause_commands += usize::from(!paused);
        }
    }

    pub(crate) fn pending(&self) -> Option<Vec<RawPurchase>> {
        if self.disconnected || self.list_unavailable {
            return None;
        }
        let mut pending = Vec::new();
        for (id, status) in &self.rewards {
            if *status == Status::Unfulfilled {
                pending.push(RawPurchase {
                    source: "twitch-sim".into(),
                    kind: Kind::Points,
                    operation_id: id.clone(),
                    reward_id: self.reward_ids.get(id).cloned(),
                    preset: None,
                    text: String::new(),
                    transport_id: String::new(),
                });
            }
        }
        pending.sort_by(|a, b| a.operation_id.cmp(&b.operation_id));
        Some(pending)
    }

    pub(crate) fn status(&self, id: &str, reward_id: &str) -> Option<Status> {
        if self.disconnected || self.reward_ids.get(id)? != reward_id {
            return None;
        }
        self.rewards.get(id).copied()
    }

    pub(crate) fn read(&self, resource: Resource) -> i32 {
        match resource {
            Resource::Screen => self.screen,
            Resource::Mouse => self.mouse,
        }
    }

    pub(crate) fn apply(&mut self, preset: Preset) -> Result<i32, &'static str> {
        self.starts += 1;
        let resource = preset.resource();
        let target = match preset {
            Preset::Blur => 1,
            Preset::Sensitivity => 80,
        };
        if self.partial_apply == Some(resource) {
            let partial = if self.read(resource) == target - 1 {
                target + 1
            } else {
                target - 1
            };
            self.write(resource, partial);
            return Err("partial_apply");
        }
        self.write(resource, target);
        Ok(target)
    }

    pub(crate) fn verify(&self, resource: Resource, target: i32) -> bool {
        self.fail_verify != Some(resource) && self.read(resource) == target
    }

    pub(crate) fn reset(&mut self, resource: Resource, snapshot: i32) {
        if self.fail_restore == Some(resource) {
            return;
        }
        self.restores += 1;
        self.write(resource, snapshot);
    }

    fn write(&mut self, resource: Resource, value: i32) {
        match resource {
            Resource::Screen => self.screen = value,
            Resource::Mouse => self.mouse = value,
        }
    }

    pub(crate) fn send(&mut self, id: &str, target: Status) {
        if self.disconnected {
            return;
        }
        self.commands += 1;
        if std::mem::take(&mut self.lose_request) {
            self.disconnected = true;
            return;
        }
        if std::mem::take(&mut self.delivery_only) {
            return;
        }
        if let Some(status @ Status::Unfulfilled) = self.rewards.get_mut(id) {
            *status = target;
        }
        self.disconnected = std::mem::take(&mut self.lose_reply);
    }
}
