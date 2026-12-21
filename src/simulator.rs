use crate::{Preset, Resource};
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
    pub stop_before_apply: bool,
    pub partial_apply: Option<Resource>,
    pub fail_verify: Option<Resource>,
    pub fail_restore: Option<Resource>,
}

impl World {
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
        if let Some(status @ Status::Unfulfilled) = self.rewards.get_mut(id) {
            *status = target;
        }
    }
}
