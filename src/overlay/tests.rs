use super::*;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::VecDeque;
use std::io::Read;
use std::rc::Rc;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::Duration as D;

const AREA: Area = Area {
    x: 10,
    y: 20,
    size: (800, 600),
};
type Surface = Rc<RefCell<Vec<(Size, u128, u128)>>>;

#[derive(Default)]
struct Desktop {
    output: OnceCell<SyncSender<String>>,
    lines: OnceCell<Receiver<String>>,
    ms: u64,
    steps: VecDeque<u64>,
    check_delay: Rc<Cell<u64>>,
    delay_area_at: Option<u64>,
    stop_at_end: bool,
    switch_on_select: bool,
    focus_round_trip: bool,
    focus: Focus<u32>,
    select: u64,
    lookup_delay: u64,
    preparation: u64,
    show_delay: u64,
    moved: Option<Area>,
    stop: Option<u64>,
    change: Option<(u64, Option<(u32, u32)>)>,
    busy: Option<Key>,
    held: Vec<Key>,
    layer: bool,
    fail_create: bool,
    fail_place: Option<u64>,
    debug: bool,
    obs: bool,
    channel: Option<Rc<obs::Signal>>,
    opened: Cell<usize>,
    open_delay: u64,
    observed: Vec<u64>,
    styles: (Option<bool>, Option<bool>),
    style_reads: Cell<usize>,
    orders: VecDeque<(Option<bool>, u64)>,
    measured: Vec<u64>,
    raised: Vec<u64>,
    fail_raise: bool,
    hidden: Option<u64>,
    fail_remove: bool,
    shown: Vec<(u64, Area)>,
    removed: Vec<u64>,
    frames: Surface,
}

impl Desktop {
    fn messages(&self) -> Vec<String> {
        self.lines.get().unwrap().try_iter().collect()
    }

    fn session(mut self, cleanup: Outcome) -> (Result<(), Error>, Vec<String>) {
        let (mut reader, writer) = std::io::pipe().unwrap();
        let result = with_diagnostics(writer, move |diagnostics| {
            self.output.set(diagnostics.output).unwrap();
            run(&mut self, Still).and(cleanup)
        });
        let mut log = String::new();
        reader.read_to_string(&mut log).unwrap();
        (result, log.lines().map(str::to_owned).collect())
    }
}

impl Host for Desktop {
    type Target = (u32, u32);
    type Surface = Surface;
    type Mapping = Rc<obs::Signal>;
    fn obs_enabled(&self) -> bool {
        self.obs
    }
    fn open_obs(&self) -> Option<Self::Mapping> {
        assert!(self.obs && !self.measured.is_empty());
        self.opened.set(self.opened.get() + 1);
        if self.open_delay != 0 {
            self.check_delay.set(self.open_delay);
            self.channel.as_ref()?.ready.store(self.uptime_ms(), SeqCst);
        }
        self.channel.clone()
    }
    fn uptime_ms(&self) -> u64 {
        1000 + self.ms + self.check_delay.get()
    }
    fn output(&self) -> &SyncSender<String> {
        self.output.get_or_init(|| {
            let (output, lines) = sync_channel(32);
            self.lines.set(lines).unwrap();
            output
        })
    }
    fn reserve(&mut self, key: Key) -> Outcome {
        if self.busy == Some(key) {
            return Err("занято");
        }
        self.held.push(key);
        Ok(())
    }
    fn release(&mut self, key: Key) -> Outcome {
        assert_eq!(self.held.pop(), Some(key));
        Ok(())
    }
    fn has_layer(&self) -> bool {
        self.layer
    }
    fn visible(&self, area: Area) -> bool {
        if self.stop_at_end && self.ms == 9999 {
            self.check_delay.set(1);
        }
        self.hidden != Some(self.ms) && self.shown.last().is_some_and(|(_, shown)| *shown == area)
    }
    fn now(&self) -> D {
        D::from_millis(self.ms + self.check_delay.get())
    }
    fn wait(&mut self, timeout: D) {
        assert!(timeout > D::ZERO && timeout <= D::from_millis(16));
        if let Some(signal) = &self.channel {
            let command = signal.command.load(SeqCst);
            if command != 0 && self.observed.last() != Some(&command) {
                self.observed.push(command);
            }
            signal.ack.store(command, SeqCst);
            signal.ready.store(self.uptime_ms(), SeqCst);
        }
        let timeout = timeout.as_millis() as u64;
        if let Some(step) = self.steps.pop_front() {
            self.ms += step.min(timeout);
        } else {
            let events = [
                Some(self.select),
                self.stop,
                self.change.map(|(at, _)| at),
                self.moved.map(|_| 500),
            ];
            self.ms = events
                .into_iter()
                .flatten()
                .filter(|&at| at > self.ms)
                .min()
                .unwrap_or(u64::MAX)
                .min(self.ms + timeout);
        }
        if self.focus_round_trip {
            self.focus = self.focus.changed(9).changed(1);
        }
    }
    fn check(&self) -> Outcome {
        if self
            .stop
            .is_some_and(|stop| self.now() >= D::from_millis(stop))
        {
            return Err(self.stop("опрос"));
        }
        if self.focus == Focus::Lost {
            return Err(LOST);
        }
        Ok(())
    }
    fn poll(&mut self) -> Outcome<Option<TimedSelection<Self::Target>>> {
        self.check()?;
        if self.ms < self.select {
            return Ok(None);
        }
        let received = self.now();
        if self.focus != Focus::Waiting {
            return Ok(Some((received, ((1, 2), AREA))));
        }
        self.report_selection("сообщение", self.lookup_delay != 0, || {
            assert_ne!(self.lookup_delay, 0, "обычная проба не запрашивает имя");
            self.check_delay.set(self.lookup_delay);
            None
        });
        self.ms += self.check_delay.take();
        let selected = self.foreground().ok_or(INVALID)?;
        let ((window, _), _) = selected;
        self.focus = Focus::Watching(window);
        if self.switch_on_select {
            self.change = Some((0, Some((9, 2))));
        }
        Ok(Some((received, selected)))
    }
    fn foreground(&self) -> Option<(Self::Target, Area)> {
        if self.delay_area_at == Some(self.ms) && !self.frames.borrow().is_empty() {
            self.check_delay.set(1);
        }
        let now = self.ms + self.check_delay.get();
        let area = if now < 500 {
            AREA
        } else {
            self.moved.unwrap_or(AREA)
        };
        let id = match self.change {
            Some((time, target)) if now >= time => target?,
            _ => (1, 2),
        };
        Some((id, area))
    }
    fn create(&mut self, _: Area) -> Outcome<Surface> {
        self.layer = true;
        if self.fail_create {
            return Err("создание");
        }
        self.ms += self.preparation;
        Ok(self.frames.clone())
    }
    fn place(&mut self, area: Area) -> Outcome {
        if self.fail_place == Some(self.ms) {
            return Err("Отказ: размещение");
        }
        self.shown.push((self.ms, area));
        self.ms += self.show_delay;
        Ok(())
    }
    fn debug(&self) -> bool {
        self.debug
    }
    fn topmost(&self, target: &Self::Target) -> (Option<bool>, Option<bool>) {
        assert_eq!(*target, (1, 2));
        assert!(self.debug && self.layer);
        self.style_reads.set(self.style_reads.get() + 1);
        self.styles
    }
    fn above(&mut self, target: &Self::Target) -> Option<bool> {
        assert_eq!(*target, (1, 2));
        assert!(!self.shown.is_empty());
        self.measured.push(self.ms);
        let (above, delay) = self.orders.pop_front().unwrap_or((Some(true), 0));
        self.ms += delay;
        above
    }
    fn raise(&mut self) -> bool {
        self.raised.push(self.ms);
        !self.fail_raise
    }
    fn remove(&mut self) -> bool {
        assert_eq!(self.held, [Key::Stop, Key::Select]);
        if let Some(signal) = &self.channel {
            assert_eq!(signal.command.load(SeqCst), 0);
            assert_eq!(Rc::strong_count(signal), 1);
        }
        self.removed.push(self.ms + self.check_delay.get());
        assert_eq!(Rc::strong_count(&self.frames), 1);
        self.layer = self.fail_remove;
        !self.layer
    }
}

struct Still;
impl Content<Surface> for Still {
    fn mount(&mut self, surface: &Surface, size: Size) -> Outcome {
        surface.borrow_mut().push((size, 0, 0));
        Ok(())
    }
    fn update(&mut self, _: &Surface, _: Size, _: D) -> Outcome {
        Ok(())
    }
}

#[test]
fn obs_only_follows_the_verified_local_start_until_any_exit() {
    for (stop, change, fail_remove, expected, end) in [
        (None, None, false, Ok(()), 10100),
        (Some(180), None, false, Err(STOP), 180),
        (None, Some((223, None)), false, Err(LOST), 223),
        (Some(180), None, true, Err(REMOVAL), 180),
    ] {
        let mut host = Desktop {
            obs: true,
            debug: true,
            channel: Some(Rc::default()),
            select: 40,
            preparation: 33,
            orders: [(Some(true), 27)].into(),
            stop,
            change,
            fail_remove,
            ..Default::default()
        };
        assert_eq!(run(&mut host, Still), expected);
        assert_eq!(host.opened.get(), 1);
        assert_eq!(host.observed, [4402]);
        assert_eq!(host.removed, [end]);
        let messages = host.messages().join("\n");
        assert!(messages.contains("OBS: обработчик") && !messages.contains(obs::WARNING));
    }
}

#[test]
fn opening_obs_cannot_move_the_local_start_or_publish_a_late_trial() {
    for (open_delay, expected) in [(300, &[][..]), (90, &[4065][..])] {
        let mut host = Desktop {
            obs: true,
            select: 16,
            channel: Some(Rc::default()),
            open_delay,
            ..Default::default()
        };
        run(&mut host, Still).unwrap();
        assert_eq!(host.observed, expected);
        assert_eq!(host.removed, [10_016]);
        assert_eq!(
            host.messages().join("\n").contains(obs::WARNING),
            expected.is_empty()
        );
    }
}

#[test]
fn failed_preparation_never_opens_obs_and_update_failure_revokes_immediately() {
    for started in [false, true] {
        let mut host = Desktop {
            obs: true,
            select: 16,
            channel: Some(Rc::default()),
            orders: [(started.then_some(true), 0)].into(),
            ..Default::default()
        };
        assert!(run(&mut host, Broken { mount: false }).is_err());
        assert_eq!(host.opened.get(), usize::from(started));
        assert_eq!(host.removed, [16]);
        assert_eq!(host.messages().join("\n").contains(obs::WARNING), started);
    }
}

#[test]
fn optional_or_unavailable_obs_does_not_change_local_timing() {
    for (enabled, mapped) in [(false, true), (true, false), (true, true)] {
        let mut host = Desktop {
            obs: enabled,
            channel: mapped.then(Rc::default), // Область есть, но первый кадр ещё не отрисован.
            ..Default::default()
        };
        run(&mut host, Still).unwrap();
        assert_eq!(host.removed, [10000]);
        assert_eq!(host.opened.get(), usize::from(enabled));
        assert!(host.observed.is_empty());
        let messages = host.messages().join("\n");
        assert_eq!(messages.matches(obs::WARNING).count(), usize::from(enabled));
        assert_eq!(messages.contains("OBS:"), enabled);
    }
}

#[test]
fn obs_requires_fresh_readiness_and_does_not_replace_an_active_trial() {
    let shared = obs::Signal::default();
    assert_eq!(size_of::<obs::Signal>(), 32);
    for ready in [0, 749, 1001, u64::MAX] {
        shared.ready.store(ready, SeqCst);
        assert!(obs::Publication::start(&shared, 1000, || 1000, false).is_none());
        assert_eq!(shared.command.load(SeqCst), 0);
    }
    shared.ready.store(750, SeqCst);
    shared.command.store(3001, SeqCst);
    shared.heartbeat.store(950, SeqCst);
    assert!(obs::Publication::start(&shared, 1000, || 1000, false).is_none());
    assert_eq!(shared.heartbeat.load(SeqCst), 950);
    assert_eq!(shared.command.load(SeqCst), 3001);

    // После аварии старый сигнал не должен мешать следующей пробе.
    shared.ready.store(1450, SeqCst);
    let mut trial = obs::Publication::start(&shared, 1450, || 1450, true).unwrap();
    assert_eq!(shared.command.load(SeqCst), 5802);
    shared.command.store(6001, SeqCst);
    assert_eq!(trial.stop(), Some(obs::WARNING));
    assert_eq!(shared.command.load(SeqCst), 6001);
}

#[test]
fn obs_acknowledgement_heartbeat_and_stop_belong_to_one_start() {
    for (debug, command) in [(false, 4001), (true, 4002)] {
        let shared = obs::Signal::default();
        shared.ready.store(750, SeqCst);
        let mut trial = obs::Publication::start(&shared, 1000, || 1000, debug).unwrap();
        assert_eq!(shared.command.load(SeqCst), command);
        shared.ready.store(1099, SeqCst);
        assert_eq!(trial.update(|| 1099), None);
        assert_eq!(shared.heartbeat.load(SeqCst), 1000);
        assert_eq!(trial.update(|| 1100), None);
        assert_eq!(shared.heartbeat.load(SeqCst), 1100);
        shared.ack.store(command, SeqCst);
        assert!(trial.update(|| 1250).unwrap().contains("обработчик"));
        assert_eq!(trial.update(|| 1251), None);
        assert_eq!(shared.command.load(SeqCst), command);
        assert_eq!(trial.stop(), None);
        assert_eq!(shared.command.load(SeqCst), 0);
    }
}

#[test]
fn obs_failure_warns_once_and_reconnection_does_not_replay() {
    for failure in ["timeout", "lost ack", "stale", "paused"] {
        let shared = obs::Signal::default();
        shared.ready.store(1000, SeqCst);
        let mut trial = obs::Publication::start(&shared, 1000, || 1000, false).unwrap();
        if failure != "timeout" {
            shared.ack.store(4001, SeqCst);
            assert_ne!(trial.update(|| 1001), Some(obs::WARNING));
        }
        let when = match failure {
            "timeout" => {
                shared.ack.store(3999, SeqCst);
                assert_eq!(trial.update(|| 1249), None);
                1250
            }
            "lost ack" => {
                shared.ack.store(0, SeqCst);
                1016
            }
            "stale" => 1251,
            _ => {
                shared.ready.store(1500, SeqCst);
                1500
            }
        };
        assert_eq!(trial.update(|| when), Some(obs::WARNING), "{failure}");
        assert_eq!(shared.command.load(SeqCst), 0);
        shared.ready.store(1600, SeqCst);
        shared.ack.store(4001, SeqCst);
        assert_eq!(trial.update(|| 1600), None);
        assert_eq!(trial.stop(), None);
        assert_eq!(shared.command.load(SeqCst), 0);
    }
}

#[test]
fn obs_expiring_one_system_tick_before_the_window_is_not_a_disconnect() {
    let shared = obs::Signal::default();
    shared.ready.store(1000, SeqCst);
    let mut trial = obs::Publication::start(&shared, 1000, || 1000, false).unwrap();
    shared.ack.store(4001, SeqCst);
    for now in (1000..11000).step_by(100) {
        shared.ready.store(now, SeqCst);
        assert_ne!(trial.update(|| now), Some(obs::WARNING));
    }
    shared.ack.store(0, SeqCst);
    assert_eq!(trial.update(|| 11000), None);
    assert_eq!(shared.command.load(SeqCst), 0);
    assert_eq!(shared.heartbeat.load(SeqCst), 10900);
}

struct Animation;
impl Content<Surface> for Animation {
    fn mount(&mut self, surface: &Surface, size: Size) -> Outcome {
        self.update(surface, size, D::ZERO)
    }
    fn update(&mut self, surface: &Surface, size: Size, elapsed: D) -> Outcome {
        let ms = elapsed.as_millis();
        surface.borrow_mut().push((size, ms, (ms / 100) % 4));
        Ok(())
    }
}

#[test]
fn repeated_selection_and_preparation_do_not_change_the_display_interval() {
    let mut host = Desktop {
        select: 29_999,
        preparation: 700,
        show_delay: 100,
        ..Default::default()
    };
    run(&mut host, Still).unwrap();
    assert_eq!(host.shown, [(30_699, AREA)]);
    assert_eq!(host.removed, [40_799]);
    assert_eq!(*host.frames.borrow(), [((800, 600), 0, 0)]);
}

#[test]
fn missing_hotkey_message_requires_a_fresh_plain_f8() {
    let mut keys = Selection::new(true);
    assert!(!keys.pressed(true, false)); // F8 удерживается с предыдущего запуска.
    assert!(!keys.pressed(false, false));
    assert!(!keys.pressed(true, true));
    assert!(!keys.pressed(true, false)); // Отпустили модификатор при зажатой F8.
    assert!(!keys.pressed(false, false));
    assert!(keys.pressed(true, false));
    assert!(!keys.pressed(true, false));
}

struct DeferredCommit {
    commit: Commit<D>,
    log: Diagnostics,
    result: Result<bool, i32>,
}

impl DeferredCommit {
    fn new(host: &Desktop, debug: bool, result: Result<bool, i32>) -> Self {
        Self {
            commit: Commit::new(debug),
            log: Diagnostics {
                output: host.output().clone(),
                clock: Instant::now(),
            },
            result,
        }
    }
}

impl Content<Surface> for DeferredCommit {
    fn mount(&mut self, _: &Surface, _: Size) -> Outcome {
        Ok(())
    }

    fn update(&mut self, _: &Surface, _: Size, elapsed: D) -> Outcome {
        self.commit.update(
            &self.log,
            || {
                assert_eq!(elapsed, D::ZERO);
                Ok(D::from_millis(32))
            },
            |ready| {
                if elapsed < *ready {
                    Ok(false)
                } else {
                    self.result
                }
            },
        )
    }
}

#[test]
fn debug_commit_runs_once_after_show_and_never_delays_removal() {
    for (debug, stop, result, expected, removed, reports) in [
        (false, None, Err(-1), Ok(()), 10_000, 0),
        (true, Some(7), Ok(false), Err(STOP), 7, 1),
        (true, None, Ok(false), Ok(()), 10_000, 1),
        (true, None, Ok(true), Ok(()), 10_000, 2),
    ] {
        let mut host = Desktop {
            stop,
            ..Default::default()
        };
        let content = DeferredCommit::new(&host, debug, result);
        assert_eq!(run(&mut host, content), expected);
        assert_eq!(host.removed, [removed]);
        let lines = host.messages();
        let commits: Vec<_> = lines
            .iter()
            .filter(|s| s.contains("RequestCommitAsync"))
            .collect();
        assert_eq!(commits.len(), reports);
        if debug {
            let start = lines
                .iter()
                .position(|s| s.contains("Технический старт"))
                .unwrap();
            assert_eq!(commits[0], &lines[start + 1]);
            assert!(commits[0].contains("запрос отправки"));
        }
        if reports == 2 {
            assert!(commits[1].contains("завершён"));
        }
    }
}

#[test]
fn surface_errors_report_only_the_operation_and_numeric_hresult() {
    let (output, lines) = sync_channel(2);
    let log = Diagnostics {
        output,
        clock: Instant::now(),
    };
    log.report_hresult("SetLayeredWindowAttributes", 0x80070057u32 as i32);
    log.report_hresult("CreateDesktopWindowTarget", 0x80004005u32 as i32);
    let messages: Vec<_> = lines.try_iter().collect();
    assert_eq!(messages.len(), 2);
    assert!(messages[0].ends_with("мс] SetLayeredWindowAttributes: HRESULT=0x80070057"));
    assert!(messages[1].ends_with("мс] CreateDesktopWindowTarget: HRESULT=0x80004005"));
}

#[test]
fn failed_commit_reports_hresult_and_interrupts_without_confirmation() {
    let mut host = Desktop::default();
    let content = DeferredCommit::new(&host, true, Err(0x80004005u32 as i32));
    assert!(run(&mut host, content).unwrap_err().starts_with("Прервано"));
    assert_eq!(host.removed, [32]);
    let lines = host.messages();
    assert!(
        lines
            .iter()
            .any(|s| s.contains("RequestCommitAsync") && s.contains("HRESULT=0x80004005"))
    );
    assert!(!lines.iter().any(|s| s.contains("завершён")));
}

struct Loading {
    pending: usize,
    result: Outcome,
}

impl Content<Surface> for Loading {
    fn mount(&mut self, surface: &Surface, size: Size) -> Outcome {
        Still.mount(surface, size)
    }

    fn ready(&mut self, _: &Surface) -> Outcome<bool> {
        if self.pending == 0 {
            return self.result.map(|_| true);
        }
        self.pending -= 1;
        Ok(false)
    }

    fn update(&mut self, _: &Surface, _: Size, _: D) -> Outcome {
        Ok(())
    }
}

#[test]
fn pending_filter_stays_hidden_and_keeps_the_full_display_time() {
    let mut host = Desktop::default();
    run(
        &mut host,
        Loading {
            pending: 2,
            result: Ok(()),
        },
    )
    .unwrap();
    assert_eq!(host.shown, [(32, AREA)]);
    assert_eq!(host.removed, [10_032]);
}

#[test]
fn pending_filter_handles_stop_focus_loss_failure_and_timeout_before_showing() {
    for (stop, change, pending, reason, at) in [
        (Some(7), None, 1, STOP, 7),
        (None, Some((8, None)), 1, LOST, 8),
        (None, None, 1, "ошибка фильтра", 16),
        (None, None, 125, "Отказ: фильтр не загрузился за 2 с", 2000),
        (
            None,
            None,
            usize::MAX,
            "Отказ: фильтр не загрузился за 2 с",
            2000,
        ),
    ] {
        let mut host = Desktop {
            stop,
            change,
            ..Default::default()
        };
        let result = run(
            &mut host,
            Loading {
                pending,
                result: Err("ошибка фильтра"),
            },
        );
        assert_eq!(result, Err(reason));
        assert!(host.shown.is_empty() && host.held.is_empty());
        assert_eq!(host.removed, [at]);
        assert!(
            !host
                .messages()
                .iter()
                .any(|line| line.contains("Технический старт"))
        );
    }
}

#[test]
fn selection_deadline_uses_f8_receipt_before_debug_lookup() {
    let mut host = Desktop {
        select: 29_999,
        lookup_delay: 2,
        ..Default::default()
    };
    run(&mut host, Still).unwrap();
    assert_eq!(host.shown, [(30_001, AREA)]);
    assert_eq!(host.removed, [40_001]);

    let mut late = Desktop {
        select: 30_000,
        lookup_delay: 2,
        ..Default::default()
    };
    assert!(run(&mut late, Still).unwrap_err().starts_with("Отказ"));
    assert!(late.shown.is_empty() && late.removed.is_empty());
}

#[test]
fn stop_during_debug_lookup_beats_timely_f8() {
    let mut host = Desktop {
        select: 29_999,
        lookup_delay: 2,
        stop: Some(30_000),
        ..Default::default()
    };
    assert_eq!(run(&mut host, Still), Err(STOP));
    assert!(host.shown.is_empty() && host.removed.is_empty());
}

#[test]
fn selection_at_timeout_is_too_late() {
    let mut host = Desktop {
        select: 30_000,
        ..Default::default()
    };
    assert!(run(&mut host, Still).is_err());
    assert_eq!(host.ms, 30_000);
    assert!(host.shown.is_empty() && host.removed.is_empty());
}

#[test]
fn interchangeable_animation_receives_elapsed_time_until_removal() {
    let mut host = Desktop {
        preparation: 400,
        steps: vec![1; 10_000].into(),
        ..Default::default()
    };
    run(&mut host, Animation).unwrap();
    let frames = host.frames.borrow();
    assert_eq!(frames.first(), Some(&((800, 600), 0, 0)));
    assert!(frames.contains(&((800, 600), 5000, 2)));
    assert_eq!(frames.last(), Some(&((800, 600), 9999, 3)));
    assert_eq!(host.shown, [(400, AREA)]);
    assert_eq!(host.removed, [10_400]);
    assert_eq!(Rc::strong_count(&host.frames), 1);
}

#[test]
fn follows_physical_client_bounds_on_a_scaled_left_monitor() {
    let moved = Area {
        x: -1800,
        y: -50,
        size: (1200, 900),
    };
    let mut host = Desktop {
        moved: Some(moved),
        ..Default::default()
    };
    run(&mut host, Animation).unwrap();
    assert_eq!(host.shown, [(0, AREA), (500, moved)]);
    assert!(host.frames.borrow().contains(&((1200, 900), 500, 1)));
}

#[test]
fn rejects_empty_inverted_and_overflowing_bounds() {
    assert_eq!(
        Area::from_corners(-1900, -40, -1100, 560).unwrap().size,
        (800, 600)
    );
    assert!(Area::from_corners(5, 0, 5, 1).is_none());
    assert!(Area::from_corners(0, 0, 1, -1).is_none());
    assert!(Area::from_corners(i32::MIN, 0, 1, 1).is_none());
    assert!(Area::from_corners(0, -1, 1, i32::MAX).is_none());
}

#[test]
fn stop_wins_before_or_with_selection_during_setup_and_at_deadline() {
    for (select, stop, shown) in [(2, 1, 0), (0, 0, 0), (0, 5, 0), (0, 6, 1), (0, 10_005, 1)] {
        let mut host = Desktop {
            select,
            preparation: 5,
            stop: Some(stop),
            ..Default::default()
        };
        assert!(run(&mut host, Still).unwrap_err().contains("стоп"));
        let messages = host.messages();
        assert!(messages.iter().any(|line| line.contains("F9: опрос")));
        if stop <= select {
            assert!(!messages.iter().any(|line| line.contains("F8: сообщение")));
        }
        assert_eq!(host.ms, stop);
        assert_eq!(host.shown.len(), shown);
        assert_eq!(host.removed.len(), usize::from(stop >= 5));
    }
}

#[test]
fn focus_loss_minimization_or_target_replacement_never_transfers_the_layer() {
    for replacement in [None, Some((9, 2)), Some((1, 9))] {
        for at in [5, 10, 10_005] {
            let mut host = Desktop {
                preparation: 5,
                change: Some((at, replacement)),
                ..Default::default()
            };
            assert!(run(&mut host, Still).is_err());
            assert_eq!(host.shown.len(), usize::from(at > 5));
            assert_eq!(host.removed, [at]);
        }
    }
}

#[test]
fn partial_reservation_or_existing_layer_blocks_admission() {
    for mut host in [
        Desktop {
            busy: Some(Key::Stop),
            ..Default::default()
        },
        Desktop {
            busy: Some(Key::Select),
            ..Default::default()
        },
        Desktop {
            layer: true,
            ..Default::default()
        },
    ] {
        assert!(run(&mut host, Still).is_err());
        assert!(host.shown.is_empty() && host.removed.is_empty());
        assert!(host.held.is_empty());
    }
}

struct Broken {
    mount: bool,
}
impl Content<Surface> for Broken {
    fn mount(&mut self, _: &Surface, _: Size) -> Outcome {
        if self.mount {
            Err("монтаж")
        } else {
            Ok(())
        }
    }
    fn update(&mut self, _: &Surface, _: Size, _: D) -> Outcome {
        Err("обновление")
    }
}

#[test]
fn every_partial_start_is_removed_once_before_unlocking() {
    for (create, mount, hidden, shows) in [
        (true, false, None, 0),
        (false, true, None, 0),
        (false, false, None, 1),
        (false, false, Some(0), 1),
        (false, false, Some(10_000), 1),
    ] {
        let mut host = Desktop {
            fail_create: create,
            hidden,
            ..Default::default()
        };
        let result = if hidden.is_some() {
            run(&mut host, Still)
        } else {
            run(&mut host, Broken { mount })
        };
        assert!(result.is_err());
        assert_eq!(host.shown.len(), shows);
        assert_eq!(host.removed, [hidden.unwrap_or(0)]);
        assert!(host.held.is_empty() && !host.layer);
    }
}

#[test]
fn removal_failure_overrides_timeout_stop_and_failed_start() {
    for (stop, fail_create) in [(None, false), (Some(5), false), (None, true)] {
        let mut host = Desktop {
            stop,
            fail_create,
            fail_remove: true,
            ..Default::default()
        };
        let error = run(&mut host, Still).unwrap_err();
        assert!(error.contains("Ошибка снятия") && error.contains("проверьте экран"));
        let lines = host.messages();
        assert!(lines.last().unwrap().contains(REMOVAL));
        assert!(!lines.iter().any(|line| line.contains("Завершено")));
        assert_eq!(host.removed.len(), 1);
        assert!(host.held.is_empty());
        assert!(run(&mut host, Still).is_err());
        assert_eq!(host.removed.len(), 1);
    }
}

#[test]
fn elapsed_duration_does_not_announce_success_before_windows_cleanup() {
    for failure in ["служебное окно", "очередь Windows"] {
        let (result, lines) = Desktop::default().session(Err(failure));
        assert_eq!(result.unwrap_err().to_string(), failure);
        assert!(!lines.iter().any(|line| line.contains("Завершено")));
        assert!(lines.last().unwrap().contains(failure));
    }
}

#[test]
fn stop_and_removal_errors_are_reported_once_even_if_cleanup_fails() {
    for (fail_remove, reason) in [(false, STOP), (true, REMOVAL)] {
        let host = Desktop {
            stop: Some(50),
            fail_remove,
            ..Default::default()
        };
        let (result, lines) = host.session(Err("очередь Windows"));
        let error = result.unwrap_err();
        assert!(error.is::<Reported>());
        assert_eq!(error.to_string(), reason);
        assert_eq!(lines.iter().filter(|line| line.contains(reason)).count(), 1);
        assert!(lines.last().unwrap().contains(reason));
    }
}

#[test]
fn operator_can_distinguish_waiting_technical_start_completion_and_interruption() {
    let host = Desktop {
        select: 3,
        preparation: 5,
        ..Default::default()
    };
    let (result, messages) = host.session(Ok(()));
    result.unwrap();
    let hint = &messages[0];
    for text in ["F8", "F9", "30"] {
        assert!(hint.contains(text));
    }
    assert!(!hint.contains("Ctrl") && !hint.contains("Alt"));
    assert!(
        messages
            .iter()
            .any(|line| line.contains("[3 мс] F8: сообщение"))
    );
    assert!(
        messages
            .iter()
            .any(|line| line.contains("[8 мс] Фильтр подключён"))
    );
    assert!(messages.iter().any(|line| line.contains("[8 мс]")
        && line.contains("старт")
        && line.contains("10 с")
        && line.contains("игрок")));
    let end = messages.last().unwrap();
    assert!(end.contains("мс]"));
    assert!(end.contains("Завершено"));
    assert!(
        messages
            .iter()
            .any(|line| line.contains("[10008 мс] Слой снят"))
    );

    let host = Desktop {
        stop: Some(50),
        ..Default::default()
    };
    let (result, lines) = host.session(Ok(()));
    assert!(result.unwrap_err().to_string().starts_with("Прервано"));
    assert!(lines.last().unwrap().contains("стоп"));
    let host = Desktop {
        select: 30_000,
        ..Default::default()
    };
    let (result, lines) = host.session(Ok(()));
    assert!(result.unwrap_err().to_string().starts_with("Отказ"));
    assert!(lines.last().unwrap().contains("Отказ"));
}

#[test]
fn rejected_selection_still_reports_the_key_before_the_reason() {
    let host = Desktop {
        change: Some((0, None)),
        ..Default::default()
    };
    let (result, lines) = host.session(Ok(()));
    assert_eq!(result.unwrap_err().to_string(), INVALID);
    assert!(lines[1].contains("F8: сообщение"));
    assert!(lines.last().unwrap().contains(INVALID));
}

#[test]
fn placement_reports_signed_coordinates_and_scale_only_on_screen_changes() {
    let host = Desktop::default();
    let left = Area::from_corners(-1920, -50, 0, 1030).unwrap();
    let screen = Some((left, false, 144));
    let mut last: Option<Screen> = None;
    for (x, current) in [
        (-1800, screen),
        (-1799, screen),
        (-1798, None),
        (-1797, None),
    ] {
        host.report_placement(Area { x, ..AREA }, current, last.replace(current));
    }
    let lines = host.messages();
    assert_eq!(lines.len(), 4);
    assert!(lines[0].contains("(-1800, 20)") && lines[0].contains("800×600"));
    assert!(lines[1].contains("(-1920, -50)") && lines[1].contains("1920×1080"));
    assert!(lines[1].contains("основной: нет") && lines[1].contains("144 DPI (150%)"));
    assert!(lines[3].contains("недоступны"));
}

#[test]
fn debug_selection_only_reports_a_safe_executable_basename() {
    let host = Desktop::default();
    let unavailable = "имя недоступно";
    for (path, name) in [
        (Some(r"C:\private\Игра.EXE"), "Игра.EXE"),
        (Some("dir/app.exe"), "app.exe"),
        (Some("dir/a\nb.exe"), unavailable),
        (Some("a\u{1b}b.exe"), unavailable),
        (Some("a\u{202e}b.exe"), unavailable),
        (None, unavailable),
    ] {
        host.report_selection("опрос", true, || path.and_then(executable_name));
        let lines = host.messages();
        assert!(lines[0].contains("F8: опрос"));
        assert_eq!(lines[1], format!("[0 мс] Приложение: {name}"));
    }
}

#[test]
fn stalled_reader_cannot_hold_the_layer_or_hotkeys() {
    for stop in [None, Some(13)] {
        let (output, lines) = sync_channel(1);
        let mut host = Desktop {
            output: OnceCell::from(output),
            lines: OnceCell::from(lines),
            stop,
            ..Default::default()
        };
        assert_eq!(run(&mut host, Still), stop.map_or(Ok(()), |_| Err(STOP)));
        assert!(host.messages()[0].contains("F8"));
        assert_eq!(host.removed, [stop.unwrap_or(10_000)]);
        assert!(!host.layer && host.held.is_empty());
    }
}

#[test]
fn first_f8_binds_before_the_next_message_can_change_focus() {
    let mut host = Desktop {
        switch_on_select: true,
        ..Default::default()
    };
    assert_eq!(run(&mut host, Still), Err(LOST));
    assert!(host.shown.is_empty());
}

#[test]
fn returning_to_the_original_window_between_polls_cannot_resume() {
    let mut host = Desktop {
        focus_round_trip: true,
        steps: [13].into(),
        ..Default::default()
    };
    assert_eq!(run(&mut host, Still), Err(LOST));
    assert_eq!(host.removed, [13]);
}

#[test]
fn target_or_bounds_changing_during_final_ready_check_prevent_show() {
    struct Finishing(Rc<Cell<u64>>);
    impl Content<Surface> for Finishing {
        fn mount(&mut self, surface: &Surface, size: Size) -> Outcome {
            Still.mount(surface, size)
        }
        fn ready(&mut self, _: &Surface) -> Outcome<bool> {
            self.0.set(1);
            Ok(true)
        }
        fn update(&mut self, _: &Surface, _: Size, _: D) -> Outcome {
            unreachable!()
        }
    }

    for (change, moved) in [
        (Some((500, Some((1, 9)))), None),
        (None, Some(Area { x: 25, ..AREA })),
    ] {
        let mut host = Desktop {
            preparation: 499,
            change,
            moved,
            obs: true,
            ..Default::default()
        };
        let filter = Finishing(host.check_delay.clone());
        assert_eq!(run(&mut host, filter), Err(LOST));
        assert!(host.shown.is_empty());
        assert_eq!(host.opened.get(), 0);
        assert_eq!(host.removed, [500]);
    }
}

#[test]
fn stop_during_final_target_check_prevents_show() {
    let mut host = Desktop {
        delay_area_at: Some(0),
        stop: Some(1),
        ..Default::default()
    };
    assert_eq!(run(&mut host, Still), Err(STOP));
    assert!(host.shown.is_empty());
    assert_eq!(host.removed, [1]);
}

#[test]
fn stop_during_target_check_beats_pending_filter_timeout() {
    let mut host = Desktop {
        delay_area_at: Some(1999),
        steps: [15].into(),
        stop: Some(2000),
        ..Default::default()
    };
    let filter = Loading {
        pending: usize::MAX,
        result: Ok(()),
    };
    assert_eq!(run(&mut host, filter), Err(STOP));
    assert!(host.shown.is_empty());
    assert_eq!(host.removed, [2000]);
}

#[test]
fn stop_during_visibility_check_beats_elapsed_deadline() {
    let mut host = Desktop {
        stop_at_end: true,
        stop: Some(10_000),
        steps: vec![1; 9999].into(),
        ..Default::default()
    };
    assert_eq!(run(&mut host, Still), Err(STOP));
    assert_eq!(host.ms, 9999);
    assert_eq!(host.removed, [10_000]);
}

#[test]
fn irregular_wakes_deliver_pending_stop_on_first_poll() {
    let mut host = Desktop {
        steps: [3, 16, 5].into(),
        stop: Some(7),
        ..Default::default()
    };
    assert_eq!(run(&mut host, Still), Err(STOP));
    assert_eq!(host.removed, [19]);
}

#[test]
fn irregular_wakes_never_wait_past_the_selection_or_display_deadline() {
    let mut host = Desktop {
        select: 40_000,
        steps: [3, 7, 11].into(),
        ..Default::default()
    };
    assert!(run(&mut host, Still).is_err());
    assert_eq!(host.ms, 30_000);
    let mut host = Desktop {
        steps: [10, 4, 9].into(),
        ..Default::default()
    };
    run(&mut host, Still).unwrap();
    assert_eq!(host.removed, [10_000]);
}

#[test]
fn correct_order_is_checked_every_100_ms_without_raising_or_repeated_logs() {
    for debug in [false, true] {
        let mut host = Desktop {
            debug,
            show_delay: 12,
            ..Default::default()
        };
        run(&mut host, Still).unwrap();
        assert_eq!(host.measured, (12..10_012).step_by(100).collect::<Vec<_>>());
        assert!(host.raised.is_empty());
        assert_eq!(host.removed, [10_012]);
        let lines = host.messages();
        let reports = lines.iter().filter(|s| s.contains("выше цели")).count();
        assert_eq!(reports, usize::from(debug));
        let flags: Vec<_> = lines.iter().filter(|s| s.contains("TOPMOST")).collect();
        assert_eq!(host.style_reads.get(), usize::from(debug));
        assert_eq!(flags.len(), usize::from(debug));
        if debug {
            assert!(flags[0].contains("TOPMOST: слой — неизвестно, цель — неизвестно"));
        }
    }
}

#[test]
fn debug_distinguishes_raise_failure_from_a_successful_call_with_no_effect() {
    for fail_raise in [false, true] {
        let mut host = Desktop {
            debug: true,
            styles: (Some(true), Some(false)),
            orders: [(Some(false), 0), (Some(false), 0)].into(),
            fail_raise,
            ..Default::default()
        };
        assert!(run(&mut host, Still).unwrap_err().starts_with("Отказ"));
        assert_eq!(host.raised, [0]);
        assert_eq!(host.removed, [0]);
        let lines = host.messages();
        assert!(!lines.iter().any(|s| s.contains("Технический старт")));
        assert!(
            lines
                .iter()
                .any(|s| s.ends_with("TOPMOST: слой — да, цель — нет"))
        );
        if fail_raise {
            assert_eq!(host.measured, [0]);
            assert!(lines.iter().any(|s| s.ends_with("SetWindowPos: отказ")));
            assert!(!lines.iter().any(|s| s.contains("После коррекции")));
        } else {
            assert_eq!(host.measured, [0, 0]);
            let call = lines
                .iter()
                .position(|s| s.ends_with("SetWindowPos: успех"))
                .expect("нет результата SetWindowPos");
            assert!(
                lines[call + 1..]
                    .iter()
                    .any(|s| s.contains("После коррекции слой ниже цели"))
            );
            assert!(!lines.iter().any(|s| s.contains("HRESULT")));
        }
    }
}

#[test]
fn ordinary_correction_has_no_debug_reports() {
    let mut host = Desktop {
        orders: [(Some(false), 0)].into(),
        ..Default::default()
    };
    run(&mut host, Still).unwrap();
    assert_eq!(host.raised, [0]);
    for line in host.messages() {
        assert!(
            !line.contains("TOPMOST")
                && !line.contains("SetWindowPos")
                && !line.contains("коррекции")
        );
    }
}

#[test]
fn order_is_restored_before_start_and_again_while_stationary_without_extending_time() {
    let mut host = Desktop {
        debug: true,
        orders: [
            (Some(false), 0),
            (Some(true), 7),
            (Some(false), 0),
            (Some(true), 9),
        ]
        .into(),
        ..Default::default()
    };
    run(&mut host, Still).unwrap();
    assert_eq!(host.shown, [(0, AREA)]);
    assert_eq!(host.raised, [0, 107]);
    assert_eq!(host.measured[..4], [0, 0, 107, 107]);
    assert_eq!(host.removed, [10_007]);
    let lines = host.messages();
    let start = lines
        .iter()
        .position(|s| s.contains("Технический старт"))
        .unwrap();
    for phase in [&lines[..start], &lines[start..]] {
        assert_eq!(phase.iter().filter(|s| s.contains("ниже цели")).count(), 1);
        assert_eq!(phase.iter().filter(|s| s.contains("выше цели")).count(), 1);
        assert_eq!(phase.iter().filter(|s| s.contains("TOPMOST")).count(), 2);
    }
}

#[test]
fn uncertain_or_failed_order_refuses_then_interrupts_and_always_cleans_up_once() {
    for (running, prefix, at) in [(false, "Отказ", 0), (true, "Прервано", 100)] {
        for (first, second, fail_raise, raises, reason) in [
            (None, None, false, 0, "неизвестен"),
            (Some(false), None, true, 1, "поднять"),
            (Some(false), None, false, 1, "неизвестен"),
            (Some(false), Some(false), false, 1, "поднять"),
        ] {
            let mut host = Desktop {
                orders: [(first, 0), (second, 0)].into(),
                fail_raise,
                ..Default::default()
            };
            if running {
                host.orders.push_front((Some(true), 0));
            }
            let error = run(&mut host, Still).unwrap_err();
            assert!(
                error.starts_with(prefix) && error.contains(reason),
                "{error}"
            );
            assert_eq!(host.raised.len(), raises);
            assert_eq!(host.removed, [at]);
            assert!(!host.layer && host.held.is_empty());
            assert_eq!(
                host.messages()
                    .iter()
                    .any(|s| s.contains("Технический старт")),
                running
            );
        }
    }
}

#[test]
fn stop_or_replacement_during_measurement_prevents_correction() {
    for (stop, change, reason) in [
        (Some(101), None, STOP),
        (None, Some((101, Some((1, 9)))), LOST),
    ] {
        let mut host = Desktop {
            orders: [(Some(true), 0), (Some(false), 1)].into(),
            stop,
            change,
            ..Default::default()
        };
        assert_eq!(run(&mut host, Still), Err(reason));
        assert_eq!(host.measured, [0, 100]);
        assert!(host.raised.is_empty());
        assert_eq!(host.removed, [101]);
    }
}

#[test]
fn failed_initial_recheck_never_announces_start_and_stop_beats_failure() {
    for (stop, expected) in [(None, "Отказ"), (Some(1), STOP)] {
        let mut host = Desktop {
            orders: [(Some(false), 0), (Some(true), 1)].into(),
            hidden: Some(1),
            stop,
            ..Default::default()
        };
        assert!(run(&mut host, Still).unwrap_err().starts_with(expected));
        assert_eq!(host.raised, [0]);
        assert_eq!(host.removed, [1]);
        assert!(
            !host
                .messages()
                .iter()
                .any(|s| s.contains("Технический старт"))
        );
    }
}

#[test]
fn elapsed_deadline_during_measurement_prevents_correction_and_another_wait() {
    let mut host = Desktop {
        orders: vec![(Some(true), 0); 99].into(),
        ..Default::default()
    };
    host.orders.push_back((Some(false), 100));
    run(&mut host, Still).unwrap();
    assert_eq!(host.measured.last(), Some(&9900));
    assert!(host.raised.is_empty());
    assert_eq!(host.removed, [10_000]);
}

#[test]
fn first_place_failure_is_a_refusal_but_later_errors_interrupt() {
    let mut host = Desktop {
        fail_place: Some(0),
        ..Default::default()
    };
    assert!(run(&mut host, Still).unwrap_err().starts_with("Отказ"));
    assert_eq!(host.removed, [0]);
    assert!(host.shown.is_empty() && host.held.is_empty());
    let mut host = Desktop {
        fail_place: Some(500),
        moved: Some(Area { x: 20, ..AREA }),
        ..Default::default()
    };
    assert!(run(&mut host, Still).unwrap_err().starts_with("Прервано"));
    assert_eq!(host.removed, [500]);
}

#[test]
fn content_failure_after_technical_start_interrupts() {
    let mut host = Desktop::default();
    assert!(
        run(&mut host, Broken { mount: false })
            .unwrap_err()
            .starts_with("Прервано")
    );
    assert_eq!(host.removed, [0]);
}
