use crate::{Error, Key, Preset, Purchase, Resource, Store, World};
use std::time::Duration;

pub(crate) struct Running {
    key: Key,
    preset: Preset,
    snapshot: i32,
    pub deadline: Duration,
}

impl Running {
    pub fn deadline(now: Duration, preset: Preset) -> Result<Duration, Error> {
        let deadline = now
            .checked_add(preset.duration())
            .ok_or("Недопустимый срок эффекта")?;
        // Оба момента должны помещаться в INTEGER до изменения устройства.
        i64::try_from(deadline.as_millis())?;
        Ok(deadline)
    }

    pub fn arm(
        store: &Store,
        world: &World,
        purchase: &Purchase,
        deadline: Duration,
    ) -> Result<Self, Error> {
        let resource = purchase.preset.resource();
        let snapshot = world.read(resource);
        store.arm(&purchase.key, snapshot)?;
        Ok(Self {
            key: purchase.key.clone(),
            preset: purchase.preset,
            snapshot,
            deadline,
        })
    }

    pub fn apply(&self, world: &mut World) -> Result<(), &'static str> {
        let target = world.apply(self.preset)?;
        if !world.verify(self.preset.resource(), target) {
            return Err("verification_failed");
        }
        Ok(())
    }

    pub fn verified_at(&mut self, now: Duration) -> Result<(), Error> {
        self.deadline = Self::deadline(now, self.preset)?;
        Ok(())
    }

    pub fn rollback(self, world: &mut World) -> (Key, Resource, Option<i32>) {
        let resource = self.preset.resource();
        let blocked = restore(world, resource, self.snapshot).is_err();
        (self.key, resource, blocked.then_some(self.snapshot))
    }
}

pub(crate) fn restore(world: &mut World, resource: Resource, snapshot: i32) -> Result<(), Error> {
    if world.read(resource) != snapshot {
        world.reset(resource, snapshot);
        if world.read(resource) != snapshot {
            return Err("Не удалось восстановить исходное значение".into());
        }
    }
    Ok(())
}
