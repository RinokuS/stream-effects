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
    fn poll(&mut self) -> Outcome<bool>;
    fn foreground(&self) -> Option<(Self::Target, Area)>;
    fn create(&mut self, area: Area) -> Outcome<Self::Surface>;
    fn place(&mut self, area: Area) -> Outcome;
    fn remove(&mut self) -> bool;
}

const TICK: Duration = Duration::from_millis(16);
const TIMEOUT: Duration = Duration::from_secs(30);
const LOST: &str = "Прервано: окно игры недоступно или потеряло фокус";
const HIDDEN: &str = "Прервано: не удалось проверить видимость и границы слоя";

fn run<H: Host>(host: &mut H, content: impl Content<H::Surface>) -> Outcome {
    if host.has_layer() {
        return Err("Отказ: слой уже существует");
    }
    host.reserve(Key::Stop)?;
    let result = host.reserve(Key::Select).and_then(|_| {
        let result = present(host, content);
        let removed = !host.has_layer() || host.remove();
        let released = host.release(Key::Select);
        if !removed {
            return Err(REMOVAL);
        }
        released.and(result)
    });
    let released = host.release(Key::Stop);
    result.and(released)?;
    host.report("Завершено: прошло 10 с, слой снят")
}

fn present<H: Host>(host: &mut H, content: impl Content<H::Surface>) -> Outcome {
    host.report("За 30 с выберите активное окно игры: Ctrl+Alt+F8. Стоп: Ctrl+Alt+F9")?;
    let deadline = host.now() + TIMEOUT;
    loop {
        let selected = host.poll()?;
        let now = host.now();
        if now >= deadline {
            return Err("Отказ: время выбора игры истекло");
        }
        if selected {
            break;
        }
        host.wait(TICK.min(deadline - now));
    }

    let (target, initial) = host
        .foreground()
        .ok_or("Отказ: выберите видимое окно игры")?;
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
    host.place(area)?;
    host.poll()?;
    if current_area(host)? != area || !host.visible(area) {
        return Err(HIDDEN);
    }
    let started = host.now();
    host.report("Технический старт: размытие на 10 с. Видимость проверяет игрок")?;
    let duration = Preset::Blur.duration();
    loop {
        host.poll()?;
        let current = current_area(host)?;
        if !host.visible(area) {
            return Err(HIDDEN);
        }
        let elapsed = host.now() - started;
        if elapsed >= duration {
            return Ok(());
        }
        if current != area {
            host.place(current)?;
            area = current;
        }
        content.update(area.size, elapsed)?;
        host.wait(TICK.min(duration - elapsed));
    }
}
