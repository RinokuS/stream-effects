use crate::executor::{Running, restore};
use crate::{
    Decision, Error, Event, Key, Kind, Resource, Status, Store, World, normalize, platform,
};
use std::path::Path;
use std::time::Duration;

pub struct Engine {
    store: Store,
    now: Duration,
    running: Option<Running>,
    closed: bool,
    pub log: Vec<String>,
}

impl Engine {
    pub fn open(dir: &Path, world: &mut World) -> Result<Self, Error> {
        let store = Store::open(dir)?;
        store.require_idle()?;
        if store.stopped()? {
            store.pause(world.paused, true)?;
            world.paused = true;
        }
        Ok(Self {
            store,
            now: Duration::ZERO,
            running: None,
            closed: false,
            log: Vec::new(),
        })
    }

    pub fn stopped(&self) -> Result<bool, Error> {
        self.store.stopped()
    }

    pub fn advance_to(
        &mut self,
        t: Duration,
        events: &[Event],
        world: &mut World,
    ) -> Result<(), Error> {
        if self.closed {
            return Err("Сеанс завершён".into());
        }
        if t < self.now {
            return Err("Нельзя перемещать время назад".into());
        }
        let mut stop = events.iter().any(|e| matches!(e, Event::Stop));
        let deadline_result = if let Some(running) = &self.running
            && (running.deadline < t || (running.deadline == t && !stop))
        {
            self.now = running.deadline;
            self.finish(world, None)
        } else {
            Ok(())
        };
        if stop {
            self.now = t;
            // Стоп обязателен даже при ошибке завершения более раннего эффекта.
            let stop_result = self.stop(world);
            deadline_result.and(stop_result)?;
        } else {
            deadline_result?;
            self.now = t;
        }
        let mut purchase_error = None;
        for event in events {
            let raw = match event {
                Event::Stop => continue,
                Event::Resume => {
                    if !stop {
                        self.store.resume()?;
                        self.release_pause(world)?;
                    }
                    continue;
                }
                Event::RetryRestore(resource) => {
                    self.retry_restore(world, *resource)?;
                    continue;
                }
                Event::Purchase(raw) if raw.kind == Kind::Points => raw,
                _ => {
                    purchase_error.get_or_insert_with(|| "Событие пока не поддерживается".into());
                    continue;
                }
            };
            let p = match normalize(raw.clone()) {
                Ok(Some(p)) => p,
                Ok(None) => continue,
                Err(error) => {
                    purchase_error.get_or_insert(error);
                    continue;
                }
            };
            let deadline = match Running::deadline(self.now, p.preset) {
                Ok(deadline) => deadline,
                Err(error) => {
                    purchase_error.get_or_insert(error);
                    continue;
                }
            };
            let decision = self.store.admit(&p)?;
            match decision {
                Decision::Duplicate => continue,
                Decision::Conflict => {
                    purchase_error
                        .get_or_insert_with(|| "Данные повторной заявки отличаются".into());
                    continue;
                }
                Decision::Waiting | Decision::Review => {
                    return Err("Неожиданное решение для награды".into());
                }
                Decision::Reserved | Decision::Canceled => {}
            }
            world
                .rewards
                .entry(p.key.operation_id.clone())
                .or_insert(Status::Unfulfilled);
            if decision == Decision::Canceled {
                self.confirm(world, &p.key)?;
                continue;
            }
            self.store.pause(world.paused, false)?;
            world.paused = true;
            let running = self
                .running
                .insert(Running::arm(&self.store, world, &p, deadline)?);
            if std::mem::take(&mut world.stop_before_apply) {
                stop = true;
                self.stop(world)?;
            } else if let Err(reason) = running.apply(world) {
                self.finish(world, Some(reason))?;
            } else if let Err(error) = self.store.activate(&p.key, self.now) {
                self.finish(world, Some("activation_failed"))?;
                return Err(error);
            } else {
                self.record(&p.key, &format!("{} started", p.preset.name()));
            }
        }
        purchase_error.map_or(Ok(()), Err)
    }

    fn stop(&mut self, world: &mut World) -> Result<(), Error> {
        let pause = self.store.pause(world.paused, true);
        world.paused = true;
        // Если стоп не записан, закрываем сеанс, но всё равно возвращаем снимок.
        if pause.is_err() {
            self.closed = true;
        }
        let finish = self.finish(world, Some("stopped"));
        pause.and(finish)
    }

    fn finish(&mut self, world: &mut World, reason: Option<&str>) -> Result<(), Error> {
        let Some(running) = self.running.take() else {
            return Ok(());
        };
        let (key, blocked) = running.finish(&self.store, world, self.now, reason)?;
        self.report_restore(world, &key, blocked)?;
        self.confirm(world, &key)
    }

    fn retry_restore(&mut self, world: &mut World, resource: Resource) -> Result<(), Error> {
        if let Some((key, snapshot)) = self.store.blocked(resource)? {
            let blocked = restore(world, resource, snapshot).is_err();
            if !blocked {
                self.store.unblock(&key)?;
            }
            self.report_restore(world, &key, blocked)?;
        }
        Ok(())
    }

    fn report_restore(&mut self, world: &mut World, key: &Key, blocked: bool) -> Result<(), Error> {
        if blocked {
            self.record(key, "blocked: не удалось восстановить ресурс");
        } else {
            self.record(key, "restored");
            self.release_pause(world)?;
        }
        Ok(())
    }

    fn release_pause(&self, world: &mut World) -> Result<(), Error> {
        if !self.closed && self.store.release_pause()? {
            world.paused = false;
        }
        Ok(())
    }

    fn record(&mut self, key: &Key, result: &str) {
        self.log.push(format!(
            "{}s points:{} {result}",
            self.now.as_secs(),
            key.operation_id
        ));
    }

    fn confirm(&mut self, world: &mut World, key: &Key) -> Result<(), Error> {
        let status = platform::deliver(&self.store, world, key)?;
        self.record(key, &format!("{status} confirmed"));
        Ok(())
    }

    pub fn shutdown(&mut self, _: &mut World) -> Result<(), Error> {
        self.store.require_idle()?;
        self.closed = true;
        Ok(())
    }
}
