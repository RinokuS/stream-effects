#![cfg_attr(not(any(windows, test)), allow(dead_code))]

use crate::{Error, Preset};
use std::time::Duration;

#[cfg(windows)]
mod blur;
#[cfg(test)]
mod tests;
#[cfg(windows)]
mod windows;

pub fn blur() -> Result<(), Error> {
    #[cfg(windows)]
    return windows::probe(blur::Blur::default()).map_err(Into::into);
    #[cfg(not(windows))]
    Err(UNSUPPORTED.into())
}

const UNSUPPORTED: &str = "Отказ: для размытия требуется Windows 11 x64";
const REMOVAL: &str = "Ошибка снятия слоя. Процесс завершается, проверьте экран";
type Outcome<T = ()> = Result<T, &'static str>;
type Size = (i32, i32);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Key {
    Stop,
    Select,
}

const STOP: &str = "Прервано: стоп оператора";

struct Selection {
    f8_down: bool,
}

impl Selection {
    fn new(f8_down: bool) -> Self {
        Self { f8_down }
    }

    fn pressed(&mut self, f8_down: bool, ctrl_alt: bool) -> bool {
        let was_down = std::mem::replace(&mut self.f8_down, f8_down);
        ctrl_alt && f8_down && !was_down
    }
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

trait Content<S> {
    fn mount(&mut self, surface: &S, size: Size) -> Outcome;
    fn update(&mut self, size: Size, elapsed: Duration) -> Outcome;
}

trait Host {
    type Target: Eq;
    type Surface;
    fn report(&mut self, line: &'static str) -> Outcome;
    fn reserve(&mut self, key: Key) -> Outcome;
    fn release(&mut self, key: Key) -> Outcome;
    fn has_layer(&self) -> bool;
    fn visible(&self, area: Area) -> bool;
    fn now(&self) -> Duration;
    fn wait(&mut self, timeout: Duration);
    fn poll(&mut self) -> Outcome<Option<(Self::Target, Area)>>;
    fn check(&self) -> Outcome;
    fn foreground(&self) -> Option<(Self::Target, Area)>;
    fn create(&mut self, area: Area) -> Outcome<Self::Surface>;
    fn place(&mut self, area: Area) -> Outcome;
    fn remove(&mut self) -> bool;
}

const TICK: Duration = Duration::from_millis(16);
const TIMEOUT: Duration = Duration::from_secs(30);
const LOST: &str = "Прервано: окно игры недоступно или потеряло фокус";
const INVALID: &str = "Отказ: выберите видимое окно игры";
const HIDDEN: &str = "Прервано: не удалось проверить видимость и границы слоя";

fn run<H: Host>(host: &mut H, content: impl Content<H::Surface>) -> Outcome {
    if host.has_layer() {
        return Err("Отказ: слой уже существует");
    }
    let mut started = false;
    host.reserve(Key::Stop)?;
    let result = host.reserve(Key::Select).and_then(|_| {
        let result = present(host, content, &mut started);
        let removed = !host.has_layer() || host.remove();
        let released = host.release(Key::Select);
        if !removed {
            return Err(REMOVAL);
        }
        released.and(result)
    });
    let result = result.and(host.release(Key::Stop));
    // Запись в перенаправленный stdout может ждать читателя неограниченно долго.
    if started && !host.has_layer() {
        result.and(host.report(
            "Технический старт состоялся (сообщение после снятия). Видимость проверяет игрок",
        ))?;
    } else {
        result?;
    }
    host.report("Завершено: прошло 10 с, слой снят")
}

fn present<H: Host>(
    host: &mut H,
    content: impl Content<H::Surface>,
    confirmed: &mut bool,
) -> Outcome {
    host.report("За 30 с выберите активное окно игры: удерживайте Ctrl+Alt+F8 полсекунды. Стоп: Ctrl+Alt+F9")?;
    let deadline = host.now() + TIMEOUT;
    let (target, initial) = loop {
        let selected = host.poll()?;
        let now = host.now();
        if now >= deadline {
            host.check()?;
            return Err(
                "Отказ: за 30 с не получено Ctrl+Alt+F8. Попробуйте удержать сочетание в окне без рамки",
            );
        }
        if let Some(selected) = selected {
            break selected;
        }
        host.wait(TICK.min(deadline - now));
    };
    let current_area = |host: &H| {
        host.foreground()
            .filter(|(id, _)| id == &target)
            .map(|(_, area)| area)
            .ok_or(LOST)
    };
    let surface = host.create(initial)?;
    let mut content = content;
    let mut area = current_area(host)?;
    content.mount(&surface, area.size)?;
    host.poll()?;
    if current_area(host)? != area {
        return Err(LOST);
    }
    host.check()?;
    host.place(area)?;
    host.poll()?;
    if current_area(host)? != area || !host.visible(area) {
        return Err(HIDDEN);
    }
    let started = host.now();
    *confirmed = true;
    let duration = Preset::Blur.duration();
    loop {
        host.poll()?;
        let current = current_area(host)?;
        if !host.visible(area) {
            return Err(HIDDEN);
        }
        let elapsed = host.now() - started;
        if elapsed >= duration {
            return host.check();
        }
        if current != area {
            host.check()?;
            host.place(current)
                .map_err(|_| "Прервано: не удалось переместить слой")?;
            area = current;
        }
        content
            .update(area.size, elapsed)
            .map_err(|_| "Прервано: не удалось обновить содержимое слоя")?;
        host.wait(TICK.min(duration - elapsed));
    }
}
