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
}

impl World {
    pub(crate) fn read(&self, resource: Resource) -> i32 {
        match resource {
            Resource::Screen => self.screen,
            Resource::Mouse => self.mouse,
        }
    }

    pub(crate) fn apply(&mut self, preset: Preset) -> i32 {
        self.starts += 1;
        let target = match preset {
            Preset::Blur => 1,
            Preset::Sensitivity => 80,
        };
        self.write(preset.resource(), target);
        target
    }

    pub(crate) fn reset(&mut self, resource: Resource, snapshot: i32) {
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
