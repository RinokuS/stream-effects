#![cfg_attr(not(any(windows, test)), allow(dead_code))]

use crate::{Error, Preset};
use std::fmt;
use std::io::Write;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::{Duration, Instant};

#[cfg(windows)]
mod blur;
mod obs;
#[cfg(test)]
mod tests;
#[cfg(windows)]
mod windows;

/// Сообщение передано потоку диагностики, повторная запись в stderr может зависнуть.
#[derive(Debug)]
pub struct Reported(pub &'static str);

impl fmt::Display for Reported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Reported {}

pub fn blur() -> Result<(), Error> {
    blur_with_debug(false)
}

pub fn blur_with_debug(debug: bool) -> Result<(), Error> {
    probe(debug, false)
}

pub fn blur_with_obs(debug: bool) -> Result<(), Error> {
    probe(debug, true)
}

fn probe(debug: bool, obs: bool) -> Result<(), Error> {
    #[cfg(windows)]
    return windows::probe(blur::Blur::new(debug), windows::Options { debug, obs });
    #[cfg(not(windows))]
    {
        let _ = (debug, obs);
        Err(UNSUPPORTED.into())
    }
}

const UNSUPPORTED: &str = "Отказ: для размытия требуется Windows 11 x64";
const REMOVAL: &str = "Ошибка снятия слоя. Процесс завершается, проверьте экран";
type Outcome<T = ()> = Result<T, &'static str>;
type Size = (i32, i32);
type Screen = Option<(Area, bool, u32)>;
type TimedSelection<T> = (Duration, (T, Area));

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Key {
    Stop,
    Select,
}

const STOP: &str = "Прервано: стоп оператора";

#[derive(Clone)]
struct Diagnostics {
    output: SyncSender<String>,
    clock: Instant,
}

impl Diagnostics {
    fn report(&self, line: impl fmt::Display) {
        report(&self.output, self.clock.elapsed(), line);
    }

    fn report_hresult(&self, operation: &'static str, code: i32) {
        self.report(format_args!("{operation}: HRESULT=0x{code:08X}"));
    }
}

fn with_diagnostics(
    mut writer: impl Write + Send + 'static,
    session: impl FnOnce(Diagnostics) -> Outcome,
) -> Result<(), Error> {
    let (output, lines) = sync_channel::<String>(32);
    let (done, drained) = sync_channel(1);
    std::thread::Builder::new()
        .spawn(move || {
            for line in lines {
                if writeln!(writer, "{line}").is_err() {
                    break;
                }
            }
            let _ = done.send(());
        })
        .map_err(|_| "Отказ: не удалось запустить вывод диагностики")?;
    let diagnostics = Diagnostics {
        output,
        clock: Instant::now(),
    };
    let result = session(diagnostics.clone());
    // Об ошибке снятия уже сообщил run; не задерживаем выход процесса.
    if result != Err(REMOVAL) {
        diagnostics.report(result.err().unwrap_or("Завершено: прошло 10 с"));
        drop(diagnostics);
        let _ = drained.recv_timeout(Duration::from_millis(50));
    }
    result.map_err(|message| Reported(message).into())
}

fn report(output: &SyncSender<String>, elapsed: Duration, line: impl fmt::Display) {
    let _ = output.try_send(format!("[{} мс] {line}", elapsed.as_millis()));
}

struct Selection {
    f8_down: bool,
}

impl Selection {
    fn new(f8_down: bool) -> Self {
        Self { f8_down }
    }

    fn pressed(&mut self, f8_down: bool, modified: bool) -> bool {
        let was_down = std::mem::replace(&mut self.f8_down, f8_down);
        !modified && f8_down && !was_down
    }
}

fn executable_name(path: &str) -> Option<String> {
    let name = path.rsplit(['\\', '/']).next()?;
    let (stem, extension) = name.rsplit_once('.')?;
    if stem.is_empty()
        || !extension.eq_ignore_ascii_case("exe")
        || name.chars().any(|c| {
            c.is_control()
                || matches!(c, ':' | '\u{061c}' | '\u{200e}' | '\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return None;
    }
    Some(name.to_owned())
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Focus<W> {
    #[default]
    Waiting,
    Watching(W),
    Lost,
}

impl<W: Eq> Focus<W> {
    fn changed(self, window: W) -> Self {
        match self {
            Self::Watching(original) if original != window => Self::Lost,
            other => other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Area {
    x: i32,
    y: i32,
    size: Size,
}

impl Area {
    fn from_corners(x: i32, y: i32, right: i32, bottom: i32) -> Option<Self> {
        let size = (right.checked_sub(x)?, bottom.checked_sub(y)?);
        (size.0 > 0 && size.1 > 0).then_some(Self { x, y, size })
    }
}

impl fmt::Display for Area {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "({}, {}), {}×{} пикс.",
            self.x, self.y, self.size.0, self.size.1
        )
    }
}

enum Commit<A> {
    Request,
    Pending(A),
    Done,
}

impl<A> Commit<A> {
    fn new(debug: bool) -> Self {
        if debug { Self::Request } else { Self::Done }
    }

    fn update(
        &mut self,
        log: &Diagnostics,
        request: impl FnOnce() -> Result<A, i32>,
        poll: impl FnOnce(&A) -> Result<bool, i32>,
    ) -> Outcome {
        let failed = |code: i32| {
            log.report_hresult("RequestCommitAsync", code);
            "Прервано: ошибка отправки изменений композитору"
        };
        if matches!(self, Self::Request) {
            log.report("RequestCommitAsync: запрос отправки изменений композитору");
            *self = Self::Pending(request().map_err(failed)?);
        }
        if let Self::Pending(action) = self
            && poll(action).map_err(failed)?
        {
            *self = Self::Done;
            log.report("RequestCommitAsync: запрос завершён. Видимость проверяет игрок");
        }
        Ok(())
    }
}

trait Content<S> {
    fn mount(&mut self, surface: &S, size: Size) -> Outcome;
    fn ready(&mut self, _surface: &S) -> Outcome<bool> {
        Ok(true)
    }
    fn update(&mut self, surface: &S, size: Size, elapsed: Duration) -> Outcome;
}

trait Host {
    type Target: Eq;
    type Surface;
    type Mapping: std::ops::Deref<Target = obs::Signal>;
    fn obs_enabled(&self) -> bool;
    fn open_obs(&self) -> Option<Self::Mapping>;
    fn uptime_ms(&self) -> u64;
    fn output(&self) -> &SyncSender<String>;
    fn report(&self, line: impl fmt::Display) {
        report(self.output(), self.now(), line);
    }
    fn report_selection(&self, source: &str, debug: bool, lookup: impl FnOnce() -> Option<String>) {
        self.report(format_args!("F8: {source}"));
        if debug {
            let name = lookup();
            self.report(format_args!(
                "Приложение: {}",
                name.as_deref().unwrap_or("имя недоступно")
            ));
        }
    }
    fn stop(&self, source: &str) -> &'static str {
        self.report(format_args!("F9: {source}"));
        STOP
    }
    fn report_placement(&self, area: Area, screen: Screen, previous: Option<Screen>) {
        if previous == Some(screen) {
            return;
        }
        self.report(format_args!("Слой совпадает с целью: {area}"));
        match screen {
            Some((bounds, primary, dpi)) => {
                let primary = if primary { "да" } else { "нет" };
                self.report(format_args!(
                    "Экран слоя: {bounds}, основной: {primary}, {dpi} DPI ({}%)",
                    (dpi * 100 + 48) / 96
                ));
            }
            None => self.report("Экран слоя и DPI недоступны"),
        }
    }
    fn reserve(&mut self, key: Key) -> Outcome;
    fn release(&mut self, key: Key) -> Outcome;
    fn has_layer(&self) -> bool;
    fn visible(&self, area: Area) -> bool;
    fn now(&self) -> Duration;
    fn wait(&mut self, timeout: Duration);
    fn poll(&mut self) -> Outcome<Option<TimedSelection<Self::Target>>>;
    fn check(&self) -> Outcome;
    fn foreground(&self) -> Option<(Self::Target, Area)>;
    fn target_area(&self, target: &Self::Target) -> Outcome<Area> {
        self.foreground()
            .filter(|(id, _)| id == target)
            .map(|(_, area)| area)
            .ok_or(LOST)
    }
    fn create(&mut self, area: Area) -> Outcome<Self::Surface>;
    fn place(&mut self, area: Area) -> Outcome;
    fn debug(&self) -> bool;
    fn topmost(&self, target: &Self::Target) -> (Option<bool>, Option<bool>);
    fn report_order(&self, target: &Self::Target, above: Option<bool>, corrected: bool) {
        let stage = if corrected {
            "После коррекции"
        } else {
            "Порядок:"
        };
        let order = match above {
            Some(true) => "слой выше цели",
            Some(false) => "слой ниже цели",
            None => "порядок неизвестен",
        };
        let flag = |value| match value {
            Some(true) => "да",
            Some(false) => "нет",
            None => "неизвестно",
        };
        let (layer, target) = self.topmost(target);
        self.report(format_args!(
            "{stage} {order}. TOPMOST: слой — {}, цель — {}",
            flag(layer),
            flag(target)
        ));
    }
    fn above(&mut self, target: &Self::Target) -> Option<bool>;
    fn raise(&mut self) -> bool;
    fn remove(&mut self) -> bool;
}

const TICK: Duration = Duration::from_millis(16);
const ORDER_INTERVAL: Duration = Duration::from_millis(100);
const TIMEOUT: Duration = Duration::from_secs(30);
const LOST: &str = "Прервано: окно игры недоступно или потеряло фокус";
const INVALID: &str = "Отказ: выберите видимое окно игры";
const HIDDEN: &str = "Прервано: не удалось проверить видимость и границы слоя";

fn ensure_order<H: Host>(
    host: &mut H,
    target: &H::Target,
    area: Area,
    deadline: Option<Duration>,
) -> Outcome {
    let (unknown, failed, hidden) = if deadline.is_none() {
        (
            "Отказ: порядок слоя и цели неизвестен",
            "Отказ: не удалось поднять слой выше цели",
            "Отказ: не удалось проверить видимость и границы слоя",
        )
    } else {
        (
            "Прервано: порядок слоя и цели неизвестен",
            "Прервано: не удалось поднять слой выше цели",
            HIDDEN,
        )
    };
    let measure = |host: &mut H, corrected: bool| {
        let above = host.above(target);
        let current = host.target_area(target);
        let visible = host.visible(area);
        host.check()?;
        if (current? != area && deadline.is_none()) || !visible {
            return Err(hidden);
        }
        if host.debug() && (deadline.is_none() || corrected || above == Some(false)) {
            host.report_order(target, above, corrected);
            host.check()?;
        }
        above.ok_or(unknown)
    };
    if measure(host, false)? {
        return Ok(());
    }
    if deadline.is_some_and(|end| host.now() >= end) {
        return Ok(());
    }
    let raised = host.raise();
    if host.debug() {
        host.report(if raised {
            "SetWindowPos: успех"
        } else {
            "SetWindowPos: отказ"
        });
    }
    host.check()?;
    if !raised || !measure(host, true)? {
        return Err(failed);
    }
    Ok(())
}

fn run<H: Host>(host: &mut H, content: impl Content<H::Surface>) -> Outcome {
    if host.has_layer() {
        return Err("Отказ: слой уже существует");
    }
    host.reserve(Key::Stop)?;
    let result = host.reserve(Key::Select).and_then(|_| {
        let mut publication = None;
        let result = present(host, content, &mut publication);
        if let Some(mut publication) = publication
            && let Some(message) = publication.stop()
        {
            host.report(message);
        }
        let had_layer = host.has_layer();
        let removal = if had_layer && !host.remove() {
            host.report(REMOVAL);
            Err(REMOVAL)
        } else {
            Ok(())
        };
        let released = host.release(Key::Select);
        removal?;
        if had_layer {
            host.report("Слой снят");
        }
        released.and(result)
    });
    result.and(host.release(Key::Stop))
}

fn present<H: Host>(
    host: &mut H,
    content: impl Content<H::Surface>,
    publication: &mut Option<obs::Publication<H::Mapping>>,
) -> Outcome {
    host.report("За 30 с выберите активное окно игры: F8. Стоп: F9. Обе клавиши без модификаторов");
    let deadline = host.now() + TIMEOUT;
    let (target, initial) = loop {
        if let Some((received, selected)) = host.poll()?
            && received < deadline
        {
            host.check()?;
            break selected;
        }
        let now = host.now();
        if now >= deadline {
            host.check()?;
            return Err("Отказ: за 30 с не получено F8. Попробуйте в окне без рамки");
        }
        host.wait(TICK.min(deadline - now));
    };
    host.report(format_args!("Цель: {initial}"));
    let surface = host.create(initial)?;
    let mut content = content;
    let mut area = host.target_area(&target)?;
    content.mount(&surface, area.size)?;
    let mut loading_until = None;
    loop {
        host.poll()?;
        if host.target_area(&target)? != area {
            return Err(LOST);
        }
        let now = host.now();
        if loading_until.is_some_and(|deadline| now >= deadline) {
            host.check()?;
            return Err("Отказ: фильтр не загрузился за 2 с");
        }
        let ready = content.ready(&surface);
        host.check()?;
        if ready? {
            break;
        }
        let deadline = loading_until.get_or_insert_with(|| {
            host.report("Фильтр загружается (Pending), ожидаем до 2 с");
            now + Duration::from_secs(2)
        });
        host.wait(TICK.min(*deadline - now));
    }
    host.report("Фильтр подключён");
    let current = host.target_area(&target);
    host.check()?;
    if current? != area {
        return Err(LOST);
    }
    host.place(area)?;
    host.poll()?;
    ensure_order(host, &target, area, None)?;
    let started = host.now();
    let obs_started = host.obs_enabled().then(|| host.uptime_ms());
    let duration = Preset::Blur.duration();
    let deadline = started + duration;
    let mut next_order = started + ORDER_INTERVAL;
    host.report(format_args!(
        "Технический старт, таймер {} с. Видимость проверяет игрок",
        duration.as_secs()
    ));
    if let Some(obs_started) = obs_started {
        *publication = host.open_obs().and_then(|mapping| {
            obs::Publication::start(mapping, obs_started, || host.uptime_ms(), host.debug())
        });
        if publication.is_none() {
            host.report(obs::WARNING);
        }
    }
    loop {
        host.poll()?;
        let current = host.target_area(&target)?;
        if !host.visible(area) {
            return Err(HIDDEN);
        }
        if host.now() >= deadline {
            return host.check();
        }
        if current != area {
            host.check()?;
            host.place(current)
                .map_err(|_| "Прервано: не удалось переместить слой")?;
            area = current;
        }
        let now = host.now();
        if now >= next_order && now < deadline {
            ensure_order(host, &target, area, Some(deadline))?;
            next_order = now + ORDER_INTERVAL;
        }
        let elapsed = host.now() - started;
        if elapsed >= duration {
            return host.check();
        }
        if let Some(trial) = publication
            && let Some(message) = trial.update(|| host.uptime_ms())
        {
            host.report(message);
        }
        content
            .update(&surface, area.size, elapsed)
            .map_err(|_| "Прервано: не удалось обновить содержимое слоя")?;
        let remaining = deadline.min(next_order).saturating_sub(host.now());
        if !remaining.is_zero() {
            host.wait(TICK.min(remaining));
        }
    }
}
