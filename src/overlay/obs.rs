use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
#[cfg(windows)]
use windows::Win32::System::Memory::{
    FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile,
};
#[cfg(windows)]
use windows::core::{Owned, w};

pub(super) const WARNING: &str = "OBS: показ не подтверждён, зрители могли не увидеть эффект";
const RESPONSE_MS: u64 = 250;
const LEASE_MS: u64 = 500;

// Смещения фиксированы в contracts/obs.md. Первый и последний счётчики пишет OBS.
#[derive(Default)]
#[repr(C)]
pub(super) struct Signal {
    pub ready: AtomicU64,
    pub command: AtomicU64,
    pub heartbeat: AtomicU64,
    pub ack: AtomicU64,
}

impl Signal {
    fn ready_at(&self, clock: impl FnOnce() -> u64) -> Option<u64> {
        let ready = self.ready.load(SeqCst);
        let now = clock();
        (ready != 0 && now.checked_sub(ready)? <= RESPONSE_MS).then_some(now)
    }
}

#[cfg(windows)]
pub(super) struct Mapping(MEMORY_MAPPED_VIEW_ADDRESS);

#[cfg(windows)]
impl Mapping {
    pub fn open() -> Option<Self> {
        // SAFETY: только существующая область, дескриптор закрывает Owned даже при отказе
        // MapViewOfFile. Успешное отображение сохраняет свою ссылку на область.
        unsafe {
            let handle = Owned::new(
                OpenFileMappingW(FILE_MAP_WRITE.0, false, w!("Local\\StreamEffects.OBS.v1"))
                    .ok()?,
            );
            let view = MapViewOfFile(*handle, FILE_MAP_WRITE, 0, 0, size_of::<Signal>());
            (!view.Value.is_null()).then(|| Self(view))
        }
    }
}

#[cfg(windows)]
impl Deref for Mapping {
    type Target = Signal;

    fn deref(&self) -> &Signal {
        // SAFETY: отображено size_of::<Signal>() байт с выравниванием страницы до Drop;
        // допустимы все битовые значения, обращение только через атомарные поля.
        unsafe { &*self.0.Value.cast::<Signal>() }
    }
}

#[cfg(windows)]
impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: единственный владелец непустого отображения, ссылок больше нет.
        unsafe {
            let _ = UnmapViewOfFile(self.0);
        }
    }
}

pub(super) struct Publication<M> {
    signal: M,
    command: u64,
    confirmed: bool,
}

impl<M: Deref<Target = Signal>> Publication<M> {
    pub fn start(
        signal: M,
        started: u64,
        clock: impl FnOnce() -> u64,
        debug: bool,
    ) -> Option<Self> {
        let now = signal.ready_at(clock)?;
        if started == 0 || now.checked_sub(started)? > RESPONSE_MS {
            return None;
        }
        let command = started.checked_mul(4)? + if debug { 2 } else { 1 };
        let previous = signal.command.load(SeqCst);
        if previous != 0 {
            // Сначала убрать след аварии, чтобы новый пульс не оживил прежнюю команду.
            if now.saturating_sub(signal.heartbeat.load(SeqCst)) < LEASE_MS {
                return None;
            }
            signal
                .command
                .compare_exchange(previous, 0, SeqCst, SeqCst)
                .ok()?;
        }
        signal.heartbeat.store(now, SeqCst);
        signal.command.store(command, SeqCst);
        Some(Self {
            signal,
            command,
            confirmed: false,
        })
    }

    pub fn update(&mut self, clock: impl FnOnce() -> u64) -> Option<&'static str> {
        if self.command == 0 {
            return None;
        }
        let Some(now) = self.signal.ready_at(clock) else {
            return self.fail();
        };
        let age = now.saturating_sub(self.command / 4);
        // GetTickCount64 может достичь срока на один системный такт раньше Instant.
        if u128::from(age) >= super::Preset::Blur.duration().as_millis() {
            return self.stop();
        }
        let gap = now.saturating_sub(self.signal.heartbeat.load(SeqCst));
        let acknowledged = self.signal.ack.load(SeqCst) == self.command;
        if self.signal.command.load(SeqCst) != self.command
            || gap >= LEASE_MS
            || (!acknowledged && (self.confirmed || age >= RESPONSE_MS))
        {
            return self.fail();
        }
        if gap >= 100 {
            self.signal.heartbeat.store(now, SeqCst);
        }
        if acknowledged && !self.confirmed {
            self.confirmed = true;
            return Some("OBS: обработчик подтвердил эффект. Видимость проверьте в OBS");
        }
        None
    }

    fn fail(&mut self) -> Option<&'static str> {
        self.stop();
        Some(WARNING)
    }

    pub fn stop(&mut self) -> Option<&'static str> {
        let command = std::mem::take(&mut self.command);
        if command == 0 {
            return None;
        }
        let _ = self
            .signal
            .command
            .compare_exchange(command, 0, SeqCst, SeqCst);
        (!self.confirmed && self.signal.ack.load(SeqCst) != command).then_some(WARNING)
    }
}
