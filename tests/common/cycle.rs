#![allow(dead_code)]
use crate::common::{config, directory};
use rusqlite::Connection;
use std::time::Duration;
use stream_effects::{streamerbot::Config, *};

pub struct Rig {
    pub root: tempfile::TempDir,
    pub db: Connection,
    pub cycle: Cycle,
    pub world: World,
    pub now: Duration,
    pub epoch: u64,
}

pub fn purchase(id: &str) -> Purchase {
    Purchase {
        key: Key {
            source: "twitch".into(),
            kind: Kind::Points,
            operation_id: id.into(),
        },
        reward_id: Some("fake-reward".into()),
        preset: Preset::Blur,
    }
}

pub fn pause(owner: Option<&str>) -> Pause {
    Pause {
        group: "fake-group".into(),
        isolated: true,
        paused: owner.is_some(),
        ours: owner == Some("own"),
        owner: owner.map(String::from),
        protected: true,
    }
}

pub fn limited(by_id: bool, queue: bool) -> Profile {
    Profile::Limited {
        by_id,
        queue,
        protected: false,
    }
}

pub fn held() -> Pause {
    Pause {
        paused: true,
        protected: false,
        ..pause(None)
    }
}

pub fn page(ids: &[&str], next: Option<&str>) -> Reply {
    Reply::Page {
        pending: ids.iter().map(|id| purchase(id)).collect(),
        next: next.map(String::from),
        complete: next.is_none(),
    }
}

pub fn status(id: &str, state: Status) -> Reply {
    Reply::Status {
        purchase: purchase(id),
        status: state,
        settled: true,
    }
}

impl Rig {
    pub fn line(&mut self, line: &str) {
        self.step(runtime::command(Some(line)).unwrap());
    }

    pub fn review(&mut self) {
        self.line("check");
        self.answer(Request::ReadPause, Reply::Pause(held()));
    }

    pub fn release(&mut self, n: i64) {
        self.line(&format!("checked {n}"));
        assert!(!self.cycle.ready().unwrap());
        self.line(&format!("resume {n}"));
        self.answer(Request::ReadPause, Reply::Pause(pause(None)));
        assert!(!self.cycle.ready().unwrap());
        self.answer(Request::Boundary, Reply::Boundary);
        assert!(self.cycle.ready().unwrap());
    }

    pub fn limited_ready() -> Self {
        let mut r = Self::new();
        r.fact(PlatformFact::Subscribed(limited(false, false)));
        r.answer(Request::ReadPause, Reply::Pause(held()));
        r.review();
        r.release(1);
        r
    }

    pub fn hold_manual(&mut self) {
        self.answer(Request::ReadPause, Reply::Pause(pause(None)));
        self.answer(Request::Pause, Reply::Accepted);
        assert_eq!(self.world.starts, 0);
        self.answer(Request::ReadPause, Reply::Pause(held()));
    }
    pub fn new() -> Self {
        let root = directory(&config());
        let dir = root.path().join(".local/streamerbot");
        let mut world = World {
            screen: 37,
            ..World::default()
        };
        let cycle = Cycle::open(
            &dir,
            Config::load(&dir.join("config.json")).unwrap(),
            &mut world,
        )
        .unwrap();
        let db = Connection::open(dir.join("state.sqlite3")).unwrap();
        Self {
            root,
            db,
            cycle,
            world,
            now: Duration::ZERO,
            epoch: 1,
        }
    }
    pub fn step(&mut self, input: Input) {
        self.cycle.step(self.now, input, &mut self.world).unwrap()
    }
    pub fn fact(&mut self, f: PlatformFact) {
        self.step(Input::Network(self.epoch, f))
    }
    pub fn next(&mut self, want: Request) -> u64 {
        let q = self.cycle.pop().expect("ожидался запрос");
        assert_eq!(q.request, want);
        assert_eq!(q.epoch, self.epoch);
        q.id
    }
    pub fn answer(&mut self, want: Request, reply: Reply) {
        let id = self.next(want);
        self.fact(PlatformFact::Reply(id, reply));
    }
    pub fn ready() -> Self {
        let mut r = Self::new();
        r.fact(PlatformFact::Subscribed(Profile::Synthetic));
        r.answer(Request::ReadPause, Reply::Pause(pause(None)));
        r.answer(Request::Pending(None), page(&[], None));
        assert!(!r.cycle.ready().unwrap());
        r.step(Input::Checked);
        assert!(r.cycle.ready().unwrap());
        r
    }
    pub fn buy(&mut self, id: &str) {
        self.fact(PlatformFact::Event(Inbound::Purchase(purchase(id))))
    }
    pub fn update(&mut self, id: &str, s: Status) {
        self.fact(PlatformFact::Event(Inbound::Update(purchase(id), s)))
    }
    pub fn hold(&mut self) {
        self.answer(Request::ReadPause, Reply::Pause(pause(None)));
        self.answer(Request::Pause, Reply::Accepted);
        self.answer(Request::ReadPause, Reply::Pause(pause(Some("own"))));
    }
    pub fn start(&mut self) {
        self.buy("A");
        self.hold();
        self.answer(
            Request::Read(purchase("A")),
            status("A", Status::Unfulfilled),
        );
    }
    pub fn tick(&mut self, t: u64) {
        self.now = Duration::from_secs(t);
        self.step(Input::Tick)
    }
}
