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
        // Оба момента должны помещаться в INTEGER до резервирования ресурса.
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

    pub fn finish(
        self,
        store: &mut Store,
        world: &mut World,
        now: Duration,
        reason: Option<&str>,
    ) -> Result<(Key, bool, Option<Purchase>), Error> {
        let resource = self.preset.resource();
        let blocked = restore(world, resource, self.snapshot).is_err();
        let next = store.finish(&self.key, resource, now, reason, blocked)?;
        Ok((self.key, blocked, next))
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
