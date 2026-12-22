use super::{Engine, Session};
use crate::{
    Decision, Error, Inbound, Key, Pause, PlatformFact, PlatformRequest, Profile, Purchase, Reply,
    Request, Status, Store, World,
    executor::{Running, restore},
    platform::{Exchange, Scan},
    recovery,
    streamerbot::{Config, valid},
};
use std::{collections::HashSet, path::Path, time::Duration};

pub enum Input {
    Tick,
    Network(u64, PlatformFact),
    Authorize(u64, u64, tokio::sync::oneshot::Sender<bool>),
    Checked,
    Retry,
    Stop,
    Quit,
    Resume,
    Check,
    Resolve(i64, i64, Status),
    Reviewed(i64),
    Permit(i64),
}

#[derive(PartialEq, Clone, Copy)]
enum Review {
    None,
    Checking(i64),
    Paused(i64),
    Checked(i64),
    Releasing,
}

#[derive(PartialEq)]
enum Gate {
    Closed,
    Checking,
    Ready,
    Blocked,
}

// Обмен асинхронный: только этот владелец Engine меняет допуск и устройство.
pub struct Cycle {
    engine: Engine,
    config: Config,
    gate: Gate,
    profile: Profile,
    review: Review,
    fresh: HashSet<Key>,
    mismatches: HashSet<Key>,
    link: Exchange,
    scan: Scan,
    early_finals: HashSet<Key>,
    reserved: Option<Purchase>,
    last_stop: Option<Duration>,
    pub(crate) clock: Option<Box<dyn Fn() -> Duration + Send>>,
    pub(crate) interrupted: Option<Box<dyn Fn() -> bool + Send>>,
}

impl Cycle {
    pub fn open(dir: &Path, config: Config, world: &mut World) -> Result<Self, Error> {
        Self::open_local(dir, Ok(config), world)
    }

    pub(crate) fn open_local(
        dir: &Path,
        config: Result<Config, Error>,
        world: &mut World,
    ) -> Result<Self, Error> {
        if config.is_err() && !dir.join("state.sqlite3").try_exists()? {
            return Err("Проверьте config.json".into());
        }
        let mut store = Store::open_db(dir, config.as_ref().ok())?;
        recovery::recover(&mut store, world, true)?;
        let config = match config.and_then(|c| store.verify_binding(&c).map(|_| c)) {
            Ok(c) => c,
            Err(error) => {
                store.end_session()?;
                return Err(error);
            }
        };
        Ok(Self {
            engine: Engine::local(dir, store)?,
            config,
            gate: Gate::Closed,
            profile: Profile::Unavailable,
            review: Review::None,
            fresh: HashSet::new(),
            mismatches: HashSet::new(),
            link: Exchange::default(),
            scan: Scan::default(),
            early_finals: HashSet::new(),
            reserved: None,
            last_stop: None,
            clock: None,
            interrupted: None,
        })
    }

    pub(crate) fn refuse(mut self, world: &mut World) -> Result<(), Error> {
        self.engine.store.require_check(None)?;
        self.engine.shutdown(world)
    }
    pub fn log(&self) -> &[String] {
        &self.engine.log
    }
    pub fn pop(&mut self) -> Option<PlatformRequest> {
        self.link.pop(self.engine.now)
    }
    pub fn next_deadline(&self) -> Option<Duration> {
        self.engine.next_deadline()
    }
    pub(crate) fn wake(&self) -> Option<Duration> {
        self.next_deadline()
            .into_iter()
            .chain(self.link.timeout())
            .min()
    }
    pub(crate) fn epoch(&self) -> u64 {
        self.link.epoch
    }
    pub(crate) fn disconnected(&self) -> bool {
        self.gate == Gate::Closed
    }
    pub(crate) fn now(&self) -> Duration {
        self.engine.now
    }
    pub(crate) fn drain(&mut self) -> impl Iterator<Item = String> + '_ {
        self.engine.log.drain(..)
    }
    pub fn ready(&self) -> Result<bool, Error> {
        Ok(self.gate == Gate::Ready
            && !self.engine.store.conflict()?
            && !self.engine.stopped()?
            && !self.engine.manual_check()?
            && self.engine.blocked.is_empty()
            && self.reserved.is_none()
            && self.engine.running.is_empty()
            && self.engine.store.unconfirmed()?.is_empty()
            && self.engine.store.pause()?.0 == "none")
    }

    fn ask(&mut self, q: Request) -> Result<(), Error> {
        if self.gate != Gate::Closed && !self.link.push(q) {
            self.disconnect()?;
        }
        Ok(())
    }

    fn abort_reserve(&mut self) -> Result<(), Error> {
        if let Some(p) = self.reserved.take() {
            self.engine.store.finish(
                &p.key,
                p.preset.resource(),
                self.engine.now,
                Some("admission_lost"),
                false,
            )?;
            self.engine.record(&p.key, "CANCELED");
        }
        Ok(())
    }

    fn disconnect(&mut self) -> Result<(), Error> {
        self.review = Review::None;
        self.gate = Gate::Closed;
        self.fresh.clear();
        self.scan = Scan::default();
        self.engine.store.require_check(None)?;
        self.link.clear();
        self.abort_reserve()?;
        if self.engine.store.pause()?.0 != "none" {
            self.engine.store.save_pause("uncertain", None, None)?;
        }
        self.engine
            .log
            .push("Связь потеряна: приём закрыт, проверьте паузу вручную".into());
        Ok(())
    }

    fn block(&mut self) -> Result<(), Error> {
        self.review = Review::None;
        self.fresh.clear();
        if self.gate == Gate::Checking {
            self.scan.issue = true;
        } else {
            self.gate = Gate::Blocked;
        }
        self.link.cancel_release();
        self.engine.store.require_check(None)?;
        self.abort_reserve()?;
        self.engine
            .log
            .push("Приём закрыт: проверьте паузу и очередь Twitch вручную".into());
        Ok(())
    }

    pub fn step(&mut self, now: Duration, input: Input, world: &mut World) -> Result<(), Error> {
        if now < self.engine.now || !matches!(self.engine.session, Session::Open) {
            return Err("Проверьте сеанс и часы".into());
        }
        self.engine.now = now;
        let result = self.process(input, world);
        if result.is_err() && matches!(self.engine.session, Session::Open) {
            self.engine.session = Session::StorageFailure;
            self.link.clear();
            self.gate = Gate::Closed;
            while let Some(r) = self.engine.running.pop() {
                self.engine.rollback(r, world);
            }
        }
        result
    }

    fn process(&mut self, input: Input, world: &mut World) -> Result<(), Error> {
        let stop = matches!(input, Input::Stop | Input::Quit);
        if self.link.timeout().is_some_and(|t| t <= self.engine.now) {
            self.disconnect()?;
        }
        if self
            .next_deadline()
            .is_some_and(|t| t < self.engine.now || (!stop && t == self.engine.now))
        {
            self.finish(world, None)?;
        }
        match input {
            Input::Authorize(epoch, id, tx) => {
                let allowed =
                    epoch == self.epoch() && self.gate != Gate::Closed && self.authorize(id)?;
                if allowed && let Some(Request::Change(p, target)) = self.link.sent(id) {
                    self.engine
                        .record(&p.key, &format!("попытка {}", target.name()));
                } else if !allowed && epoch == self.epoch() {
                    self.link.take(id);
                }
                let _ = tx.send(allowed);
            }
            Input::Stop => self.stop(world)?,
            Input::Quit => {
                if self.reserved.is_some() || !self.engine.running.is_empty() {
                    self.stop(world)?
                }
                let issue = self.engine.manual_check()?
                    || self.engine.store.conflict()?
                    || !self.engine.store.unconfirmed()?.is_empty()
                    || self.engine.store.pause()?.0 != "none"
                    || self.gate != Gate::Ready;
                self.engine.shutdown(world)?;
                if issue {
                    return Err("Проверьте восстановление, паузу и очередь Twitch вручную".into());
                }
            }
            Input::Check if self.profile.manual() && self.gate != Gate::Closed => {
                self.block()?;
                if self.link.idle() {
                    let n = self.engine.store.next_review()?;
                    self.review = Review::Checking(n);
                    self.engine.log.push(format!("review {n}: проверьте точные пары ID, исходы, всю очередь, паузу и отсутствие незавершённых Actions"));
                    for key in self.engine.store.unconfirmed()? {
                        let row = self.engine.store.result(&key)?.ok_or("Нет операции")?;
                        self.engine.log.push(format!(
                            "seq={} {}",
                            row.seq,
                            row.desired.ok_or("Нет цели")?
                        ));
                    }
                    self.ask(Request::ReadPause)?;
                } else {
                    self.engine
                        .log
                        .push("Дождитесь ответов и повторите check".into());
                }
            }
            Input::Resolve(n, seq, target)
                if self.review == Review::Paused(n)
                    && self.link.idle()
                    && !self.engine.store.conflict()? =>
            {
                if self.engine.store.resolve(seq, target.name())? {
                    self.engine
                        .log
                        .push(format!("op-{seq} manual {}", target.name()));
                } else {
                    self.engine
                        .log
                        .push("Проверьте seq, цель и ранее записанный итог".into());
                }
            }
            Input::Reviewed(n) if self.review == Review::Paused(n) && self.can_complete()? => {
                self.review = Review::Checked(n);
                self.engine
                    .log
                    .push(format!("checked {n}: приём закрыт до resume {n}"));
            }
            Input::Permit(n)
                if self.review == Review::Checked(n)
                    && self.last_stop != Some(self.engine.now)
                    && self.can_complete()? =>
            {
                self.review = Review::Releasing;
                self.ask(Request::ReadPause)?;
            }
            Input::Check
                if matches!(self.gate, Gate::Ready | Gate::Blocked) && self.link.idle() =>
            {
                self.abort_reserve()?;
                self.begin_check()?;
            }
            Input::Resume
                if self.gate == Gate::Ready
                    && !self.profile.manual()
                    && !self.engine.store.conflict()?
                    && self.last_stop != Some(self.engine.now)
                    && self.engine.stopped()?
                    && matches!(self.engine.store.pause()?.0.as_str(), "owned" | "none")
                    && !self.engine.manual_check()?
                    && self.engine.blocked.is_empty()
                    && self.engine.store.unconfirmed()?.is_empty() =>
            {
                self.engine.store.resume()?;
                if self.engine.store.pause()?.0 == "owned" {
                    self.ask(Request::ReadPause)?
                }
            }
            Input::Network(epoch, PlatformFact::Subscribed(profile)) if epoch > self.link.epoch => {
                if self.gate != Gate::Closed {
                    self.disconnect()?
                }
                self.link.epoch = epoch;
                self.profile = profile;
                if profile == Profile::Unavailable {
                    self.engine.store.require_check(None)?;
                    return Ok(());
                }
                self.begin_check()?;
            }
            Input::Network(epoch, f) if epoch == self.link.epoch && self.gate != Gate::Closed => {
                match f {
                    PlatformFact::Disconnected => self.disconnect()?,
                    PlatformFact::Event(event) => self.event(event)?,
                    PlatformFact::OtherReward(key) => self.check_mismatch(&key)?,
                    PlatformFact::Reply(id, reply) => {
                        if let Some(q) = self.link.take(id) {
                            self.reply(q, reply, world)?;
                        }
                    }
                    _ => {}
                }
            }
            Input::Checked
                if self.gate == Gate::Ready
                    && !self.profile.manual()
                    && !self.engine.store.conflict()?
                    && self.engine.blocked.is_empty()
                    && self.engine.store.unconfirmed()?.is_empty()
                    && self.engine.store.pause()?.0 != "uncertain" =>
            {
                self.engine.store.complete_check()?;
            }
            Input::Retry => {
                let resource = self.config.preset.resource();
                if let Some((key, snapshot)) = self.engine.blocked.get(&resource).cloned()
                    && restore(world, resource, snapshot).is_ok()
                {
                    self.engine.store.unblock(&key)?;
                    self.engine.blocked.remove(&resource);
                    self.engine.report_restore(&key, false);
                    self.ask(Request::ReadPause)?;
                }
            }
            Input::Checked
            | Input::Check
            | Input::Resume
            | Input::Resolve(..)
            | Input::Reviewed(_)
            | Input::Permit(_) => self
                .engine
                .log
                .push("Приём закрыт: проверьте связь, сверку, стоп и ресурс".into()),
            _ => {}
        }
        Ok(())
    }

    fn can_complete(&self) -> Result<bool, Error> {
        Ok(self.gate == Gate::Blocked
            && self.link.idle()
            && self.reserved.is_none()
            && self.engine.running.is_empty()
            && self.engine.blocked.is_empty()
            && self.engine.store.unconfirmed()?.is_empty()
            && !self.engine.store.conflict()?)
    }

    fn authorize(&self, id: u64) -> Result<bool, Error> {
        let store = &self.engine.store;
        Ok(match self.link.sent(id) {
            Some(Request::Change(p, target)) => store.result(&p.key)?.is_some_and(|row| {
                !self.mismatches.contains(&p.key)
                    && row.desired.as_deref() == Some(target.name())
                    && matches!(row.observed.as_deref(), None | Some("UNFULFILLED"))
            }),
            Some(Request::Unpause { owner }) => {
                store.pause()? == ("releasing".into(), Some(owner.clone()))
                    && (self.review == Review::Releasing
                        || (self.gate == Gate::Ready
                            && !self.engine.stopped()?
                            && !self.engine.manual_check()?))
            }
            _ => false,
        })
    }

    fn stop(&mut self, world: &mut World) -> Result<(), Error> {
        self.review = Review::None;
        self.last_stop = Some(self.engine.now);
        self.link.cancel_release();
        let reserve = self.reserved.clone();
        self.abort_reserve()?;
        self.engine.store.stop()?;
        self.finish(world, Some("stopped"))?;
        if let Some(p) = reserve {
            self.dispatch(p)?
        }
        if self.gate == Gate::Ready && self.engine.store.pause()?.0 == "none" {
            self.ask(Request::ReadPause)?;
        }
        if self.profile.manual() && self.gate != Gate::Closed {
            self.block()?;
        }
        self.engine.log.push("Стоп: приём закрыт".into());
        Ok(())
    }

    fn check_mismatch(&mut self, key: &Key) -> Result<(), Error> {
        if self.engine.store.result(key)?.is_some() {
            self.mismatches.insert(key.clone());
            self.link.cancel_change(key);
            self.block()?;
        }
        Ok(())
    }

    fn event(&mut self, event: Inbound) -> Result<(), Error> {
        let p = match &event {
            Inbound::Purchase(p) | Inbound::Update(p, _) => p,
        };
        if !self.config.matches(p) {
            return self.check_mismatch(&p.key);
        }
        if self.early_finals.contains(&p.key) {
            return Ok(());
        }
        if self.gate == Gate::Checking {
            self.scan.changed = true;
            match event {
                Inbound::Update(p, s) if s != Status::Unfulfilled => {
                    self.scan.finals.insert(p.key.clone());
                    self.observe(&p.key, s)?;
                }
                _ => {
                    self.scan
                        .events
                        .insert(p.key.operation_id.clone(), p.clone());
                }
            }
            return Ok(());
        }
        if self.profile.manual()
            && self.gate != Gate::Ready
            && matches!(
                event,
                Inbound::Purchase(_) | Inbound::Update(_, Status::Unfulfilled)
            )
        {
            if self.engine.store.admit_with(p, Some("missed"))? == Decision::Canceled {
                self.engine.record(&p.key, "missed CANCELED");
                self.block()?;
            }
            return Ok(());
        }
        if let Inbound::Update(p, s) = event {
            if matches!(self.review, Review::Checked(_) | Review::Releasing) {
                self.block()?;
            }
            return self.observe(&p.key, s);
        }
        let closed = (!self.ready()?).then_some("busy");
        match self.engine.store.admit_with(p, closed)? {
            Decision::Reserved => {
                if !self.profile.by_id() {
                    self.fresh.insert(p.key.clone());
                }
                self.reserved = Some(p.clone());
                self.ask(Request::ReadPause)
            }
            Decision::Canceled => {
                self.engine.record(&p.key, "CANCELED");
                if !self.profile.by_id() && self.gate == Gate::Ready {
                    self.fresh.insert(p.key.clone());
                }
                self.dispatch(p.clone())
            }
            Decision::Duplicate => Ok(()),
            _ => self.block(),
        }
    }

    fn observe(&mut self, key: &Key, status: Status) -> Result<(), Error> {
        let Some(row) = self.engine.store.result(key)? else {
            if status != Status::Unfulfilled {
                self.early_finals.insert(key.clone());
            }
            return Ok(());
        };
        let name = status.name();
        if let Some(previous) = row.observed.as_deref()
            && previous != "UNFULFILLED"
        {
            if previous != name && status != Status::Unfulfilled {
                self.engine.store.flag_conflict()?;
                self.block()?
            }
            return Ok(());
        }
        self.engine.store.observe(key, name)?;
        if status != Status::Unfulfilled {
            self.fresh.remove(key);
            self.link.cancel_change(key);
            if row.desired.as_deref() == Some(name) {
                self.engine.record_confirmation(key, name);
            } else {
                self.engine.store.flag_conflict()?;
                self.block()?
            }
        }
        Ok(())
    }

    fn reply(&mut self, q: Request, r: Reply, world: &mut World) -> Result<(), Error> {
        if self.gate == Gate::Checking {
            return self.check_reply(q, r);
        }
        match (q, r) {
            (Request::Boundary, Reply::Boundary)
                if self.review == Review::Releasing
                    && self.can_complete()?
                    && self.engine.store.pause()?.0 == "none" =>
            {
                self.engine.store.complete_check()?;
                self.engine.store.resume()?;
                self.review = Review::None;
                self.gate = Gate::Ready;
                self.engine.log.push("ready: приём открыт".into());
                Ok(())
            }
            (Request::ReadPause, Reply::Pause(p)) => self.pause(p, world),
            (Request::Pause | Request::Unpause { .. }, Reply::Accepted) => {
                self.ask(Request::ReadPause)
            }
            (Request::ReadPause | Request::Pause | Request::Unpause { .. }, _) => {
                self.engine.store.save_pause("uncertain", None, None)?;
                self.block()
            }
            (
                Request::Read(p),
                Reply::Status {
                    purchase,
                    status,
                    settled,
                },
            ) if purchase == p => {
                self.observe(&p.key, status)?;
                if status != Status::Unfulfilled {
                    return Ok(());
                }
                if !settled {
                    return self.block();
                }
                let row = self.engine.store.result(&p.key)?.ok_or("Нет операции")?;
                if row.observed.as_deref() != Some("UNFULFILLED") {
                    return Ok(());
                }
                if self.reserved.as_ref() == Some(&p) {
                    return self.start(p, world);
                }
                self.change(p)
            }
            (Request::Change(p, _), Reply::Accepted) => {
                self.engine.record(&p.key, "ответ посредника: ok");
                if self.engine.store.result(&p.key)?.is_some_and(|row| {
                    matches!(row.observed.as_deref(), None | Some("UNFULFILLED"))
                }) {
                    self.link.accepted(p.key, self.engine.now);
                }
                Ok(())
            }
            _ => self.block(),
        }
    }

    fn pause(&mut self, p: Pause, world: &mut World) -> Result<(), Error> {
        let (phase, owner) = self.engine.store.pause()?;
        if p.isolated && p.group == self.config.group {
            if self.profile.manual() && self.gate == Gate::Blocked {
                if self.review == Review::Releasing {
                    if !p.paused {
                        self.engine.store.save_pause("none", None, None)?;
                        return self.ask(Request::Boundary);
                    }
                    if phase == "owned"
                        && p.ours
                        && p.protected
                        && p.owner == owner
                        && let Some(owner) = owner
                    {
                        return self.release(owner);
                    }
                    return self.block();
                }
                if !p.paused && phase != "requesting" {
                    self.engine
                        .store
                        .save_pause("requesting", Some(false), None)?;
                    return self.ask(Request::Pause);
                }
                if p.paused {
                    if phase == "requesting" {
                        self.save_hold(&p)?;
                    } else if phase != "held_manual"
                        && !(phase == "owned" && p.ours && p.protected && p.owner == owner)
                    {
                        self.engine
                            .store
                            .save_pause("uncertain", Some(true), None)?;
                    }
                    if let Review::Checking(n) = self.review {
                        self.review = Review::Paused(n);
                    }
                    return Ok(());
                }
            }
            match phase.as_str() {
                "none"
                    if !p.paused
                        && (self.reserved.is_some()
                            || self.engine.stopped()?
                            || self.gate == Gate::Blocked) =>
                {
                    self.engine
                        .store
                        .save_pause("requesting", Some(false), None)?;
                    return self.ask(Request::Pause);
                }
                "requesting" if p.paused => {
                    self.save_hold(&p)?;
                    if let Some(entry) = self.reserved.clone() {
                        if self.profile.by_id() {
                            return self.ask(Request::Read(entry));
                        }
                        if self.fresh.contains(&entry.key) {
                            return self.start(entry, world);
                        }
                        return self.block();
                    }
                    return Ok(());
                }
                "owned"
                    if p.paused && p.ours && p.protected && p.owner == owner && owner.is_some() =>
                {
                    if self.gate == Gate::Ready
                        && self.engine.blocked.is_empty()
                        && !self.engine.stopped()?
                        && !self.engine.manual_check()?
                        && self.engine.running.is_empty()
                        && self.reserved.is_none()
                    {
                        return self.release(owner.unwrap());
                    }
                    return Ok(());
                }
                "releasing" if !p.paused => {
                    return self.engine.store.save_pause("none", None, None);
                }
                _ => {}
            }
        }
        self.engine
            .store
            .save_pause("uncertain", Some(p.paused), None)?;
        self.block()
    }

    fn release(&mut self, owner: String) -> Result<(), Error> {
        self.engine
            .store
            .save_pause("releasing", Some(false), Some(&owner))?;
        self.ask(Request::Unpause { owner })
    }

    fn save_hold(&mut self, p: &Pause) -> Result<(), Error> {
        if self.profile.protected()
            && p.ours
            && p.protected
            && p.owner.as_deref().is_some_and(valid)
        {
            self.engine
                .store
                .save_pause("owned", Some(false), p.owner.as_deref())
        } else if !self.profile.protected() && (p.ours || p.owner.is_none()) {
            self.engine
                .store
                .save_pause("held_manual", Some(false), None)
        } else {
            self.engine.store.save_pause("uncertain", None, None)?;
            self.block()
        }
    }

    fn start(&mut self, p: Purchase, world: &mut World) -> Result<(), Error> {
        if self.gate != Gate::Ready
            || self.engine.stopped()?
            || self.engine.manual_check()?
            || !matches!(
                self.engine.store.pause()?.0.as_str(),
                "owned" | "held_manual"
            )
        {
            return self.abort_reserve();
        }
        self.reserved = None;
        let deadline = Running::deadline(self.engine.now, p.preset)?;
        let running = Running::arm(&self.engine.store, world, &p, deadline)?;
        self.engine.running.push(running);
        if std::mem::take(&mut world.stop_before_apply)
            || self.interrupted.as_ref().is_some_and(|check| check())
        {
            return self.stop(world);
        }
        if let Err(reason) = self.engine.running[0].apply(world) {
            return self.finish(world, Some(reason));
        }
        if let Some(now) = &self.clock {
            self.engine.now = now();
        }
        self.engine.running[0].verified_at(self.engine.now)?;
        self.engine.store.activate(&p.key, self.engine.now)?;
        self.engine.record(&p.key, "started");
        Ok(())
    }

    fn finish(&mut self, world: &mut World, reason: Option<&str>) -> Result<(), Error> {
        let Some(running) = self.engine.running.pop() else {
            return Ok(());
        };
        let (key, _) = self.engine.finish_local(running, world, reason)?;
        let (_, desired) = self.engine.store.desired(&key)?;
        self.engine.record(&key, &desired);
        if self.gate == Gate::Checking {
            self.scan.known.push_back(key);
            return Ok(());
        }
        self.dispatch(self.config.purchase(key))?;
        if self.engine.blocked.is_empty() && self.gate == Gate::Ready {
            if self.engine.store.pause()?.0 == "held_manual" {
                self.engine.log.push(
                    "Проверьте ограничения и снимите разрешённую паузу вручную; выполните check"
                        .into(),
                );
                self.block()?;
            } else {
                self.ask(Request::ReadPause)?;
            }
        }
        Ok(())
    }

    fn dispatch(&mut self, p: Purchase) -> Result<(), Error> {
        if self.profile.manual() && self.gate != Gate::Ready {
            return Ok(());
        }
        if self.profile.by_id() {
            self.ask(Request::Read(p))
        } else if self.gate == Gate::Ready && self.fresh.remove(&p.key) {
            self.change(p)
        } else {
            Ok(())
        }
    }

    fn change(&mut self, p: Purchase) -> Result<(), Error> {
        if self.mismatches.contains(&p.key) {
            return Ok(());
        }
        let row = self.engine.store.result(&p.key)?.ok_or("Нет операции")?;
        if row.observed.as_deref() != Some("UNFULFILLED")
            && (self.profile.by_id() || row.observed.is_some())
        {
            return Ok(());
        }
        let target = match row.desired.as_deref() {
            Some("CANCELED") => Status::Canceled,
            Some("FULFILLED") => Status::Fulfilled,
            _ => return Ok(()),
        };
        self.ask(Request::Change(p, target))
    }

    fn begin_check(&mut self) -> Result<(), Error> {
        self.link.clear();
        self.fresh.clear();
        self.mismatches.clear();
        if self.profile.manual() {
            self.block()?;
            return self.ask(Request::ReadPause);
        }
        self.gate = Gate::Checking;
        self.scan = Scan {
            known: self.engine.store.unconfirmed()?.into(),
            ..Scan::default()
        };
        self.engine
            .log
            .push("Связь установлена: сверка, приём закрыт".into());
        self.ask(Request::ReadPause)
    }

    fn next_read(&mut self) -> Result<(), Error> {
        if let Some(key) = self.scan.known.pop_front() {
            self.ask(Request::Read(self.config.purchase(key)))
        } else {
            self.ask(Request::Pending(None))
        }
    }

    fn check_reply(&mut self, q: Request, r: Reply) -> Result<(), Error> {
        match (q, r) {
            (Request::ReadPause, Reply::Pause(p)) if p.isolated && p.group == self.config.group => {
                let (phase, owner) = self.engine.store.pause()?;
                if !p.paused {
                    self.engine.store.save_pause("none", None, None)?;
                } else if phase != "owned" || !p.ours || !p.protected || p.owner != owner {
                    self.engine
                        .store
                        .save_pause("uncertain", Some(true), None)?;
                    self.block()?;
                }
                self.next_read()
            }
            (Request::Read(p), reply) => {
                match reply {
                    Reply::Status {
                        purchase,
                        status,
                        settled,
                    } if purchase == p => {
                        self.observe(&p.key, status)?;
                        if status == Status::Unfulfilled {
                            if settled {
                                self.scan.retry.push(p)
                            } else {
                                self.block()?
                            }
                        }
                    }
                    _ => self.block()?,
                }
                self.next_read()
            }
            (
                Request::Pending(_),
                Reply::Page {
                    pending,
                    next,
                    complete,
                },
            ) if complete == next.is_none() => {
                for p in pending {
                    if !self.config.matches(&p) {
                        self.check_mismatch(&p.key)?;
                        continue;
                    }
                    if self
                        .scan
                        .pages
                        .insert(p.key.operation_id.clone(), p)
                        .is_some()
                    {
                        return self.fail_scan();
                    }
                }
                if let Some(cursor) = next {
                    if !valid(&cursor) || !self.scan.cursors.insert(cursor.clone()) {
                        return self.fail_scan();
                    }
                    return self.ask(Request::Pending(Some(cursor)));
                }
                // Дождаться устойчивой границы: не изменять список во время обхода.
                if self.scan.changed {
                    self.scan.changed = false;
                    self.scan.events.append(&mut self.scan.pages);
                    self.scan.cursors.clear();
                    return self.ask(Request::Pending(None));
                }
                self.complete_scan()
            }
            (Request::ReadPause, _) => {
                self.engine.store.save_pause("uncertain", None, None)?;
                self.fail_scan()
            }
            _ => self.fail_scan(),
        }
    }

    fn fail_scan(&mut self) -> Result<(), Error> {
        self.gate = Gate::Blocked;
        self.scan = Scan::default();
        self.block()?;
        if self.engine.store.pause()?.0 == "none" {
            self.ask(Request::ReadPause)?;
        }
        Ok(())
    }

    fn complete_scan(&mut self) -> Result<(), Error> {
        let mut scan = std::mem::take(&mut self.scan);
        self.gate = if scan.issue {
            Gate::Blocked
        } else {
            Gate::Ready
        };
        // Только последняя полная выборка опровергает финал, не кадры до её начала.
        if scan
            .pages
            .values()
            .any(|p| scan.finals.contains(&p.key) || self.early_finals.contains(&p.key))
        {
            self.block()?;
        }
        for p in scan.retry {
            if scan.pages.contains_key(&p.key.operation_id) {
                self.change(p)?;
            } else if !scan.finals.contains(&p.key) {
                self.block()?;
            }
        }
        scan.pages.append(&mut scan.events);
        for p in scan.pages.into_values() {
            if scan.finals.contains(&p.key) || self.early_finals.contains(&p.key) {
                continue;
            }
            match self.engine.store.admit_with(&p, Some("missed"))? {
                Decision::Canceled => {
                    self.engine.record(&p.key, "missed CANCELED");
                    self.ask(Request::Read(p))?;
                }
                Decision::Duplicate => {
                    let row = self.engine.store.result(&p.key)?.ok_or("Нет операции")?;
                    if row.manually_resolved || row.observed.is_some_and(|s| s != "UNFULFILLED") {
                        self.block()?
                    }
                }
                _ => self.block()?,
            }
        }
        for key in scan.known {
            self.ask(Request::Read(self.config.purchase(key)))?
        }
        Ok(())
    }
}
