use super::{
    Area, Content, Diagnostics, Error, Focus, Host, INVALID, Key, LOST, Outcome, STOP, Screen,
    Selection, TimedSelection, UNSUPPORTED, executable_name, obs, run, with_diagnostics,
};
use std::cell::Cell;
use std::mem::size_of;
use std::sync::mpsc::SyncSender;
use std::time::Duration;
use windows::System::DispatcherQueueController;
use windows::UI::Composition::{Compositor, Desktop::DesktopWindowTarget};
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::{
    Foundation::{
        COLORREF, ERROR_SUCCESS, GetLastError, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, POINT,
        RECT, SetLastError, WPARAM,
    },
    Graphics::{
        Dwm::*,
        Gdi::{
            ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
        },
    },
    System::{
        Console::GetConsoleWindow,
        LibraryLoader::{
            GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
        },
        SystemInformation::{GetTickCount64, OSVERSIONINFOEXW},
        Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
        WinRT::{Composition::ICompositorDesktopInterop, *},
    },
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook},
        HiDpi::*,
        Input::KeyboardAndMouse::*,
        WindowsAndMessaging::*,
    },
};
use windows::core::{HRESULT, Interface, Owned, PCWSTR, PWSTR, Type, s, w};
use windows_future::AsyncStatus;

const CLASS: PCWSTR = w!("StreamEffectsOverlay");
const WINDOW_ERROR: &str = "Отказ: не удалось подготовить или разместить слой";

pub(super) struct Surface {
    window: HWND,
    pub diagnostics: Diagnostics,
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

pub(super) struct Options {
    pub debug: bool,
    pub obs: bool,
}

pub(super) fn probe(content: impl Content<Surface>, options: Options) -> Result<(), Error> {
    if !supported() {
        return Err(UNSUPPORTED.into());
    }
    // Новые точки входа отсутствуют в ранних Windows 10, где должны работать demo и репетиция.
    type SetDpi = unsafe extern "system" fn(DPI_AWARENESS_CONTEXT) -> DPI_AWARENESS_CONTEXT;
    // SAFETY: user32 уже импортирован процессом. Имя и ABI соответствуют winuser.h.
    let set_dpi: SetDpi = unsafe {
        let user = GetModuleHandleW(w!("user32.dll")).map_err(|_| UNSUPPORTED)?;
        std::mem::transmute(
            GetProcAddress(user, s!("SetThreadDpiAwarenessContext")).ok_or(UNSUPPORTED)?,
        )
    };
    // SAFETY: фиксированное имя из System32, владеем ссылкой до завершения WinRT.
    let core = unsafe {
        Owned::new(
            LoadLibraryExW(w!("CoreMessaging.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                .map_err(|_| UNSUPPORTED)?,
        )
    };
    // SAFETY: один оконный поток STA, все объекты WinRT освобождаются до RoUninitialize.
    unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.map_err(|_| WINDOW_ERROR)?;
    // SAFETY: меняем контекст только текущего потока до создания окон.
    let previous = unsafe { set_dpi(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    // DPI_AWARENESS_CONTEXT_UNAWARE (-1) допустим, ошибку обозначает только NULL.
    let result = if previous.0.is_null() {
        Err("Отказ: недоступны физические координаты окна".into())
    } else {
        let result = with_diagnostics(std::io::stderr(), |diagnostics| {
            session(&core, content, options, diagnostics)
        });
        // SAFETY: возвращаем полученный на этом потоке контекст после снятия окон.
        unsafe { set_dpi(previous) };
        result
    };
    // SAFETY: парный вызов после успешного RoInitialize на том же потоке.
    unsafe { RoUninitialize() };
    result
}

fn session(
    core: &Owned<HMODULE>,
    content: impl Content<Surface>,
    options: Options,
    diagnostics: Diagnostics,
) -> Outcome {
    type CreateQueue =
        unsafe extern "system" fn(DispatcherQueueOptions, *mut *mut std::ffi::c_void) -> HRESULT;
    let queue_options = DispatcherQueueOptions {
        dwSize: size_of::<DispatcherQueueOptions>() as u32,
        threadType: DQTYPE_THREAD_CURRENT,
        apartmentType: DQTAT_COM_NONE,
    };
    // SAFETY: ABI из dispatcherqueue.h, буфер указателя жив до возврата; успешный вызов передаёт ссылку WinRT.
    let queue: DispatcherQueueController = unsafe {
        let create: CreateQueue = std::mem::transmute(
            GetProcAddress(**core, s!("CreateDispatcherQueueController")).ok_or(UNSUPPORTED)?,
        );
        let mut raw = std::ptr::null_mut();
        create(queue_options, &mut raw)
            .and_then(|| Type::from_abi(raw))
            .map_err(|_| WINDOW_ERROR)?
    };
    let result = trial(content, options, diagnostics);
    let closed = shutdown(&queue).map_err(|_| "Ошибка завершения очереди Windows");
    result.and(closed)
}

fn shutdown(queue: &DispatcherQueueController) -> windows::core::Result<()> {
    let action = queue.ShutdownQueueAsync()?;
    let mut msg = MSG::default();
    while action.Status()? == AsyncStatus::Started {
        // SAFETY: обслуживаем очередь создавшего её потока до завершения операции WinRT.
        unsafe {
            if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            } else {
                MsgWaitForMultipleObjectsEx(None, 16, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
    }
    action.GetResults()
}

thread_local! {
    static FOCUS: Cell<Focus<HWND>> = const { Cell::new(Focus::Waiting) };
}

unsafe extern "system" fn focus_changed(
    _: HWINEVENTHOOK,
    _: u32,
    window: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    FOCUS.set(FOCUS.get().changed(window));
}

fn trial(content: impl Content<Surface>, options: Options, diagnostics: Diagnostics) -> Outcome {
    FOCUS.set(Focus::Waiting);
    // SAFETY: OUTOFCONTEXT доставляет события в наш поток; Owned снимает подписку там же.
    let hook = unsafe {
        Owned::new(SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(focus_changed),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        ))
    };
    if hook.is_invalid() {
        return Err("Отказ: недоступно наблюдение за фокусом игры");
    }
    let mut desktop = Desktop::new(options, diagnostics)?;
    // SAFETY: читаем только число активных мониторов рабочего стола.
    let count = unsafe { GetSystemMetrics(SM_CMONITORS) };
    desktop.report(format_args!("Экранов: {count}"));
    if desktop.debug() {
        desktop.report("Поверх размытия слева сверху ожидается малиновая метка 32×32 пикселя");
    }
    let result = run(&mut desktop, content);
    // SAFETY: служебное окно создано на этом потоке, регистрация клавиш завершена.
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

fn snapshot() -> Target {
    let mut pid = 0;
    // SAFETY: заимствованный HWND и локальный PID относятся к одному запросу выбора.
    unsafe {
        let window = GetForegroundWindow();
        let thread = GetWindowThreadProcessId(window, Some(&mut pid));
        Target(window, pid, thread)
    }
}

fn application(pid: u32) -> Option<String> {
    let mut buffer = vec![0u16; 32768];
    let mut length = buffer.len() as u32;
    // SAFETY: владеем дескриптором до конца запроса; длина буфера задана в единицах UTF-16.
    unsafe {
        let process = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        QueryFullProcessImageNameW(
            *process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
        .ok()?;
    }
    executable_name(&String::from_utf16(&buffer[..length as usize]).ok()?)
}

fn candidate(target: Target) -> Option<(Target, Area)> {
    let Target(window, pid, thread) = target;
    let mut class = [0; 256];
    // SAFETY: системные HWND заимствованы только для запросов; класс пишется в локальный буфер.
    unsafe {
        if window.is_invalid()
            || window == GetDesktopWindow()
            || window == GetShellWindow()
            || window == GetConsoleWindow()
        {
            return None;
        }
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
        Some((target, client(window)?))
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
            WS_EX_NOREDIRECTIONBITMAP
                | WS_EX_TOPMOST
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_NOACTIVATE
                | WS_EX_TOOLWINDOW,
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

fn surface(window: HWND, diagnostics: Diagnostics) -> windows::core::Result<Surface> {
    let compositor = Compositor::new()?;
    let interop: ICompositorDesktopInterop = compositor.cast()?;
    // SAFETY: скрытое окно и композитор принадлежат текущему потоку.
    let target = unsafe {
        SetLayeredWindowAttributes(window, COLORREF(0), 255, LWA_ALPHA).inspect_err(|e| {
            diagnostics.report_hresult("SetLayeredWindowAttributes", e.code().0)
        })?;
        interop
            .CreateDesktopWindowTarget(window, true)
            .inspect_err(|e| diagnostics.report_hresult("CreateDesktopWindowTarget", e.code().0))?
    };
    Ok(Surface {
        window,
        diagnostics,
        compositor,
        target,
    })
}

fn place(window: HWND, area: Area, diagnostics: &Diagnostics) -> Outcome {
    // SAFETY: изменяем только своё окно на создавшем его потоке, без активации.
    unsafe {
        SetWindowPos(
            window,
            None,
            area.x,
            area.y,
            area.size.0,
            area.size.1,
            SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOZORDER,
        )
        .inspect_err(|e| diagnostics.report_hresult("SetWindowPos", e.code().0))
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
    selection: Selection,
    options: Options,
    diagnostics: Diagnostics,
    screen: Option<Screen>,
}

fn down(key: VIRTUAL_KEY) -> bool {
    // SAFETY: читаем только старший бит состояния фиксированной виртуальной клавиши.
    unsafe { GetAsyncKeyState(key.0.into()) < 0 }
}

fn modified() -> bool {
    down(VK_CONTROL) || down(VK_MENU) || down(VK_SHIFT) || down(VK_LWIN) || down(VK_RWIN)
}

fn screen(window: HWND) -> Screen {
    type GetDpi = unsafe extern "system" fn(HWND) -> u32;
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: окно слоя существует, размер MONITORINFO указан; ABI из winuser.h, user32 загружена.
    unsafe {
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONULL);
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let rect = info.rcMonitor;
        let area = Area::from_corners(rect.left, rect.top, rect.right, rect.bottom)?;
        let user = GetModuleHandleW(w!("user32.dll")).ok()?;
        let dpi: GetDpi = std::mem::transmute(GetProcAddress(user, s!("GetDpiForWindow"))?);
        let dpi = dpi(window);
        (dpi != 0).then_some((area, info.dwFlags & MONITORINFOF_PRIMARY != 0, dpi))
    }
}

impl Desktop {
    fn new(options: Options, diagnostics: Diagnostics) -> Outcome<Self> {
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
                selection: Selection::new(down(VK_F8)),
                options,
                diagnostics,
                screen: None,
            })
        }
    }

    fn select_foreground(&self, source: &str) -> Outcome<TimedSelection<Target>> {
        let received = self.now();
        let target = snapshot();
        FOCUS.set(Focus::Watching(target.0));
        self.report_selection(source, self.debug(), || application(target.1));
        self.check()?;
        Ok((received, candidate(target).ok_or(INVALID)?))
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
    type Mapping = obs::Mapping;

    fn obs_enabled(&self) -> bool {
        self.options.obs
    }

    fn open_obs(&self) -> Option<Self::Mapping> {
        obs::Mapping::open()
    }

    fn uptime_ms(&self) -> u64 {
        // SAFETY: чтение времени с запуска ОС без передачи указателей.
        unsafe { GetTickCount64() }
    }

    fn output(&self) -> &SyncSender<String> {
        &self.diagnostics.output
    }

    fn reserve(&mut self, key: Key) -> Outcome {
        let (window, vk) = self.binding(key);
        // SAFETY: регистрируем только для своего служебного окна или текущего потока.
        unsafe {
            RegisterHotKey(window, vk.0.into(), MOD_NOREPEAT, vk.0.into())
                .map_err(|_| "Отказ: клавиша занята или уже запущена проба")
        }
    }

    fn release(&mut self, key: Key) -> Outcome {
        let (window, vk) = self.binding(key);
        // SAFETY: те же окно, поток и идентификатор, что при регистрации.
        unsafe {
            UnregisterHotKey(window, vk.0.into()).map_err(|_| "Ошибка освобождения клавиши")
        }
    }

    fn check(&self) -> Outcome {
        let mut msg = MSG::default();
        // SAFETY: отдельное служебное окно позволяет забрать стоп даже из-за потока повторов F8.
        unsafe {
            if PeekMessageW(&mut msg, Some(self.stop), WM_HOTKEY, WM_HOTKEY, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return Err(STOP);
                }
                return Err(self.stop("сообщение"));
            }
            if down(VK_F9) && !modified() {
                return Err(self.stop("опрос"));
            }
            if !IsWindow(Some(self.stop)).as_bool() {
                return Err("Прервано: недоступен аварийный стоп");
            }
        }
        if FOCUS.get() == Focus::Lost {
            return Err(LOST);
        }
        Ok(())
    }

    fn poll(&mut self) -> Outcome<Option<TimedSelection<Target>>> {
        self.check()?;
        let mut msg = MSG::default();
        let mut selected = None;
        // SAFETY: читаем свою очередь в локальный MSG, передаём полученные сообщения без изменения.
        unsafe {
            for _ in 0..32 {
                if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    break;
                }
                match msg.message {
                    WM_QUIT => return Err(STOP),
                    WM_HOTKEY if msg.hwnd == self.stop => return Err(self.stop("сообщение")),
                    WM_HOTKEY if msg.wParam.0 == usize::from(VK_F8.0) => {
                        if FOCUS.get() == Focus::Waiting {
                            selected = Some(self.select_foreground("сообщение")?);
                        }
                    }
                    _ => {
                        DispatchMessageW(&msg);
                    }
                }
            }
        }
        // В полноэкранной игре WM_HOTKEY может не дойти до очереди пробы.
        if FOCUS.get() == Focus::Waiting && self.selection.pressed(down(VK_F8), modified()) {
            selected = Some(self.select_foreground("опрос")?);
        }
        self.check()?;
        Ok(selected)
    }

    fn now(&self) -> Duration {
        self.diagnostics.clock.elapsed()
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
        candidate(snapshot())
    }

    fn has_layer(&self) -> bool {
        self.layer.is_some()
    }

    fn create(&mut self, area: Area) -> Outcome<Surface> {
        let window = create_window(self.instance, area)?;
        self.layer = Some(window);
        surface(window, self.diagnostics.clone()).map_err(|_| WINDOW_ERROR)
    }

    fn place(&mut self, area: Area) -> Outcome {
        let window = self.layer.ok_or(WINDOW_ERROR)?;
        place(window, area, &self.diagnostics)?;
        let screen = screen(window);
        let previous = self.screen.replace(screen);
        self.report_placement(area, screen, previous);
        Ok(())
    }

    fn visible(&self, area: Area) -> bool {
        self.layer.and_then(client) == Some(area)
    }

    fn debug(&self) -> bool {
        self.options.debug
    }

    fn topmost(&self, target: &Self::Target) -> (Option<bool>, Option<bool>) {
        // SAFETY: читаем только стили заимствованных HWND; ноль без ошибки — допустимый стиль.
        let read = |window| unsafe {
            SetLastError(ERROR_SUCCESS);
            let style = GetWindowLongW(window, GWL_EXSTYLE) as u32;
            (style != 0 || GetLastError() == ERROR_SUCCESS).then_some(style & WS_EX_TOPMOST.0 != 0)
        };
        (self.layer.and_then(read), read(target.0))
    }

    fn above(&mut self, target: &Target) -> Option<bool> {
        let layer = self.layer?;
        // SAFETY: HWND заимствованы только для сравнения и запроса следующего окна.
        unsafe {
            let mut window = GetTopWindow(None).ok()?;
            // При изменении порядка GetWindow может вернуть уже пройденное окно.
            for _ in 0..1024 {
                if window == layer || window == target.0 {
                    return Some(window == layer);
                }
                window = GetWindow(window, GW_HWNDNEXT).ok()?;
            }
        }
        None
    }

    fn raise(&mut self) -> bool {
        let Some(window) = self.layer else {
            return false;
        };
        // SAFETY: меняем только порядок собственного окна на создавшем его потоке.
        unsafe {
            SetWindowPos(
                window,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            )
        }
        .inspect_err(|e| self.diagnostics.report_hresult("SetWindowPos", e.code().0))
        .is_ok()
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
