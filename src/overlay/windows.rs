use super::{Area, Content, Host, Key, Outcome, STOP, UNSUPPORTED, run};
use std::io::Write;
use std::mem::size_of;
use std::time::Duration;
use windows::UI::Composition::{Compositor, Desktop::DesktopWindowTarget};
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::{
    Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::{Dwm::*, Gdi::ClientToScreen},
    System::{
        Console::GetConsoleWindow,
        LibraryLoader::GetModuleHandleW,
        SystemInformation::OSVERSIONINFOEXW,
        WinRT::{Composition::ICompositorDesktopInterop, *},
    },
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows::core::{Interface, PCWSTR, w};

const CLASS: PCWSTR = w!("StreamEffectsOverlay");
const WINDOW_ERROR: &str = "Отказ: не удалось подготовить или разместить слой";

pub(super) struct Surface {
    window: HWND,
    pub target: DesktopWindowTarget,
    pub compositor: Compositor,
}

impl Surface {
    pub fn enable_backdrop(&self) -> windows::core::Result<()> {
        let enabled = 1i32;
        // SAFETY: скрытое окно живёт дольше поверхности; BOOL передан с точным размером.
        unsafe {
            DwmSetWindowAttribute(
                self.window,
                DWMWA_USE_HOSTBACKDROPBRUSH,
                (&raw const enabled).cast(),
                size_of::<i32>() as u32,
            )
        }
    }
}

fn supported() -> bool {
    let mut version = OSVERSIONINFOEXW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOEXW>() as u32,
        ..Default::default()
    };
    // SAFETY: RtlGetVersion принимает расширенную структуру с указанным размером.
    unsafe {
        cfg!(target_arch = "x86_64")
            && RtlGetVersion((&raw mut version).cast()).is_ok()
            && version.wProductType == 1 // VER_NT_WORKSTATION
            && version.dwBuildNumber >= 22000
    }
}

pub(super) fn probe(content: impl Content<Surface>) -> Outcome {
    if !supported() {
        return Err(UNSUPPORTED);
    }
    // SAFETY: один оконный поток STA, все объекты WinRT освобождаются до RoUninitialize.
    unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.map_err(|_| WINDOW_ERROR)?;
    // SAFETY: меняем контекст только текущего потока до создания окон.
    let previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    // DPI_AWARENESS_CONTEXT_UNAWARE (-1) допустим, ошибку обозначает только NULL.
    let result = if previous.0.is_null() {
        Err("Отказ: недоступны физические координаты окна")
    } else {
        let result = session(content);
        // SAFETY: возвращаем полученный на этом потоке контекст после снятия окон.
        unsafe { SetThreadDpiAwarenessContext(previous) };
        result
    };
    // SAFETY: парный вызов после успешного RoInitialize на том же потоке.
    unsafe { RoUninitialize() };
    result
}

fn session(content: impl Content<Surface>) -> Outcome {
    // SAFETY: текущий поток уже инициализирован как STA; контроллер живёт дольше поверхности.
    let _queue = unsafe {
        CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_NONE,
        })
    }
    .map_err(|_| WINDOW_ERROR)?;
    let mut desktop = Desktop::new()?;
    let result = run(&mut desktop, content);
    // SAFETY: служебное окно создано на этом потоке, регистрация сочетаний завершена.
    let closed = unsafe { DestroyWindow(desktop.stop) }.map_err(|_| WINDOW_ERROR);
    result.and(closed)
}

fn client(window: HWND) -> Option<Area> {
    let mut rect = RECT::default();
    let mut origin = POINT::default();
    let mut cloaked = 0u32;
    // SAFETY: запросы проверяют HWND; буферы RECT, POINT и DWORD живут до возврата.
    unsafe {
        if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
            return None;
        }
        DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
        .ok()?;
        if cloaked != 0 {
            return None;
        }
        GetClientRect(window, &mut rect).ok()?;
        let mut end = POINT {
            x: rect.right,
            y: rect.bottom,
        };
        if !ClientToScreen(window, &mut origin).as_bool()
            || !ClientToScreen(window, &mut end).as_bool()
        {
            return None;
        }
        Area::from_corners(origin.x, origin.y, end.x, end.y)
    }
}

#[derive(PartialEq, Eq)]
struct Target(HWND, u32, u32);

fn foreground() -> Option<(Target, Area)> {
    let mut pid = 0;
    let mut class = [0; 256];
    // SAFETY: системные HWND заимствованы только для запросов; PID и класс пишутся в локальные буферы.
    unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid()
            || window == GetDesktopWindow()
            || window == GetShellWindow()
            || window == GetConsoleWindow()
        {
            return None;
        }
        let thread = GetWindowThreadProcessId(window, Some(&mut pid));
        if thread == 0 || pid == 0 || pid == std::process::id() {
            return None;
        }
        let n = GetClassNameW(window, &mut class) as usize;
        if n == 0
            || [
                "Shell_TrayWnd",
                "Shell_SecondaryTrayWnd",
                "Progman",
                "WorkerW",
            ]
            .iter()
            .any(|name| class[..n].iter().copied().eq(name.encode_utf16()))
        {
            return None;
        }
        Some((Target(window, pid, thread), client(window)?))
    }
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: передаём сообщение Windows без изменения параметров и ABI.
    unsafe { DefWindowProcW(window, message, w, l) }
}

fn register_class() -> Outcome<HINSTANCE> {
    // SAFETY: модуль процесса и строка класса остаются действительными до выхода.
    unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None).map_err(|_| WINDOW_ERROR)?.0);
        let class = WNDCLASSW {
            hInstance: instance,
            lpszClassName: CLASS,
            lpfnWndProc: Some(window_proc),
            ..Default::default()
        };
        (RegisterClassW(&class) != 0)
            .then_some(instance)
            .ok_or(WINDOW_ERROR)
    }
}

fn create_window(instance: HINSTANCE, area: Area) -> Outcome<HWND> {
    // SAFETY: класс зарегистрирован в этом модуле, пользовательских указателей нет.
    unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            CLASS,
            None,
            WS_POPUP,
            area.x,
            area.y,
            area.size.0,
            area.size.1,
            None,
            None,
            Some(instance),
            None,
        )
        .map_err(|_| WINDOW_ERROR)
    }
}

fn surface(window: HWND) -> windows::core::Result<Surface> {
    let compositor = Compositor::new()?;
    let interop: ICompositorDesktopInterop = compositor.cast()?;
    // SAFETY: скрытое окно и композитор принадлежат текущему потоку.
    let target = unsafe {
        SetLayeredWindowAttributes(window, COLORREF(0), 255, LWA_ALPHA)?;
        interop.CreateDesktopWindowTarget(window, true)?
    };
    Ok(Surface {
        window,
        compositor,
        target,
    })
}

fn place(window: HWND, area: Area) -> Outcome {
    // SAFETY: изменяем только своё окно на создавшем его потоке, без активации.
    unsafe {
        SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            area.x,
            area.y,
            area.size.0,
            area.size.1,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
        .map_err(|_| WINDOW_ERROR)?;
    }
    (client(window) == Some(area))
        .then_some(())
        .ok_or(WINDOW_ERROR)
}

struct Desktop {
    instance: HINSTANCE,
    stop: HWND,
    layer: Option<HWND>,
    clock: std::time::Instant,
}

impl Desktop {
    fn new() -> Outcome<Self> {
        // SAFETY: класс принадлежит процессу, служебное окно не имеет видимой поверхности.
        unsafe {
            let instance = register_class()?;
            let stop = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS,
                None,
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(instance),
                None,
            )
            .map_err(|_| WINDOW_ERROR)?;
            Ok(Self {
                instance,
                stop,
                layer: None,
                clock: std::time::Instant::now(),
            })
        }
    }

    fn binding(&self, key: Key) -> (Option<HWND>, VIRTUAL_KEY) {
        match key {
            Key::Stop => (Some(self.stop), VK_F9),
            Key::Select => (None, VK_F8),
        }
    }
}

impl Host for Desktop {
    type Surface = Surface;
    type Target = Target;

    fn report(&mut self, line: &'static str) -> Outcome {
        writeln!(std::io::stdout().lock(), "{line}")
            .map_err(|_| "Прервано: недоступен вывод сообщений")
    }

    fn reserve(&mut self, key: Key) -> Outcome {
        let (window, vk) = self.binding(key);
        // SAFETY: регистрируем только для своего служебного окна или текущего потока.
        unsafe {
            RegisterHotKey(
                window,
                vk.0.into(),
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                vk.0.into(),
            )
            .map_err(|_| "Отказ: сочетание занято или уже запущена проба")
        }
    }

    fn release(&mut self, key: Key) -> Outcome {
        let (window, vk) = self.binding(key);
        // SAFETY: те же окно, поток и идентификатор, что при регистрации.
        unsafe {
            UnregisterHotKey(window, vk.0.into()).map_err(|_| "Ошибка освобождения сочетания")
        }
    }

    fn poll(&mut self) -> Outcome<bool> {
        let mut msg = MSG::default();
        let mut select = false;
        // SAFETY: читаем свою очередь в локальный MSG, передаём полученные сообщения без изменения.
        unsafe {
            // Отдельное окно позволяет забрать стоп даже из-за потока повторов F8.
            if PeekMessageW(&mut msg, Some(self.stop), WM_HOTKEY, WM_HOTKEY, PM_REMOVE).as_bool() {
                return Err(STOP);
            }
            for _ in 0..32 {
                if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    break;
                }
                match msg.message {
                    WM_QUIT => return Err(STOP),
                    WM_HOTKEY if msg.hwnd == self.stop => return Err(STOP),
                    WM_HOTKEY if msg.wParam.0 == usize::from(VK_F8.0) => select = true,
                    _ => {
                        DispatchMessageW(&msg);
                    }
                }
            }
            if !IsWindow(Some(self.stop)).as_bool() {
                return Err("Прервано: недоступен аварийный стоп");
            }
        }
        Ok(select)
    }

    fn now(&self) -> Duration {
        self.clock.elapsed()
    }

    fn wait(&mut self, timeout: Duration) {
        // SAFETY: без внешних дескрипторов, ограниченное ожидание сообщений своего потока.
        unsafe {
            MsgWaitForMultipleObjectsEx(
                None,
                timeout.as_millis() as u32,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            );
        }
    }

    fn foreground(&self) -> Option<(Target, Area)> {
        foreground()
    }

    fn has_layer(&self) -> bool {
        self.layer.is_some()
    }

    fn create(&mut self, area: Area) -> Outcome<Surface> {
        let window = create_window(self.instance, area)?;
        self.layer = Some(window);
        surface(window).map_err(|_| WINDOW_ERROR)
    }

    fn place(&mut self, area: Area) -> Outcome {
        place(self.layer.ok_or(WINDOW_ERROR)?, area)
    }

    fn visible(&self, area: Area) -> bool {
        self.layer.and_then(client) == Some(area)
    }

    fn remove(&mut self) -> bool {
        let Some(window) = self.layer else {
            return false;
        };
        // SAFETY: единственное уничтожение своего окна на создавшем потоке после освобождения поверхности.
        unsafe {
            let destroyed = DestroyWindow(window);
            if IsWindow(Some(window)).as_bool() || destroyed.is_err() {
                return false;
            }
        }
        self.layer = None;
        true
    }
}
