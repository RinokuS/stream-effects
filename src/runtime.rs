use crate::{Cycle, Input, PlatformFact, PlatformRequest, World};
use crate::{
    Error, Inbound,
    streamerbot::{self, Config, Notice},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
};
use std::{collections::HashMap, io, path::Path};
use tokio::{
    sync::{Notify, mpsc},
    time::Instant,
};

pub fn command(line: Option<&str>) -> Option<Input> {
    let number = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse::<i64>().ok())
            .flatten()
            .filter(|n| *n > 0)
    };
    let parts: Vec<_> = line.unwrap_or("quit").split_whitespace().take(5).collect();
    Some(match parts.as_slice() {
        ["quit"] => Input::Quit,
        ["stop"] => Input::Stop,
        ["check"] => Input::Check,
        ["checked"] => Input::Checked,
        ["resume"] => Input::Resume,
        ["retry"] => Input::Retry,
        ["checked", n] => Input::Reviewed(number(n)?),
        ["resume", n] => Input::Permit(number(n)?),
        ["resolve", n, seq, target] => Input::Resolve(
            number(n)?,
            number(seq)?,
            match *target {
                "CANCELED" => crate::Status::Canceled,
                "FULFILLED" => crate::Status::Fulfilled,
                _ => return None,
            },
        ),
        _ => return None,
    })
}

#[derive(Default)]
struct Signals {
    stop: AtomicBool,
    quit: AtomicBool,
    lost: AtomicU64,
    wake: Notify,
    disconnect: Notify,
}

pub struct Console {
    signals: Arc<Signals>,
    input: mpsc::Sender<Input>,
}

pub struct Network {
    signals: Arc<Signals>,
    input: mpsc::Sender<Input>,
    outbound: mpsc::Receiver<PlatformRequest>,
    pending: Option<(PlatformRequest, tokio::sync::oneshot::Receiver<bool>)>,
}

pub struct Local {
    signals: Arc<Signals>,
    inbox: mpsc::Receiver<Input>,
    outbound: mpsc::Sender<PlatformRequest>,
    report: Option<Reporter>,
}

type Reporter = Box<dyn FnMut(&Cycle, &World) + Send>;

pub fn channels() -> (Console, Network, Local) {
    let signals = Arc::new(Signals::default());
    let (input, inbox) = mpsc::channel(64);
    let (outbound, requests) = mpsc::channel(64);
    (
        Console {
            signals: signals.clone(),
            input: input.clone(),
        },
        Network {
            signals: signals.clone(),
            input,
            outbound: requests,
            pending: None,
        },
        Local {
            signals,
            inbox,
            outbound,
            report: None,
        },
    )
}

impl Console {
    pub fn line(&self, line: Option<&str>) {
        match command(line) {
            Some(Input::Quit) => self.signals.quit.store(true, SeqCst),
            Some(Input::Stop) => self.signals.stop.store(true, SeqCst),
            Some(input) => {
                if self.input.try_send(input).is_ok() {
                    return;
                }
                self.signals.stop.store(true, SeqCst)
            }
            None => {
                eprintln!("Неизвестная команда");
                return;
            }
        }
        self.signals.wake.notify_one();
    }
}

impl Network {
    pub(crate) fn expired(&self, epoch: u64) -> bool {
        self.signals.lost.load(SeqCst) >= epoch
    }
    pub(crate) fn until_lost(&self, epoch: u64) -> impl Future<Output = ()> + use<> {
        let signals = self.signals.clone();
        async move {
            while signals.lost.load(SeqCst) < epoch {
                signals.disconnect.notified().await;
            }
        }
    }
    pub fn fact(&self, epoch: u64, fact: PlatformFact) -> bool {
        if matches!(fact, PlatformFact::Disconnected)
            || self.input.try_send(Input::Network(epoch, fact)).is_err()
        {
            self.lost(epoch);
            return false;
        }
        true
    }
    pub fn lost(&self, epoch: u64) {
        self.signals.lost.fetch_max(epoch, SeqCst);
        self.signals.disconnect.notify_one();
        self.signals.wake.notify_one();
    }
    pub async fn request(&mut self) -> Option<PlatformRequest> {
        loop {
            // select! может прервать ожидание при получении очередного кадра.
            if let Some((_, rx)) = &mut self.pending {
                let approved = rx.await.unwrap_or(false);
                let (q, _) = self.pending.take()?;
                if approved && !self.expired(q.epoch) {
                    return Some(q);
                }
                continue;
            }
            let q = self.outbound.recv().await?;
            if self.expired(q.epoch) {
                continue;
            }
            if !matches!(
                q.request,
                crate::Request::Change(..) | crate::Request::Unpause { .. }
            ) {
                return Some(q);
            }
            // В очереди уже мог появиться финал заявки или запрет снятия паузы.
            let (tx, rx) = tokio::sync::oneshot::channel();
            if self
                .input
                .try_send(Input::Authorize(q.epoch, q.id, tx))
                .is_err()
            {
                self.lost(q.epoch);
            } else {
                self.pending = Some((q, rx));
            }
        }
    }
}

impl Local {
    pub fn report(&mut self, report: impl FnMut(&Cycle, &World) + Send + 'static) {
        self.report = Some(Box::new(report));
    }
    pub async fn serve(mut self, cycle: &mut Cycle, world: &mut World) -> Result<(), Error> {
        let origin = Instant::now();
        let offset = cycle.now();
        let time = move || offset + origin.elapsed();
        cycle.clock = Some(Box::new(time));
        let s = self.signals.clone();
        cycle.interrupted = Some(Box::new(move || s.stop.load(SeqCst) || s.quit.load(SeqCst)));
        let mut queued_before_stop = 0;
        loop {
            let deadline = cycle.wake();
            let wait = async {
                if let Some(t) = deadline {
                    tokio::time::sleep_until(origin + t.saturating_sub(offset)).await
                } else {
                    std::future::pending::<()>().await
                }
            };
            let mut input = tokio::select! {
                biased;
                _=self.signals.wake.notified()=>Input::Tick,
                _=wait=>Input::Tick,
                message=self.inbox.recv()=>{
                    let input = message.unwrap_or(Input::Quit);
                    if queued_before_stop > 0 {
                        queued_before_stop -= 1;
                        if matches!(input, Input::Resume | Input::Permit(_)) {
                            continue;
                        }
                    }
                    input
                },
            };
            if self.signals.quit.load(SeqCst) {
                input = Input::Quit
            }
            if self.signals.stop.swap(false, SeqCst)
                || matches!(input, Input::Quit) && cycle.next_deadline().is_some()
            {
                // Стоп обгоняет очередь: старые разрешения недействительны и на следующем тике.
                queued_before_stop = self.inbox.len();
                cycle.step(time(), Input::Stop, world)?;
                if matches!(input, Input::Resume | Input::Permit(_)) {
                    input = Input::Tick
                }
            }
            let lost = self.signals.lost.load(SeqCst);
            if !cycle.disconnected() && lost >= cycle.epoch() {
                cycle.step(
                    time(),
                    Input::Network(cycle.epoch(), PlatformFact::Disconnected),
                    world,
                )?;
            }
            if matches!(input,Input::Network(epoch,_) if epoch<=lost) {
                input = Input::Tick;
            }
            let done = matches!(input, Input::Quit);
            let result = cycle.step(time(), input, world);
            if cycle.disconnected() {
                self.signals.lost.fetch_max(cycle.epoch(), SeqCst);
                self.signals.disconnect.notify_one();
            }
            if let Some(report) = &mut self.report {
                report(cycle, world);
                drop(cycle.drain());
            } else {
                for line in cycle.drain() {
                    println!("{line}")
                }
            }
            if result.is_err() || done {
                return result;
            }
            while let Some(q) = cycle.pop() {
                let epoch = q.epoch;
                if self.outbound.try_send(q).is_err() {
                    self.signals.lost.fetch_max(epoch, SeqCst);
                    self.signals.disconnect.notify_one();
                    cycle.step(
                        time(),
                        Input::Network(epoch, PlatformFact::Disconnected),
                        world,
                    )?;
                    break;
                }
            }
        }
    }
}

const NO_GO: &str = "NO-GO G1–G7: нет проверенного профиля; проверьте владение паузой, статус по ID и полноту очереди Twitch";

pub fn test() -> Result<(), Error> {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .map_err(|_| "TEST ошибка часов")?
        .block_on(streamerbot::sandbox::run())
        .map_err(|_| "TEST ошибка репетиции: проверьте сценарий и временный каталог".into())
}

fn probe_input() -> tokio::sync::oneshot::Receiver<()> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        for line in io::stdin().lines() {
            match line {
                Ok(s) if s.trim() == "quit" => {
                    let _ = tx.send(());
                    return;
                }
                Ok(_) => eprintln!("В наблюдении доступно только quit"),
                Err(_) => return,
            }
        }
    });
    rx
}

pub fn donation_probe() -> Result<(), Error> {
    eprintln!("NO-GO: только наблюдение, приём донатов закрыт. Выход: quit");
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(streamerbot::donations::probe(probe_input()))
}

pub fn probe() -> Result<(), Error> {
    let config = Config::load(Path::new(".local/streamerbot/config.json"))?;
    let rx = probe_input();
    let mut aliases = HashMap::new();
    let mut subscribed = false;
    eprintln!("{NO_GO}");
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async{
        tokio::select!{
            biased;
            result=streamerbot::probe(config,|notice|match notice{
                Notice::Version(v)=>println!("Streamer.bot {v}"),
                Notice::TestIgnored=>println!("test event ignored"),
                Notice::Subscribed{complete,actions}=>{
                    subscribed=true;
                    println!("probe: подписка, оба типа: {complete}, Actions: {actions}");
                    if !complete {eprintln!("Неполная подписка: проверьте оба события Twitch");}
                }
                Notice::Reconnecting=>eprintln!("Нет связи, переподключение; приём закрыт"),
                Notice::Event(event)=>{
                    let (p,label)=match event{
                        Inbound::Purchase(p)=>(p,"purchase UNFULFILLED".to_owned()),
                        Inbound::Update(p,s)=>(p,format!("update {s:?}"))
                    };
                    let next=aliases.len()+1;
                    let id=aliases.entry(p.key).or_insert(next);
                    println!("op-{id} {label}");
                }
            })=>result,
            exit=rx=>if exit.is_ok() && subscribed {Ok(())}else{Err("Наблюдение не завершено: проверьте подключение и ввод".into())}
        }
    })
}

pub fn run() -> Result<(), Error> {
    let dir = Path::new(".local/streamerbot");
    let mut world = World::default();
    let config = Config::load(&dir.join("config.json"));
    // У реального адаптера пока нет ни одного квалифицированного профиля G1–G7.
    if Cycle::open_local(dir, config, &mut world)
        .and_then(|cycle| cycle.refuse(&mut world))
        .is_err()
    {
        return Err(
            "NO-GO: проверьте config.json, блокировку, историю и восстановление вручную".into(),
        );
    }
    Err(NO_GO.into())
}
