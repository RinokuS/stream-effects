use crate::{Decision, Error, Key, Status, Store, World, normalize};
use crate::{PlatformRequest, Profile, Purchase, Request};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

impl Profile {
    pub(crate) fn by_id(self) -> bool {
        matches!(self, Self::Synthetic | Self::Limited { by_id: true, .. })
    }

    pub(crate) fn manual(self) -> bool {
        matches!(
            self,
            Self::Limited { by_id: false, .. } | Self::Limited { queue: false, .. }
        )
    }

    pub(crate) fn protected(self) -> bool {
        matches!(
            self,
            Self::Synthetic
                | Self::Limited {
                    protected: true,
                    ..
                }
        )
    }
}

#[derive(Default)]
pub(crate) struct Scan {
    pub known: VecDeque<Key>,
    pub retry: Vec<Purchase>,
    pub pages: BTreeMap<String, Purchase>,
    pub events: BTreeMap<String, Purchase>,
    pub finals: HashSet<Key>,
    pub cursors: HashSet<String>,
    pub changed: bool,
    pub issue: bool,
}

impl Status {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Unfulfilled => "UNFULFILLED",
            Self::Canceled => "CANCELED",
            Self::Fulfilled => "FULFILLED",
        }
    }
}

#[derive(Default)]
pub(crate) struct Exchange {
    pub epoch: u64,
    sequence: u64,
    queue: VecDeque<PlatformRequest>,
    sent: HashMap<u64, (Request, std::time::Duration)>,
    awaiting: HashMap<Key, std::time::Duration>,
}

impl Exchange {
    pub fn idle(&self) -> bool {
        self.sent.is_empty() && self.awaiting.is_empty() && self.queue.is_empty()
    }
    pub fn clear(&mut self) {
        self.queue.clear();
        self.sent.clear();
        self.awaiting.clear();
    }
    pub fn push(&mut self, request: Request) -> bool {
        if self.queue.iter().any(|q| q.request == request)
            || self.sent.values().any(|(q, _)| q == &request)
        {
            return true;
        }
        if self.queue.len() + self.sent.len() + self.awaiting.len() >= 64 {
            return false;
        }
        self.sequence += 1;
        self.queue.push_back(PlatformRequest {
            epoch: self.epoch,
            id: self.sequence,
            request,
        });
        true
    }
    pub fn pop(&mut self, now: std::time::Duration) -> Option<PlatformRequest> {
        let q = self.queue.pop_front()?;
        self.sent.insert(
            q.id,
            (
                q.request.clone(),
                now.saturating_add(std::time::Duration::from_secs(5)),
            ),
        );
        Some(q)
    }
    pub fn timeout(&self) -> Option<std::time::Duration> {
        self.sent
            .values()
            .map(|(_, deadline)| *deadline)
            .chain(self.awaiting.values().copied())
            .min()
    }
    pub fn accepted(&mut self, key: Key, now: std::time::Duration) {
        self.awaiting
            .insert(key, now.saturating_add(std::time::Duration::from_secs(5)));
    }
    pub fn cancel_release(&mut self) {
        self.queue
            .retain(|q| !matches!(q.request, Request::Unpause { .. }));
    }
    pub fn take(&mut self, id: u64) -> Option<Request> {
        self.sent.remove(&id).map(|(q, _)| q)
    }
    pub fn sent(&self, id: u64) -> Option<&Request> {
        self.sent.get(&id).map(|(q, _)| q)
    }
    pub fn cancel_change(&mut self, key: &Key) {
        self.awaiting.remove(key);
        self.queue
            .retain(|q| !matches!(&q.request,Request::Change(p,_) if &p.key==key))
    }
}

#[derive(Debug, Clone)]
pub enum PlatformFact {
    Subscribed(crate::Profile),
    Event(crate::Inbound),
    OtherReward(Key),
    Reply(u64, crate::Reply),
    Disconnected,
}

pub(crate) fn deliver(
    store: &Store,
    world: &mut World,
    key: &Key,
) -> Result<Option<String>, Error> {
    if world.disconnected {
        return Ok(None);
    }
    let id = &key.operation_id;
    let (reward_id, desired) = store.desired(key)?;
    let target = match desired.as_str() {
        "CANCELED" => Status::Canceled,
        "FULFILLED" => Status::Fulfilled,
        _ => return Err("Нет решения по награде".into()),
    };
    let mut status = world.status(id, &reward_id);
    if status == Some(Status::Unfulfilled) {
        world.send(id, target);
        if world.disconnected {
            return Ok(None);
        }
        // Доставка не подтверждает результат: нужен отдельный запрос.
        status = world.status(id, &reward_id);
    }
    let observed = match status {
        Some(Status::Canceled) => "CANCELED",
        Some(Status::Fulfilled) => "FULFILLED",
        Some(Status::Unfulfilled) => "UNFULFILLED",
        None => return Err(format!("{key} статус награды недоступен").into()),
    };
    store.observe(key, observed)?;
    if observed != desired {
        return Err(format!("{key} статус {observed} не совпадает с решением {desired}").into());
    }
    Ok(Some(desired))
}

fn check_status(
    store: &Store,
    world: &mut World,
    key: Key,
    confirmed: &mut Vec<(Key, String)>,
    issues: &mut Vec<String>,
) -> Result<(), Error> {
    match deliver(store, world, &key) {
        Ok(Some(status)) => confirmed.push((key, status)),
        Ok(None) => {}
        Err(error) if error.is::<rusqlite::Error>() => return Err(error),
        Err(error) => issues.push(error.to_string()),
    }
    Ok(())
}

pub(crate) fn reconcile(
    store: &mut Store,
    world: &mut World,
    confirmed: &mut Vec<(Key, String)>,
) -> Result<(), Error> {
    let mut issues = Vec::new();
    for key in store.unconfirmed()? {
        check_status(store, world, key, confirmed, &mut issues)?;
    }
    let Some(pending) = world.pending() else {
        issues.push("Недоступен список ожидающих наград".into());
        return Err(issues.join("; ").into());
    };
    for raw in pending {
        let p = match normalize(raw) {
            Ok(Some(p)) => p,
            Ok(None) => continue,
            Err(error) => {
                issues.push(error.to_string());
                continue;
            }
        };
        // Повтор известного ключа, включая активный, не меняет его решение.
        match store.admit_with(&p, Some("missed"))? {
            Decision::Duplicate => {}
            Decision::Canceled => check_status(store, world, p.key, confirmed, &mut issues)?,
            _ => issues.push(format!("{} конфликт награды", p.key)),
        }
    }
    if world.disconnected {
        issues.push("Связь потеряна при сверке наград".into());
    }
    if !issues.is_empty() {
        return Err(issues.join("; ").into());
    }
    Ok(())
}
