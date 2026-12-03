use std::io::BufWriter;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex as StdMutex;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

static GLOBAL_DESKTOP_ACTIVE: AtomicBool = AtomicBool::new(false);
static GLOBAL_ESC_ABORTED: AtomicBool = AtomicBool::new(false);
static GLOBAL_SYNTHETIC_INPUT_DEPTH: AtomicUsize = AtomicUsize::new(0);
static GLOBAL_ESC_TX: OnceLock<std::sync::mpsc::SyncSender<()>> = OnceLock::new();
static ESC_MONITOR_ONCE: Once = Once::new();

pub struct SyntheticInputGuard;

impl SyntheticInputGuard {
    pub fn enter() -> Self {
        GLOBAL_SYNTHETIC_INPUT_DEPTH.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for SyntheticInputGuard {
    fn drop(&mut self) {
        let prev = GLOBAL_SYNTHETIC_INPUT_DEPTH.fetch_sub(1, Ordering::AcqRel);
        if prev == 0 {
            GLOBAL_SYNTHETIC_INPUT_DEPTH.store(0, Ordering::Release);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopControlStatus {
    pub active: bool,
    pub aborted: bool,
    pub last_action: Option<String>,
}

#[derive(Debug, Default)]
struct DesktopTrackerInner {
    active_until: Option<Instant>,
    in_flight_count: usize,
    aborted: bool,
    abort_emitted: bool,
    last_action: Option<String>,
}

pub struct DesktopControlTracker {
    inner: StdMutex<DesktopTrackerInner>,
    abort_flag: Arc<AtomicBool>,
    on_change: StdMutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    sync_global_flags: bool,
}

impl std::fmt::Debug for DesktopControlTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let st = self.status();
        f.debug_struct("DesktopControlTracker")
            .field("active", &st.active)
            .field("aborted", &st.aborted)
            .field("last_action", &st.last_action)
            .finish()
    }
}

impl DesktopControlTracker {
    pub fn new(on_change: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        Self::with_options(on_change, true)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new_isolated() -> Self {
        Self::with_options(None, false)
    }

    fn with_options(
        on_change: Option<Arc<dyn Fn() + Send + Sync>>,
        sync_global_flags: bool,
    ) -> Self {
        let abort_flag = Arc::new(AtomicBool::new(false));
        let tracker = Self {
            inner: StdMutex::new(DesktopTrackerInner::default()),
            abort_flag,
            on_change: StdMutex::new(on_change),
            sync_global_flags,
        };
        if sync_global_flags {
            GLOBAL_DESKTOP_ACTIVE.store(false, Ordering::Release);
            GLOBAL_ESC_ABORTED.store(false, Ordering::Release);
        }
        tracker
    }

    fn esc_aborted_signal(&self) -> bool {
        self.abort_flag.load(Ordering::Acquire)
            || (self.sync_global_flags && GLOBAL_ESC_ABORTED.load(Ordering::Acquire))
    }

    pub fn abort_signal(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.abort_flag)
    }

    pub fn set_on_change(&self, cb: Option<Arc<dyn Fn() + Send + Sync>>) {
        if let Ok(mut guard) = self.on_change.lock() {
            *guard = cb;
        }
    }

    fn emit(&self) {
        let cb = self.on_change.lock().ok().and_then(|g| g.clone());
        if let Some(func) = cb {
            func();
        }
    }

    pub fn status(&self) -> DesktopControlStatus {
        let now = Instant::now();
        let (status, should_emit) = match self.inner.lock() {
            Ok(mut guard) => {
                let mut should_emit = false;
                if !guard.aborted && self.esc_aborted_signal() {
                    self.abort_flag.store(true, Ordering::Release);
                    guard.aborted = true;
                    guard.active_until = None;
                    guard.last_action = Some("Interrompido via Esc".to_string());
                }
                if guard.aborted {
                    guard.active_until = None;
                    if !guard.abort_emitted {
                        guard.abort_emitted = true;
                        should_emit = true;
                    }
                } else if let Some(until) = guard.active_until {
                    if now >= until && guard.in_flight_count == 0 {
                        guard.active_until = None;
                        guard.last_action = None;
                    }
                }
                let active = !guard.aborted
                    && (guard.in_flight_count > 0 || guard.active_until.is_some());
                if self.sync_global_flags {
                    GLOBAL_DESKTOP_ACTIVE.store(active, Ordering::Release);
                }
                (
                    DesktopControlStatus {
                        active,
                        aborted: guard.aborted,
                        last_action: guard.last_action.clone(),
                    },
                    should_emit,
                )
            }
            Err(_) => {
                self.abort_flag.store(true, Ordering::Release);
                if self.sync_global_flags {
                    GLOBAL_DESKTOP_ACTIVE.store(false, Ordering::Release);
                }
                (
                    DesktopControlStatus {
                        active: false,
                        aborted: true,
                        last_action: Some("Erro interno no tracker desktop".to_string()),
                    },
                    false,
                )
            }
        };
        if should_emit {
            self.emit();
        }
        status
    }

    pub fn is_aborted(&self) -> bool {
        self.status().aborted
    }

    pub fn begin_action(&self, action_label: &str) -> anyhow::Result<DesktopActionGuard<'_>> {
        let mut should_emit_abort = false;
        let aborted_err = {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| anyhow::anyhow!("Falha interna ao travar tracker desktop."))?;
            if guard.aborted || self.esc_aborted_signal() {
                self.abort_flag.store(true, Ordering::Release);
                guard.aborted = true;
                guard.active_until = None;
                if !guard.abort_emitted {
                    guard.abort_emitted = true;
                    should_emit_abort = true;
                }
                if self.sync_global_flags {
                    GLOBAL_DESKTOP_ACTIVE.store(false, Ordering::Release);
                }
                true
            } else {
                guard.in_flight_count = guard.in_flight_count.saturating_add(1);
                guard.active_until = Some(Instant::now() + Duration::from_secs(18));
                guard.last_action = Some(action_label.to_string());
                if self.sync_global_flags {
                    GLOBAL_DESKTOP_ACTIVE.store(true, Ordering::Release);
                }
                false
            }
        };
        if aborted_err {
            if should_emit_abort {
                self.emit();
            }
            return Err(anyhow::anyhow!(
                "Computer Use interrompido pelo usuario (Esc). Clique em 'Reativar' no ChatGPT Code antes de continuar."
            ));
        }
        self.emit();
        Ok(DesktopActionGuard {
            tracker: self,
            finished: false,
        })
    }

    pub fn finish_action(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.in_flight_count = guard.in_flight_count.saturating_sub(1);
            let active = if guard.aborted || self.esc_aborted_signal() {
                self.abort_flag.store(true, Ordering::Release);
                guard.aborted = true;
                guard.abort_emitted = true;
                guard.active_until = None;
                false
            } else {
                guard.active_until = Some(Instant::now() + Duration::from_secs(12));
                true
            };
            if self.sync_global_flags {
                GLOBAL_DESKTOP_ACTIVE.store(active, Ordering::Release);
            }
        } else {
            self.abort_flag.store(true, Ordering::Release);
            if self.sync_global_flags {
                GLOBAL_DESKTOP_ACTIVE.store(false, Ordering::Release);
            }
        }
        self.emit();
    }

    pub fn end_idle_window(&self) {
        let mut changed = false;
        if let Ok(mut guard) = self.inner.lock() {
            if guard.in_flight_count == 0
                && (guard.active_until.is_some() || guard.last_action.is_some())
            {
                guard.active_until = None;
                if !guard.aborted {
                    guard.last_action = None;
                }
                changed = true;
            }
            if self.sync_global_flags {
                let active = !guard.aborted
                    && (guard.in_flight_count > 0 || guard.active_until.is_some());
                GLOBAL_DESKTOP_ACTIVE.store(active, Ordering::Release);
            }
        } else if self.sync_global_flags {
            GLOBAL_DESKTOP_ACTIVE.store(false, Ordering::Release);
        }
        if changed {
            self.emit();
        }
    }

    pub fn trigger_abort_if_active(&self) -> bool {
        let now = Instant::now();
        let (was_active, should_emit) = match self.inner.lock() {
            Ok(mut guard) => {
                let esc_signaled =
                    self.sync_global_flags && GLOBAL_ESC_ABORTED.load(Ordering::Acquire);
                let active_now = !guard.aborted
                    && (guard.in_flight_count > 0
                        || guard.active_until.map(|u| now < u).unwrap_or(false)
                        || esc_signaled);
                if !active_now {
                    let need_emit = guard.aborted && !guard.abort_emitted;
                    if need_emit {
                        guard.abort_emitted = true;
                    }
                    (false, need_emit)
                } else {
                    self.abort_flag.store(true, Ordering::Release);
                    guard.aborted = true;
                    guard.active_until = None;
                    guard.last_action = Some("Interrompido via Esc".to_string());
                    let need_emit = !guard.abort_emitted;
                    guard.abort_emitted = true;
                    if self.sync_global_flags {
                        GLOBAL_DESKTOP_ACTIVE.store(false, Ordering::Release);
                    }
                    (true, need_emit)
                }
            }
            Err(_) => {
                self.abort_flag.store(true, Ordering::Release);
                if self.sync_global_flags {
                    GLOBAL_DESKTOP_ACTIVE.store(false, Ordering::Release);
                }
                (true, true)
            }
        };
        if should_emit {
            self.emit();
        }
        was_active
    }

    pub fn force_abort(&self) {
        self.abort_flag.store(true, Ordering::Release);
        if self.sync_global_flags {
            GLOBAL_ESC_ABORTED.store(true, Ordering::Release);
            GLOBAL_DESKTOP_ACTIVE.store(false, Ordering::Release);
        }
        if let Ok(mut guard) = self.inner.lock() {
            guard.aborted = true;
            guard.abort_emitted = true;
            guard.active_until = None;
            guard.last_action = Some("Interrompido pelo usuario".to_string());
        }
        self.emit();
    }

    pub fn clear_abort(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            self.abort_flag.store(false, Ordering::Release);
            if self.sync_global_flags {
                GLOBAL_ESC_ABORTED.store(false, Ordering::Release);
            }
            guard.aborted = false;
            guard.abort_emitted = false;
            guard.active_until = None;
            if guard.in_flight_count == 0 {
                guard.last_action = None;
            }
            if self.sync_global_flags {
                GLOBAL_DESKTOP_ACTIVE.store(guard.in_flight_count > 0, Ordering::Release);
            }
        } else if self.sync_global_flags {
            GLOBAL_DESKTOP_ACTIVE.store(false, Ordering::Release);
        }
        self.emit();
    }

    pub fn tick_expiry(&self) -> bool {
        let now = Instant::now();
        let mut expired = false;
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(until) = guard.active_until {
                if now >= until && guard.in_flight_count == 0 {
                    guard.active_until = None;
                    if !guard.aborted {
                        guard.last_action = None;
                    }
                    if self.sync_global_flags {
                        GLOBAL_DESKTOP_ACTIVE.store(false, Ordering::Release);
                    }
                    expired = true;
                }
            }
        }
        if expired {
            self.emit();
        }
        expired
    }
}

pub struct DesktopActionGuard<'a> {
    tracker: &'a DesktopControlTracker,
    finished: bool,
}

impl<'a> DesktopActionGuard<'a> {
    pub fn complete(mut self) {
        self.finished = true;
        self.tracker.finish_action();
    }
}

impl Drop for DesktopActionGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.tracker.finish_action();
        }
    }
}

#[cfg(windows)]
pub fn start_escape_hotkey_monitor(tracker: Arc<DesktopControlTracker>) {
    ESC_MONITOR_ONCE.call_once(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(8);
        let _ = GLOBAL_ESC_TX.set(tx);

        // Receive abort pulses on a plain OS thread so setup() never requires a Tokio reactor.
        let tracker_for_rx = Arc::clone(&tracker);
        let _ = std::thread::Builder::new()
            .name("computer-use-esc-abort".to_string())
            .spawn(move || {
                while rx.recv().is_ok() {
                    let _ = tracker_for_rx.trigger_abort_if_active();
                }
            });

        let _ = std::thread::Builder::new()
            .name("computer-use-esc-hook".to_string())
            .spawn(move || {
                use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
                use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT,
                    LLKHF_INJECTED, MSG, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx,
                    WH_KEYBOARD_LL, WM_KEYDOWN, WM_SYSKEYDOWN,
                };

                unsafe extern "system" fn ll_keyboard_proc(
                    n_code: i32,
                    w_param: WPARAM,
                    l_param: LPARAM,
                ) -> LRESULT {
                    unsafe {
                        if n_code == HC_ACTION as i32 {
                            let msg = w_param as u32;
                            if (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) && l_param != 0 {
                                let kb = &*(l_param as *const KBDLLHOOKSTRUCT);
                                let is_injected = (kb.flags & LLKHF_INJECTED) != 0;
                                if kb.vkCode == VK_ESCAPE as u32
                                    && !is_injected
                                    && GLOBAL_DESKTOP_ACTIVE.load(Ordering::Acquire)
                                {
                                    GLOBAL_ESC_ABORTED.store(true, Ordering::Release);
                                    GLOBAL_DESKTOP_ACTIVE.store(false, Ordering::Release);
                                    if let Some(sender) = GLOBAL_ESC_TX.get() {
                                        let _ = sender.try_send(());
                                    }
                                }
                            }
                        }
                        CallNextHookEx(std::ptr::null_mut(), n_code, w_param, l_param)
                    }
                }

                unsafe {
                    let hook = SetWindowsHookExW(
                        WH_KEYBOARD_LL,
                        Some(ll_keyboard_proc),
                        std::ptr::null_mut(),
                        0,
                    );
                    if hook.is_null() {
                        return;
                    }
                    let mut msg = std::mem::zeroed::<MSG>();
                    while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    let _ = UnhookWindowsHookEx(hook);
                }
            });
    });
}

#[cfg(not(windows))]
pub fn start_escape_hotkey_monitor(_tracker: Arc<DesktopControlTracker>) {}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ScreenRegion {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DesktopWindowInfo {
    pub hwnd: isize,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub minimized: bool,
    pub foreground: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub dpi_x: u32,
    pub dpi_y: u32,
    pub scale_factor: f64,
    pub primary: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ComputerUseOutcome {
    pub action: String,
    pub message: String,
    pub screen_width: i32,
    pub screen_height: i32,
    pub virtual_left: i32,
    pub virtual_top: i32,
    pub cursor_x: i32,
    pub cursor_y: i32,
    pub remote_session: bool,
    pub monitors: Vec<MonitorInfo>,
    pub foreground_window: Option<String>,
    pub windows: Vec<DesktopWindowInfo>,
    pub png_bytes: Option<Vec<u8>>,
    pub captured_width: Option<u32>,
    pub captured_height: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct DesktopActionRequest {
    pub action: String,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub end_x: Option<i32>,
    pub end_y: Option<i32>,
    pub button: Option<String>,
    pub click_count: Option<u32>,
    pub delta_x: Option<i32>,
    pub delta_y: Option<i32>,
    pub text: Option<String>,
    pub keys: Option<Vec<String>>,
    pub window_query: Option<String>,
    pub hwnd: Option<isize>,
    pub region: Option<ScreenRegion>,
    pub wait_ms: Option<u64>,
    pub capture_after: bool,
    pub window_relative: bool,
}

#[cfg_attr(not(test), allow(dead_code))]
pub async fn run_computer_use_action(
    req: DesktopActionRequest,
) -> anyhow::Result<ComputerUseOutcome> {
    run_computer_use_action_with_abort(req, None).await
}

pub async fn run_computer_use_action_with_abort(
    req: DesktopActionRequest,
    abort_signal: Option<Arc<AtomicBool>>,
) -> anyhow::Result<ComputerUseOutcome> {
    static COMPUTER_USE_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> =
        std::sync::OnceLock::new();
    let _exec_guard = COMPUTER_USE_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;
    tokio::task::spawn_blocking(move || execute_blocking(req, abort_signal))
        .await
        .map_err(|e| anyhow::anyhow!("Falha na thread de automacao desktop: {e}"))?
}

fn encode_bgra_to_png(width: u32, height: u32, bgra: &[u8]) -> anyhow::Result<Vec<u8>> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| anyhow::anyhow!("Dimensoes de captura invalidas."))?;
    if bgra.len() < expected {
        return Err(anyhow::anyhow!(
            "Buffer de pixels menor que o esperado ({} < {}).",
            bgra.len(),
            expected
        ));
    }

    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| anyhow::anyhow!("Dimensoes de captura invalidas."))?;
    let mut rgb = Vec::with_capacity(pixel_count * 3);
    for chunk in bgra.chunks_exact(4).take(pixel_count) {
        rgb.push(chunk[2]);
        rgb.push(chunk[1]);
        rgb.push(chunk[0]);
    }

    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(BufWriter::new(&mut out), width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&rgb)?;
    }
    Ok(out)
}

pub(crate) fn is_solid_black_frame(bgra: &[u8], width: u32, height: u32) -> bool {
    if width == 0 || height == 0 {
        return true;
    }
    let expected = match (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
    {
        Some(n) if bgra.len() >= n => n,
        _ => return true,
    };
    let _ = expected;
    let cols = 16u32.min(width);
    let rows = 16u32.min(height);
    for ry in 0..rows {
        let y = if rows <= 1 {
            0
        } else {
            ((ry as u64) * ((height - 1) as u64) / ((rows - 1) as u64)) as usize
        };
        for rx in 0..cols {
            let x = if cols <= 1 {
                0
            } else {
                ((rx as u64) * ((width - 1) as u64) / ((cols - 1) as u64)) as usize
            };
            let idx = (y * (width as usize) + x) * 4;
            if bgra[idx] > 4 || bgra[idx + 1] > 4 || bgra[idx + 2] > 4 {
                return false;
            }
        }
    }
    true
}

fn check_not_aborted(abort_signal: Option<&AtomicBool>) -> anyhow::Result<()> {
    if abort_signal
        .map(|flag| flag.load(Ordering::Acquire))
        .unwrap_or(false)
    {
        return Err(anyhow::anyhow!(
            "Computer Use interrompido pelo usuario (Esc)."
        ));
    }
    Ok(())
}

fn sleep_interruptible(total_ms: u64, abort_signal: Option<&AtomicBool>) -> anyhow::Result<()> {
    let mut remaining = total_ms;
    while remaining > 0 {
        check_not_aborted(abort_signal)?;
        let slice = remaining.min(15);
        std::thread::sleep(Duration::from_millis(slice));
        remaining -= slice;
    }
    check_not_aborted(abort_signal)
}

#[cfg(windows)]
mod win_keyboard {
    use std::collections::HashSet;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardLayout, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MapVirtualKeyExW, SendInput,
        ToUnicodeEx, VIRTUAL_KEY, VK_ABNT_C1, VK_BACK, VK_CAPITAL, VK_CONTROL, VK_DELETE, VK_DOWN,
        VK_END, VK_ESCAPE, VK_F1, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9,
        VK_F10, VK_F11, VK_F12, VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT,
        VK_LWIN, VK_MENU, VK_NEXT, VK_NUMLOCK, VK_NUMPAD0, VK_NUMPAD1, VK_NUMPAD2, VK_NUMPAD3,
        VK_NUMPAD4, VK_NUMPAD5, VK_NUMPAD6, VK_NUMPAD7, VK_NUMPAD8, VK_NUMPAD9, VK_OEM_1,
        VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_8, VK_OEM_102,
        VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PAUSE, VK_PRIOR, VK_RCONTROL,
        VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SCROLL, VK_SHIFT, VK_SNAPSHOT,
        VK_SPACE, VK_TAB, VK_UP, VkKeyScanExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };

    use super::SyntheticInputGuard;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) struct KeySpec {
        pub vk: VIRTUAL_KEY,
        pub extended: bool,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) struct ResolvedKey {
        pub vk: VIRTUAL_KEY,
        pub scan: u16,
        pub extended: bool,
    }

    pub(super) type SendInputFn = fn(&[INPUT]) -> anyhow::Result<()>;

    pub(super) fn send_inputs(inputs: &[INPUT]) -> anyhow::Result<()> {
        if inputs.is_empty() {
            return Ok(());
        }
        let _synth_guard = SyntheticInputGuard::enter();
        unsafe {
            let sent = SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
            if sent as usize != inputs.len() {
                return Err(anyhow::anyhow!(
                    "Windows bloqueou SendInput (enviados {sent} de {}; verifique privilegios UIPI ou janela elevada).",
                    inputs.len()
                ));
            }
        }
        Ok(())
    }

    pub(super) fn key_vk_input(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
        key_vk_input_with_scan(vk, 0, flags)
    }

    pub(super) fn key_vk_input_with_scan(
        vk: VIRTUAL_KEY,
        scan: u16,
        flags: KEYBD_EVENT_FLAGS,
    ) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    /// Queries the active foreground window thread's keyboard layout (`HKL`),
    /// falling back to the current thread's layout when unavailable.
    pub(super) fn active_keyboard_layout() -> HKL {
        unsafe {
            let fg = GetForegroundWindow();
            if !fg.is_null() {
                let tid = GetWindowThreadProcessId(fg, std::ptr::null_mut());
                if tid != 0 {
                    let hkl = GetKeyboardLayout(tid);
                    if !hkl.is_null() {
                        return hkl;
                    }
                }
            }
            GetKeyboardLayout(0)
        }
    }

    fn scan_code_for_vk(vk: VIRTUAL_KEY, hkl: HKL) -> u16 {
        unsafe { MapVirtualKeyExW(vk as u32, MAPVK_VK_TO_VSC, hkl) as u16 }
    }

    fn is_shift_vk(vk: VIRTUAL_KEY) -> bool {
        matches!(vk, VK_SHIFT | VK_LSHIFT | VK_RSHIFT)
    }

    fn is_ctrl_vk(vk: VIRTUAL_KEY) -> bool {
        matches!(vk, VK_CONTROL | VK_LCONTROL | VK_RCONTROL)
    }

    fn is_alt_vk(vk: VIRTUAL_KEY) -> bool {
        matches!(vk, VK_MENU | VK_LMENU | VK_RMENU)
    }

    pub(super) fn parse_modifier_vk(name: &str) -> Option<KeySpec> {
        let norm = name.trim().to_ascii_lowercase();
        match norm.as_str() {
            "ctrl" | "control" | "lctrl" => Some(KeySpec {
                vk: VK_CONTROL,
                extended: false,
            }),
            "rctrl" => Some(KeySpec {
                vk: VK_RCONTROL,
                extended: true,
            }),
            "alt" | "menu" | "lalt" => Some(KeySpec {
                vk: VK_MENU,
                extended: false,
            }),
            "ralt" => Some(KeySpec {
                vk: VK_RMENU,
                extended: true,
            }),
            "shift" | "lshift" => Some(KeySpec {
                vk: VK_SHIFT,
                extended: false,
            }),
            "rshift" => Some(KeySpec {
                vk: VK_RSHIFT,
                extended: false,
            }),
            "win" | "meta" | "super" | "cmd" | "lwin" => Some(KeySpec {
                vk: VK_LWIN,
                extended: true,
            }),
            "rwin" => Some(KeySpec {
                vk: VK_RWIN,
                extended: true,
            }),
            _ => None,
        }
    }

    pub(super) fn parse_modifier_keys(keys: Option<&[String]>) -> anyhow::Result<Vec<KeySpec>> {
        let Some(tokens) = keys else {
            return Ok(Vec::new());
        };
        let mut seen = HashSet::with_capacity(tokens.len());
        let mut out = Vec::with_capacity(tokens.len());
        for token in tokens {
            let spec = parse_modifier_vk(token).ok_or_else(|| {
                anyhow::anyhow!(
                    "Tecla modificadora invalida '{token}'. Use apenas modificadores: ctrl, shift, alt ou win."
                )
            })?;
            if seen.insert(spec.vk) {
                out.push(spec);
            }
        }
        Ok(out)
    }

    fn named_punctuation_char(norm: &str) -> Option<char> {
        match norm {
            "plus" => Some('+'),
            "equal" | "equals" => Some('='),
            "minus" => Some('-'),
            "comma" => Some(','),
            "period" => Some('.'),
            "slash" => Some('/'),
            "question" => Some('?'),
            "semicolon" => Some(';'),
            "colon" => Some(':'),
            "quote" => Some('\''),
            "doublequote" => Some('"'),
            "lbracket" => Some('['),
            "rbracket" => Some(']'),
            "backslash" => Some('\\'),
            "grave" | "backtick" => Some('`'),
            "underscore" => Some('_'),
            "exclam" => Some('!'),
            "at" => Some('@'),
            "hash" => Some('#'),
            "dollar" => Some('$'),
            "percent" => Some('%'),
            "caret" => Some('^'),
            "ampersand" => Some('&'),
            "asterisk" => Some('*'),
            "lparen" => Some('('),
            "rparen" => Some(')'),
            "lbrace" => Some('{'),
            "rbrace" => Some('}'),
            "pipe" => Some('|'),
            "less" => Some('<'),
            "greater" => Some('>'),
            "tilde" => Some('~'),
            _ => None,
        }
    }

    fn find_direct_oem_vk_for_char(ch_u16: u16, hkl: HKL) -> Option<(VIRTUAL_KEY, u8)> {
        // Win10 1607+ flag: do not alter dead-key state in the calling thread.
        const TO_UNICODE_NO_STATE_CHANGE: u32 = 0x04;
        const CANDIDATE_OEM_VKS: &[VIRTUAL_KEY] = &[
            VK_ABNT_C1,
            VK_OEM_1,
            VK_OEM_PLUS,
            VK_OEM_COMMA,
            VK_OEM_MINUS,
            VK_OEM_PERIOD,
            VK_OEM_2,
            VK_OEM_3,
            VK_OEM_4,
            VK_OEM_5,
            VK_OEM_6,
            VK_OEM_7,
            VK_OEM_8,
            VK_OEM_102,
        ];

        for shift_state in [0u8, 1u8] {
            let mut key_state = [0u8; 256];
            if shift_state == 1 {
                key_state[VK_SHIFT as usize] = 0x80;
            }
            for &vk in CANDIDATE_OEM_VKS {
                let sc = scan_code_for_vk(vk, hkl);
                if sc == 0 {
                    continue;
                }
                let mut buf = [0u16; 8];
                let rc = unsafe {
                    ToUnicodeEx(
                        vk as u32,
                        sc as u32,
                        key_state.as_ptr(),
                        buf.as_mut_ptr(),
                        buf.len() as i32,
                        TO_UNICODE_NO_STATE_CHANGE,
                        hkl,
                    )
                };
                if rc == 1 && buf[0] == ch_u16 {
                    return Some((vk, shift_state));
                }
            }
        }
        None
    }

    fn resolve_char_for_hkl(
        raw_token: &str,
        ch: char,
        hkl: HKL,
    ) -> anyhow::Result<(VIRTUAL_KEY, bool, u8)> {
        let Ok(ch_u16) = u16::try_from(ch as u32) else {
            return Err(anyhow::anyhow!(
                "Tecla '{raw_token}' nao mapeada no layout de teclado ativo."
            ));
        };
        let scan = unsafe { VkKeyScanExW(ch_u16, hkl) };
        if scan != -1 {
            let vk = (scan as u16 & 0x00FF) as VIRTUAL_KEY;
            let shift_state = ((scan as u16 >> 8) & 0x00FF) as u8;
            // On PT-BR ABNT/ABNT2 (`kbdbr.dll`), VkKeyScanExW returns AltGr+Q / AltGr+W
            // (`shift_state = 0x06`) before checking `VK_ABNT_C1` (`0xC1`). Prefer a direct
            // non-AltGr OEM/ABNT key in `hkl` when one exists so `Ctrl+/` stays `Ctrl+/`
            // rather than `Ctrl+Alt+Q`.
            if (shift_state & 0x06) == 0 {
                return Ok((vk, false, shift_state));
            }
            if let Some((direct_vk, direct_shift)) = find_direct_oem_vk_for_char(ch_u16, hkl) {
                return Ok((direct_vk, false, direct_shift));
            }
            return Ok((vk, false, shift_state));
        }
        if let Some((direct_vk, direct_shift)) = find_direct_oem_vk_for_char(ch_u16, hkl) {
            return Ok((direct_vk, false, direct_shift));
        }
        Err(anyhow::anyhow!(
            "Tecla '{raw_token}' nao mapeada no layout de teclado ativo."
        ))
    }

    fn parse_non_modifier_for_hkl(
        name: &str,
        hkl: HKL,
    ) -> anyhow::Result<(VIRTUAL_KEY, bool, u8)> {
        if name == " " {
            return Ok((VK_SPACE, false, 0));
        }
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(anyhow::anyhow!("Tecla desconhecida: '{trimmed}'."));
        }
        let norm = trimmed.to_ascii_lowercase();
        let special = match norm.as_str() {
            "enter" | "return" => Some((VK_RETURN, false)),
            "esc" | "escape" => Some((VK_ESCAPE, false)),
            "tab" => Some((VK_TAB, false)),
            "space" => Some((VK_SPACE, false)),
            "backspace" | "bksp" => Some((VK_BACK, false)),
            "delete" | "del" => Some((VK_DELETE, true)),
            "insert" | "ins" => Some((VK_INSERT, true)),
            "home" => Some((VK_HOME, true)),
            "end" => Some((VK_END, true)),
            "pageup" | "pgup" | "prior" => Some((VK_PRIOR, true)),
            "pagedown" | "pgdn" | "next" => Some((VK_NEXT, true)),
            "up" | "arrowup" => Some((VK_UP, true)),
            "down" | "arrowdown" => Some((VK_DOWN, true)),
            "left" | "arrowleft" => Some((VK_LEFT, true)),
            "right" | "arrowright" => Some((VK_RIGHT, true)),
            "capslock" | "caps_lock" => Some((VK_CAPITAL, false)),
            "numlock" | "num_lock" => Some((VK_NUMLOCK, true)),
            "scrolllock" | "scroll_lock" => Some((VK_SCROLL, false)),
            "printscreen" | "prtsc" | "prtscr" | "snapshot" => Some((VK_SNAPSHOT, true)),
            "pause" => Some((VK_PAUSE, false)),
            "f1" => Some((VK_F1, false)),
            "f2" => Some((VK_F2, false)),
            "f3" => Some((VK_F3, false)),
            "f4" => Some((VK_F4, false)),
            "f5" => Some((VK_F5, false)),
            "f6" => Some((VK_F6, false)),
            "f7" => Some((VK_F7, false)),
            "f8" => Some((VK_F8, false)),
            "f9" => Some((VK_F9, false)),
            "f10" => Some((VK_F10, false)),
            "f11" => Some((VK_F11, false)),
            "f12" => Some((VK_F12, false)),
            "numpad0" => Some((VK_NUMPAD0, false)),
            "numpad1" => Some((VK_NUMPAD1, false)),
            "numpad2" => Some((VK_NUMPAD2, false)),
            "numpad3" => Some((VK_NUMPAD3, false)),
            "numpad4" => Some((VK_NUMPAD4, false)),
            "numpad5" => Some((VK_NUMPAD5, false)),
            "numpad6" => Some((VK_NUMPAD6, false)),
            "numpad7" => Some((VK_NUMPAD7, false)),
            "numpad8" => Some((VK_NUMPAD8, false)),
            "numpad9" => Some((VK_NUMPAD9, false)),
            _ => None,
        };
        if let Some((vk, ext)) = special {
            return Ok((vk, ext, 0));
        }
        if let Some(ch) = named_punctuation_char(&norm) {
            return resolve_char_for_hkl(name, ch, hkl);
        }
        if trimmed.chars().count() == 1 {
            let ch = trimmed.chars().next().expect("single char verified");
            if ch.is_ascii_alphabetic() {
                return Ok(((ch.to_ascii_uppercase() as u8) as VIRTUAL_KEY, false, 0));
            }
            if ch.is_ascii_digit() {
                return Ok(((ch as u8) as VIRTUAL_KEY, false, 0));
            }
            if ch.is_control() {
                return Err(anyhow::anyhow!("Tecla '{name}' nao mapeada."));
            }
            return resolve_char_for_hkl(name, ch, hkl);
        }
        Err(anyhow::anyhow!("Tecla desconhecida: '{norm}'."))
    }

    /// Resolves a chord of key tokens into the ordered press sequence for `hkl`,
    /// preserving all explicitly requested modifiers and adding implicit modifiers
    /// (Shift / AltGr) from `VkKeyScanExW` without duplicating any modifier family.
    pub(super) fn resolve_keypress_sequence_for_hkl(
        keys: &[String],
        hkl: HKL,
    ) -> anyhow::Result<Vec<ResolvedKey>> {
        if keys.is_empty() {
            return Err(anyhow::anyhow!(
                "Informe lista nao vazia 'keys' (ex: [\"ctrl\", \"c\"])."
            ));
        }

        let mut modifiers: Vec<KeySpec> = Vec::with_capacity(keys.len());
        let mut seen_mod_vks = HashSet::with_capacity(keys.len());
        let mut required_shift_state: u8 = 0;
        let mut targets: Vec<KeySpec> = Vec::with_capacity(keys.len());

        for token in keys {
            if let Some(mod_spec) = parse_modifier_vk(token) {
                if seen_mod_vks.insert(mod_spec.vk) {
                    modifiers.push(mod_spec);
                }
                continue;
            }
            let (vk, extended, shift_state) = parse_non_modifier_for_hkl(token, hkl)?;
            required_shift_state |= shift_state;
            targets.push(KeySpec { vk, extended });
        }

        if (required_shift_state & 0x02) != 0 && !modifiers.iter().any(|m| is_ctrl_vk(m.vk)) {
            let spec = KeySpec {
                vk: VK_CONTROL,
                extended: false,
            };
            seen_mod_vks.insert(spec.vk);
            modifiers.push(spec);
        }
        if (required_shift_state & 0x04) != 0 && !modifiers.iter().any(|m| is_alt_vk(m.vk)) {
            let spec = KeySpec {
                vk: VK_MENU,
                extended: false,
            };
            seen_mod_vks.insert(spec.vk);
            modifiers.push(spec);
        }
        if (required_shift_state & 0x01) != 0 && !modifiers.iter().any(|m| is_shift_vk(m.vk)) {
            let spec = KeySpec {
                vk: VK_SHIFT,
                extended: false,
            };
            seen_mod_vks.insert(spec.vk);
            modifiers.push(spec);
        }

        let mut sequence = Vec::with_capacity(modifiers.len() + targets.len());
        for spec in modifiers.into_iter().chain(targets) {
            sequence.push(ResolvedKey {
                vk: spec.vk,
                scan: scan_code_for_vk(spec.vk, hkl),
                extended: spec.extended,
            });
        }
        Ok(sequence)
    }

    /// Presses held modifier keys for mouse actions and releases them in reverse order on `Drop`.
    pub(super) struct ModifierKeysGuard<F>
    where
        F: FnMut(&[INPUT]) -> anyhow::Result<()>,
    {
        held: Vec<KeySpec>,
        dispatch: F,
    }

    impl ModifierKeysGuard<SendInputFn> {
        pub(super) fn press(modifiers: &[KeySpec]) -> anyhow::Result<Self> {
            Self::press_with(modifiers, send_inputs)
        }
    }

    impl<F> ModifierKeysGuard<F>
    where
        F: FnMut(&[INPUT]) -> anyhow::Result<()>,
    {
        pub(super) fn press_with(modifiers: &[KeySpec], dispatch: F) -> anyhow::Result<Self> {
            let mut guard = Self {
                held: Vec::with_capacity(modifiers.len()),
                dispatch,
            };
            for &spec in modifiers {
                let flags = if spec.extended {
                    KEYEVENTF_EXTENDEDKEY
                } else {
                    0
                };
                (guard.dispatch)(&[key_vk_input(spec.vk, flags)])?;
                guard.held.push(spec);
            }
            Ok(guard)
        }
    }

    impl<F> Drop for ModifierKeysGuard<F>
    where
        F: FnMut(&[INPUT]) -> anyhow::Result<()>,
    {
        fn drop(&mut self) {
            if self.held.is_empty() {
                return;
            }
            let ups: Vec<INPUT> = self
                .held
                .iter()
                .rev()
                .map(|spec| {
                    let flags = KEYEVENTF_KEYUP
                        | if spec.extended {
                            KEYEVENTF_EXTENDEDKEY
                        } else {
                            0
                        };
                    key_vk_input(spec.vk, flags)
                })
                .collect();
            let _ = (self.dispatch)(&ups);
        }
    }
}

#[cfg(windows)]
fn ensure_per_monitor_dpi_awareness() {
    static DPI_INIT_ONCE: Once = Once::new();
    DPI_INIT_ONCE.call_once(|| unsafe {
        use windows_sys::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
        };
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    });
}

#[cfg(windows)]
fn execute_blocking(
    req: DesktopActionRequest,
    abort_signal: Option<Arc<AtomicBool>>,
) -> anyhow::Result<ComputerUseOutcome> {
    ensure_per_monitor_dpi_awareness();
    use win_keyboard::{
        ModifierKeysGuard, active_keyboard_layout, key_vk_input, key_vk_input_with_scan,
        parse_modifier_keys, resolve_keypress_sequence_for_hkl, send_inputs,
    };
    use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
    };
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetDIBits,
        GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows_sys::Win32::System::StationsAndDesktops::{CloseDesktop, OpenInputDesktop};
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
        KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS, MOUSEINPUT, MOUSEEVENTF_ABSOLUTE,
        MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
        MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
        MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, VK_RETURN, VK_TAB,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, EnumWindows, GA_ROOT, GetAncestor, GetCursorPos, GetForegroundWindow,
        GetSystemMetrics, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, SM_CXSCREEN, SM_CXVIRTUALSCREEN,
        SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_REMOTESESSION, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        SW_RESTORE, SetCursorPos, SetForegroundWindow, ShowWindow, WHEEL_DELTA, WindowFromPoint,
    };

    #[derive(Clone, Copy)]
    struct VirtualBounds {
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    }

    fn is_remote_session() -> bool {
        unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
    }

    fn verify_interactive_desktop_accessible() -> anyhow::Result<()> {
        const DESKTOP_READOBJECTS: u32 = 0x0001;
        unsafe {
            let hdesk = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
            if hdesk.is_null() {
                let err = std::io::Error::last_os_error();
                let rdp_hint = if is_remote_session() {
                    " (sessao remota RDP/Terminal Services desconectada ou bloqueada)"
                } else {
                    ""
                };
                return Err(anyhow::anyhow!(
                    "DESKTOP_UNAVAILABLE: Desktop de entrada inacessivel (tela bloqueada ou prompt UAC ativo){rdp_hint}: {err}"
                ));
            }
            let _ = CloseDesktop(hdesk);
        }
        Ok(())
    }

    fn virtual_bounds() -> VirtualBounds {
        unsafe {
            let mut left = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let mut top = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let mut width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let mut height = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            if width <= 0 || height <= 0 {
                left = 0;
                top = 0;
                width = GetSystemMetrics(SM_CXSCREEN).max(1);
                height = GetSystemMetrics(SM_CYSCREEN).max(1);
            }
            VirtualBounds {
                left,
                top,
                width,
                height,
            }
        }
    }

    fn enumerate_monitors() -> Vec<MonitorInfo> {
        unsafe extern "system" fn mon_proc(
            hmon: HMONITOR,
            _hdc: HDC,
            _lprc: *mut RECT,
            lparam: LPARAM,
        ) -> windows_sys::core::BOOL {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                let list = &mut *(lparam as *mut Vec<MonitorInfo>);
                let mut mi: MONITORINFOEXW = std::mem::zeroed();
                mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
                if GetMonitorInfoW(hmon, &mut mi as *mut _ as *mut _) == 0 {
                    return 1;
                }
                let rc = mi.monitorInfo.rcMonitor;
                let mut dpi_x: u32 = 96;
                let mut dpi_y: u32 = 96;
                if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) != 0 {
                    dpi_x = 96;
                    dpi_y = 96;
                }
                let name_len = mi
                    .szDevice
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(mi.szDevice.len());
                let name = String::from_utf16_lossy(&mi.szDevice[..name_len]);
                list.push(MonitorInfo {
                    name,
                    x: rc.left,
                    y: rc.top,
                    width: rc.right.saturating_sub(rc.left),
                    height: rc.bottom.saturating_sub(rc.top),
                    dpi_x,
                    dpi_y,
                    scale_factor: (dpi_x as f64) / 96.0,
                    primary: (mi.monitorInfo.dwFlags & 1) != 0,
                });
                1
            }))
            .unwrap_or(1)
        }

        let mut list: Vec<MonitorInfo> = Vec::new();
        unsafe {
            EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                Some(mon_proc),
                (&mut list as *mut Vec<MonitorInfo>) as LPARAM,
            );
        }
        list
    }

    fn current_cursor() -> (i32, i32) {
        unsafe {
            let mut pt = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut pt) != 0 {
                (pt.x, pt.y)
            } else {
                (0, 0)
            }
        }
    }

    fn validate_point_in_bounds(bounds: VirtualBounds, x: i32, y: i32) -> anyhow::Result<()> {
        let right = i64::from(bounds.left) + i64::from(bounds.width.max(1));
        let bottom = i64::from(bounds.top) + i64::from(bounds.height.max(1));
        if i64::from(x) < i64::from(bounds.left)
            || i64::from(y) < i64::from(bounds.top)
            || i64::from(x) >= right
            || i64::from(y) >= bottom
        {
            return Err(anyhow::anyhow!(
                "COORDINATE_OUT_OF_BOUNDS: Coordenadas ({x}, {y}) estao fora da tela virtual [{}..{}, {}..{}).",
                bounds.left,
                right,
                bounds.top,
                bottom
            ));
        }
        Ok(())
    }

    fn read_window_title(hwnd: HWND) -> String {
        unsafe {
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if copied <= 0 {
                return String::new();
            }
            String::from_utf16_lossy(&buf[..copied as usize])
                .trim()
                .to_string()
        }
    }

    fn list_visible_windows() -> Vec<DesktopWindowInfo> {
        unsafe extern "system" fn enum_proc(
            hwnd: HWND,
            lparam: LPARAM,
        ) -> windows_sys::core::BOOL {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                if IsWindowVisible(hwnd) == 0 {
                    return 1;
                }
                let mut cloaked: u32 = 0;
                if DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED as u32,
                    (&raw mut cloaked).cast(),
                    std::mem::size_of::<u32>() as u32,
                ) == 0
                    && cloaked != 0
                {
                    return 1;
                }
                let title = read_window_title(hwnd);
                if title.is_empty() {
                    return 1;
                }
                let mut rect = RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                if DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                    (&raw mut rect).cast(),
                    std::mem::size_of::<RECT>() as u32,
                ) != 0
                    && GetWindowRect(hwnd, &mut rect) == 0
                {
                    return 1;
                }
                let width = rect.right.saturating_sub(rect.left);
                let height = rect.bottom.saturating_sub(rect.top);
                if width <= 0 || height <= 0 {
                    return 1;
                }
                let list = &mut *(lparam as *mut Vec<DesktopWindowInfo>);
                if list.len() >= 80 {
                    return 0;
                }
                let fg = GetForegroundWindow();
                list.push(DesktopWindowInfo {
                    hwnd: hwnd as isize,
                    title,
                    x: rect.left,
                    y: rect.top,
                    width,
                    height,
                    minimized: IsIconic(hwnd) != 0,
                    foreground: hwnd == fg,
                });
                1
            }))
            .unwrap_or(1)
        }

        let mut list: Vec<DesktopWindowInfo> = Vec::new();
        unsafe {
            EnumWindows(
                Some(enum_proc),
                (&mut list as *mut Vec<DesktopWindowInfo>) as LPARAM,
            );
        }
        list
    }

    fn is_window_mostly_occluded(hwnd: HWND, target: &DesktopWindowInfo, bounds: VirtualBounds) -> bool {
        let mut pts = Vec::with_capacity(5);
        for (fx, fy) in [(0.5, 0.5), (0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
            let px = target.x + ((target.width as f64) * fx).round() as i32;
            let py = target.y + ((target.height as f64) * fy).round() as i32;
            if validate_point_in_bounds(bounds, px, py).is_ok() {
                pts.push(POINT { x: px, y: py });
            }
        }
        if pts.is_empty() {
            return true;
        }
        unsafe {
            for pt in pts {
                let hit = WindowFromPoint(pt);
                if !hit.is_null() {
                    let root = GetAncestor(hit, GA_ROOT);
                    if hit == hwnd || root == hwnd {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn find_target_window(
        windows: &[DesktopWindowInfo],
        hwnd: Option<isize>,
        query: Option<&str>,
    ) -> anyhow::Result<DesktopWindowInfo> {
        if let Some(target_hwnd) = hwnd {
            return windows
                .iter()
                .find(|w| w.hwnd == target_hwnd)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("Janela com hwnd {target_hwnd} nao encontrada."));
        }
        let q = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Informe 'hwnd' ou 'window_query' para localizar a janela."))?;
        let needle = q.to_lowercase();
        windows
            .iter()
            .find(|w| w.title.to_lowercase().contains(&needle))
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Nenhuma janela visivel encontrada contendo '{q}'."))
    }

    fn mouse_input(
        bounds: VirtualBounds,
        abs_x: i32,
        abs_y: i32,
        flags: MOUSE_EVENT_FLAGS,
        mouse_data: u32,
    ) -> INPUT {
        let span_x = i64::from(bounds.width).saturating_sub(1).max(1) as f64;
        let span_y = i64::from(bounds.height).saturating_sub(1).max(1) as f64;
        let nx = (((i64::from(abs_x) - i64::from(bounds.left)) as f64) * 65535.0 / span_x)
            .round()
            .clamp(0.0, 65535.0) as i32;
        let ny = (((i64::from(abs_y) - i64::from(bounds.top)) as f64) * 65535.0 / span_y)
            .round()
            .clamp(0.0, 65535.0) as i32;
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: nx,
                    dy: ny,
                    mouseData: mouse_data,
                    dwFlags: flags | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn move_cursor_abs(bounds: VirtualBounds, x: i32, y: i32) -> anyhow::Result<()> {
        validate_point_in_bounds(bounds, x, y)?;
        let pos_ok = unsafe { SetCursorPos(x, y) != 0 };
        if !pos_ok {
            let err = std::io::Error::last_os_error();
            return Err(anyhow::anyhow!(
                "CURSOR_NOT_CONFIRMED: SetCursorPos({x}, {y}) falhou no Windows: {err}"
            ));
        }
        send_inputs(&[mouse_input(bounds, x, y, MOUSEEVENTF_MOVE, 0)])?;
        let (actual_x, actual_y) = current_cursor();
        if (actual_x - x).abs() > 4 || (actual_y - y).abs() > 4 {
            return Err(anyhow::anyhow!(
                "CURSOR_NOT_CONFIRMED: Cursor esperado em ({x}, {y}), mas Windows reportou ({actual_x}, {actual_y})."
            ));
        }
        Ok(())
    }

    fn mouse_button_flags(button: Option<&str>) -> anyhow::Result<(MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS, &'static str)> {
        match button.unwrap_or("left").trim().to_ascii_lowercase().as_str() {
            "" | "left" | "esq" | "esquerda" => Ok((MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, "left")),
            "right" | "dir" | "direita" => Ok((MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, "right")),
            "middle" | "meio" => Ok((MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, "middle")),
            other => Err(anyhow::anyhow!(
                "Botao de mouse invalido '{other}'. Use left, right ou middle."
            )),
        }
    }

    fn type_unicode_text(text: &str, abort_signal: Option<&AtomicBool>) -> anyhow::Result<()> {
        let mut batch: Vec<INPUT> = Vec::with_capacity(64);
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            check_not_aborted(abort_signal)?;
            if ch == '\r' {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                batch.push(key_vk_input(VK_RETURN, 0));
                batch.push(key_vk_input(VK_RETURN, KEYEVENTF_KEYUP));
            } else if ch == '\n' {
                batch.push(key_vk_input(VK_RETURN, 0));
                batch.push(key_vk_input(VK_RETURN, KEYEVENTF_KEYUP));
            } else if ch == '\t' {
                batch.push(key_vk_input(VK_TAB, 0));
                batch.push(key_vk_input(VK_TAB, KEYEVENTF_KEYUP));
            } else {
                let mut units = [0u16; 2];
                for &unit in ch.encode_utf16(&mut units).iter() {
                    batch.push(INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: 0,
                                wScan: unit,
                                dwFlags: KEYEVENTF_UNICODE,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    });
                    batch.push(INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: 0,
                                wScan: unit,
                                dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    });
                }
            }
            if batch.len() >= 64 {
                send_inputs(&batch)?;
                batch.clear();
            }
        }
        if !batch.is_empty() {
            send_inputs(&batch)?;
        }
        Ok(())
    }

    fn capture_screen_region(
        bounds: VirtualBounds,
        region: Option<&ScreenRegion>,
    ) -> anyhow::Result<(Vec<u8>, u32, u32)> {
        let (cap_x, cap_y, cap_w, cap_h) = match region {
            Some(r) => {
                let b_left = i64::from(bounds.left);
                let b_top = i64::from(bounds.top);
                let b_right = b_left + i64::from(bounds.width.max(1));
                let b_bottom = b_top + i64::from(bounds.height.max(1));
                let x1 = i64::from(r.x).max(b_left);
                let y1 = i64::from(r.y).max(b_top);
                let x2 = (i64::from(r.x) + i64::from(r.width.max(0))).min(b_right);
                let y2 = (i64::from(r.y) + i64::from(r.height.max(0))).min(b_bottom);
                if x2 <= x1 || y2 <= y1 {
                    return Err(anyhow::anyhow!(
                        "Regiao de captura fora da area visivel (a janela pode estar minimizada)."
                    ));
                }
                (x1 as i32, y1 as i32, (x2 - x1) as i32, (y2 - y1) as i32)
            }
            None => (bounds.left, bounds.top, bounds.width.max(1), bounds.height.max(1)),
        };

        struct ScreenDcGuard(windows_sys::Win32::Graphics::Gdi::HDC);
        impl Drop for ScreenDcGuard {
            fn drop(&mut self) {
                unsafe {
                    ReleaseDC(std::ptr::null_mut(), self.0);
                }
            }
        }
        struct MemDcGuard(windows_sys::Win32::Graphics::Gdi::HDC);
        impl Drop for MemDcGuard {
            fn drop(&mut self) {
                unsafe {
                    DeleteDC(self.0);
                }
            }
        }
        struct BitmapGuard(windows_sys::Win32::Graphics::Gdi::HBITMAP);
        impl Drop for BitmapGuard {
            fn drop(&mut self) {
                unsafe {
                    DeleteObject(self.0 as _);
                }
            }
        }

        unsafe {
            let raw_screen_dc = GetDC(std::ptr::null_mut());
            if raw_screen_dc.is_null() {
                let err = std::io::Error::last_os_error();
                return Err(anyhow::anyhow!(
                    "GetDC falhou ao capturar a tela Windows: {err}"
                ));
            }
            let screen_dc = ScreenDcGuard(raw_screen_dc);

            let raw_mem_dc = CreateCompatibleDC(screen_dc.0);
            if raw_mem_dc.is_null() {
                let err = std::io::Error::last_os_error();
                return Err(anyhow::anyhow!("CreateCompatibleDC falhou: {err}"));
            }
            let mem_dc = MemDcGuard(raw_mem_dc);

            let raw_bitmap = CreateCompatibleBitmap(screen_dc.0, cap_w, cap_h);
            if raw_bitmap.is_null() {
                let err = std::io::Error::last_os_error();
                return Err(anyhow::anyhow!("CreateCompatibleBitmap falhou: {err}"));
            }
            let bitmap = BitmapGuard(raw_bitmap);

            let old_obj = SelectObject(mem_dc.0, bitmap.0 as _);
            if old_obj.is_null() || old_obj == (-1isize as *mut _) {
                return Err(anyhow::anyhow!("SelectObject falhou ao preparar captura GDI."));
            }

            const CAPTUREBLT_FLAG: u32 = 0x4000_0000;
            let mut blt_ok = BitBlt(
                mem_dc.0,
                0,
                0,
                cap_w,
                cap_h,
                screen_dc.0,
                cap_x,
                cap_y,
                SRCCOPY | CAPTUREBLT_FLAG,
            );
            if blt_ok == 0 {
                blt_ok = BitBlt(mem_dc.0, 0, 0, cap_w, cap_h, screen_dc.0, cap_x, cap_y, SRCCOPY);
            }
            let blt_err = if blt_ok == 0 {
                Some(std::io::Error::last_os_error())
            } else {
                None
            };
            SelectObject(mem_dc.0, old_obj);
            if let Some(err) = blt_err {
                return Err(anyhow::anyhow!(
                    "BitBlt falhou ao capturar pixels da tela: {err}"
                ));
            }

            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: cap_w,
                    biHeight: -cap_h, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [Default::default()],
            };

            let byte_len = (cap_w as usize)
                .checked_mul(cap_h as usize)
                .and_then(|px| px.checked_mul(4))
                .filter(|&n| n <= 128 * 1024 * 1024)
                .ok_or_else(|| anyhow::anyhow!("Dimensoes de captura excedem o limite suportado."))?;
            let mut bgra = vec![0u8; byte_len];
            let lines = GetDIBits(
                mem_dc.0,
                bitmap.0,
                0,
                cap_h as u32,
                bgra.as_mut_ptr() as *mut _,
                &mut bmi,
                DIB_RGB_COLORS,
            );
            if lines != cap_h {
                let err = std::io::Error::last_os_error();
                return Err(anyhow::anyhow!(
                    "GetDIBits retornou {lines} de {cap_h} linhas: {err}"
                ));
            }
            if cap_w >= 64 && cap_h >= 64 && is_solid_black_frame(&bgra, cap_w as u32, cap_h as u32) {
                return Err(anyhow::anyhow!(
                    "BLACK_FRAME_DETECTED: Captura BitBlt produziu quadro totalmente preto ({cap_w}x{cap_h}; possivel janela GPU/protegida ou sessao bloqueada)."
                ));
            }

            let png_bytes = encode_bgra_to_png(cap_w as u32, cap_h as u32, &bgra)?;
            Ok((png_bytes, cap_w as u32, cap_h as u32))
        }
    }

    #[link(name = "user32")]
    extern "system" {
        fn PrintWindow(hwnd: HWND, hdcblt: windows_sys::Win32::Graphics::Gdi::HDC, nflags: u32) -> i32;
        fn GetDpiForWindow(hwnd: HWND) -> u32;
    }

    fn window_dpi_scale(hwnd: HWND) -> (u32, u32) {
        let dpi = unsafe {
            if hwnd.is_null() {
                96
            } else {
                let d = GetDpiForWindow(hwnd);
                if d == 0 { 96 } else { d }
            }
        };
        let pct = ((dpi as f64 / 96.0) * 100.0).round() as u32;
        (dpi, pct)
    }

    fn capture_window_print_window(
        hwnd: HWND,
        width: i32,
        height: i32,
    ) -> anyhow::Result<(Vec<u8>, u32, u32)> {
        let cap_w = width.max(1);
        let cap_h = height.max(1);
        struct ScreenDcGuard(windows_sys::Win32::Graphics::Gdi::HDC);
        impl Drop for ScreenDcGuard {
            fn drop(&mut self) {
                unsafe {
                    ReleaseDC(std::ptr::null_mut(), self.0);
                }
            }
        }
        struct MemDcGuard(windows_sys::Win32::Graphics::Gdi::HDC);
        impl Drop for MemDcGuard {
            fn drop(&mut self) {
                unsafe {
                    DeleteDC(self.0);
                }
            }
        }
        struct BitmapGuard(windows_sys::Win32::Graphics::Gdi::HBITMAP);
        impl Drop for BitmapGuard {
            fn drop(&mut self) {
                unsafe {
                    DeleteObject(self.0 as _);
                }
            }
        }

        unsafe {
            let raw_screen_dc = GetDC(std::ptr::null_mut());
            if raw_screen_dc.is_null() {
                return Err(anyhow::anyhow!("GetDC falhou para PrintWindow."));
            }
            let screen_dc = ScreenDcGuard(raw_screen_dc);
            let raw_mem_dc = CreateCompatibleDC(screen_dc.0);
            if raw_mem_dc.is_null() {
                return Err(anyhow::anyhow!("CreateCompatibleDC falhou para PrintWindow."));
            }
            let mem_dc = MemDcGuard(raw_mem_dc);
            let raw_bitmap = CreateCompatibleBitmap(screen_dc.0, cap_w, cap_h);
            if raw_bitmap.is_null() {
                return Err(anyhow::anyhow!("CreateCompatibleBitmap falhou para PrintWindow."));
            }
            let bitmap = BitmapGuard(raw_bitmap);
            let old_obj = SelectObject(mem_dc.0, bitmap.0 as _);
            if old_obj.is_null() || old_obj == (-1isize as *mut _) {
                return Err(anyhow::anyhow!("SelectObject falhou para PrintWindow."));
            }
            const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;
            let mut ok = PrintWindow(hwnd, mem_dc.0, PW_RENDERFULLCONTENT);
            if ok == 0 {
                ok = PrintWindow(hwnd, mem_dc.0, 0);
            }
            SelectObject(mem_dc.0, old_obj);
            if ok == 0 {
                return Err(anyhow::anyhow!("PrintWindow retornou 0."));
            }

            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: cap_w,
                    biHeight: -cap_h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [Default::default()],
            };
            let byte_len = (cap_w as usize)
                .checked_mul(cap_h as usize)
                .and_then(|px| px.checked_mul(4))
                .filter(|&n| n <= 128 * 1024 * 1024)
                .ok_or_else(|| anyhow::anyhow!("Dimensoes de janela excedem o limite."))?;
            let mut bgra = vec![0u8; byte_len];
            let lines = GetDIBits(
                mem_dc.0,
                bitmap.0,
                0,
                cap_h as u32,
                bgra.as_mut_ptr() as *mut _,
                &mut bmi,
                DIB_RGB_COLORS,
            );
            if lines != cap_h {
                return Err(anyhow::anyhow!("GetDIBits falhou em PrintWindow."));
            }
            if is_solid_black_frame(&bgra, cap_w as u32, cap_h as u32) {
                return Err(anyhow::anyhow!("BLACK_FRAME_DETECTED: PrintWindow produziu quadro preto."));
            }
            let png = encode_bgra_to_png(cap_w as u32, cap_h as u32, &bgra)?;
            Ok((png, cap_w as u32, cap_h as u32))
        }
    }

    let resolve_window_offset = |hwnd: Option<isize>, query: Option<&str>, relative: bool| -> anyhow::Result<(i32, i32)> {
        if !relative {
            return Ok((0, 0));
        }
        let all_wins = list_visible_windows();
        if hwnd.is_some() || query.is_some() {
            let target = find_target_window(&all_wins, hwnd, query)?;
            Ok((target.x, target.y))
        } else if let Some(fg) = all_wins.iter().find(|w| w.foreground) {
            Ok((fg.x, fg.y))
        } else {
            Err(anyhow::anyhow!("Nenhuma janela alvo encontrada para coordenadas window_relative."))
        }
    };

    check_not_aborted(abort_signal.as_deref())?;
    let bounds = virtual_bounds();
    let action = req.action.trim().to_ascii_lowercase();
    let mut windows = Vec::new();
    let mut should_capture = req.capture_after;
    let mut capture_region = req.region.clone();
    let mut pre_captured: Option<(Vec<u8>, u32, u32)> = None;

    let mut message = match action.as_str() {
        "capture_window" => {
            verify_interactive_desktop_accessible()?;
            let all_wins = list_visible_windows();
            let target = if req.hwnd.is_some() || req.window_query.is_some() {
                find_target_window(&all_wins, req.hwnd, req.window_query.as_deref())?
            } else {
                all_wins
                    .iter()
                    .find(|w| w.foreground)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("Informe 'hwnd' ou 'window_query' para capture_window."))?
            };
            let hwnd = target.hwnd as HWND;
            if unsafe { IsIconic(hwnd) != 0 } || target.minimized {
                return Err(anyhow::anyhow!(
                    "WINDOW_MINIMIZED: A janela '{}' (hwnd={}) esta minimizada e nao pode ser capturada sem foco/restauracao.",
                    target.title,
                    target.hwnd
                ));
            }
            let (dpi, pct) = window_dpi_scale(hwnd);
            match capture_window_print_window(hwnd, target.width, target.height) {
                Ok((bytes, w, h)) => {
                    pre_captured = Some((bytes, w, h));
                    should_capture = false;
                    format!(
                        "Captura isolada (PrintWindow) de '{}' ({}x{}, pos={},{} | dpi={} / {}%).",
                        target.title, w, h, target.x, target.y, dpi, pct
                    )
                }
                Err(pw_err) => {
                    if is_window_mostly_occluded(hwnd, &target, bounds) {
                        return Err(anyhow::anyhow!(
                            "WINDOW_OCCLUDED_AND_PRINTWINDOW_FAILED: PrintWindow falhou ({pw_err}) e a janela '{}' esta oclusa por outras janelas; chame focus_window antes de capturar.",
                            target.title
                        ));
                    }
                    should_capture = true;
                    capture_region = Some(ScreenRegion {
                        x: target.x,
                        y: target.y,
                        width: target.width,
                        height: target.height,
                    });
                    format!(
                        "Captura de regiao da janela '{}' ({}x{}, pos={},{} | dpi={} / {}%).",
                        target.title, target.width, target.height, target.x, target.y, dpi, pct
                    )
                }
            }
        }
        "screenshot" | "capture" => {
            verify_interactive_desktop_accessible()?;
            should_capture = true;
            if capture_region.is_none() && (req.hwnd.is_some() || req.window_query.is_some()) {
                let all_wins = list_visible_windows();
                let target = find_target_window(
                    &all_wins,
                    req.hwnd,
                    req.window_query.as_deref(),
                )?;
                let hwnd = target.hwnd as HWND;
                if unsafe { IsIconic(hwnd) != 0 } || target.minimized {
                    return Err(anyhow::anyhow!(
                        "WINDOW_MINIMIZED: A janela '{}' esta minimizada e nao pode ser capturada.",
                        target.title
                    ));
                }
                let (dpi, pct) = window_dpi_scale(hwnd);
                capture_region = Some(ScreenRegion {
                    x: target.x,
                    y: target.y,
                    width: target.width,
                    height: target.height,
                });
                format!("Captura da janela '{}' ({}x{}, dpi={} / {}%).", target.title, target.width, target.height, dpi, pct)
            } else {
                let fg = unsafe { GetForegroundWindow() };
                let (dpi, pct) = window_dpi_scale(fg);
                format!("Captura da tela Windows ({}x{}, dpi={} / {}%).", bounds.width, bounds.height, dpi, pct)
            }
        }
        "list_windows" | "windows" => {
            windows = list_visible_windows();
            should_capture = false;
            format!("{} janela(s) visivel(is) listada(s).", windows.len())
        }
        "focus_window" | "activate_window" => {
            verify_interactive_desktop_accessible()?;
            let all_wins = list_visible_windows();
            let target = find_target_window(&all_wins, req.hwnd, req.window_query.as_deref())?;
            let confirmed = unsafe {
                let hwnd = target.hwnd as HWND;
                if IsIconic(hwnd) != 0 {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
                if GetForegroundWindow() != hwnd {
                    let fg = GetForegroundWindow();
                    let fg_tid = if fg.is_null() { 0 } else { GetWindowThreadProcessId(fg, std::ptr::null_mut()) };
                    let cur_tid = GetCurrentThreadId();
                    if fg_tid != 0 && fg_tid != cur_tid {
                        let _ = AttachThreadInput(cur_tid, fg_tid, 1);
                        let _ = BringWindowToTop(hwnd);
                        let _ = SetForegroundWindow(hwnd);
                        let _ = AttachThreadInput(cur_tid, fg_tid, 0);
                    } else {
                        let _ = BringWindowToTop(hwnd);
                        let _ = SetForegroundWindow(hwnd);
                    }
                }
                sleep_interruptible(80, abort_signal.as_deref())?;
                GetForegroundWindow() == hwnd
            };
            if !confirmed {
                return Err(anyhow::anyhow!(
                    "FOCUS_NOT_CONFIRMED: Windows nao confirmou foco na janela '{}' (hwnd={}; possivel restricao UIPI ou lock de foco).",
                    target.title,
                    target.hwnd
                ));
            }
            format!("Janela '{}' trazida para o foco (confirmado).", target.title)
        }
        "move" => {
            verify_interactive_desktop_accessible()?;
            let raw_x = req.x.ok_or_else(|| anyhow::anyhow!("Informe coordenada 'x' para move."))?;
            let raw_y = req.y.ok_or_else(|| anyhow::anyhow!("Informe coordenada 'y' para move."))?;
            let (ox, oy) = resolve_window_offset(req.hwnd, req.window_query.as_deref(), req.window_relative)?;
            let (x, y) = (raw_x.saturating_add(ox), raw_y.saturating_add(oy));
            move_cursor_abs(bounds, x, y)?;
            format!("Cursor movido para ({x}, {y}).")
        }
        "click" | "double_click" | "right_click" => {
            let (tx, ty) = match (req.x, req.y) {
                (Some(x), Some(y)) => {
                    let (ox, oy) = resolve_window_offset(req.hwnd, req.window_query.as_deref(), req.window_relative)?;
                    (x.saturating_add(ox), y.saturating_add(oy))
                }
                (None, None) => current_cursor(),
                _ => {
                    return Err(anyhow::anyhow!(
                        "Informe ambas as coordenadas 'x' e 'y' (ou omita ambas)."
                    ));
                }
            };
            let btn_override = if action == "right_click" {
                Some("right")
            } else {
                req.button.as_deref()
            };
            let (down_flag, up_flag, btn_label) = mouse_button_flags(btn_override)?;
            let modifiers = parse_modifier_keys(req.keys.as_deref())?;
            verify_interactive_desktop_accessible()?;
            move_cursor_abs(bounds, tx, ty)?;
            let mod_guard = ModifierKeysGuard::press(&modifiers)?;
            if !modifiers.is_empty() {
                sleep_interruptible(15, abort_signal.as_deref())?;
            }
            let count = if action == "double_click" {
                2
            } else {
                req.click_count.unwrap_or(1).clamp(1, 3)
            };
            for i in 0..count {
                check_not_aborted(abort_signal.as_deref())?;
                send_inputs(&[
                    mouse_input(bounds, tx, ty, down_flag, 0),
                    mouse_input(bounds, tx, ty, up_flag, 0),
                ])?;
                if i + 1 < count {
                    sleep_interruptible(55, abort_signal.as_deref())?;
                }
            }
            drop(mod_guard);
            sleep_interruptible(120, abort_signal.as_deref())?;
            if modifiers.is_empty() {
                format!("Clique {btn_label} x{count} em ({tx}, {ty}).")
            } else {
                let mod_names = req.keys.as_deref().unwrap_or(&[]).join(" + ");
                format!("Clique {btn_label} x{count} com [{mod_names}] em ({tx}, {ty}).")
            }
        }
        "drag" => {
            struct MouseButtonGuard {
                bounds: VirtualBounds,
                up_flag: MOUSE_EVENT_FLAGS,
                last_x: i32,
                last_y: i32,
                released: bool,
            }
            impl Drop for MouseButtonGuard {
                fn drop(&mut self) {
                    if !self.released {
                        let _ = send_inputs(&[mouse_input(
                            self.bounds,
                            self.last_x,
                            self.last_y,
                            self.up_flag,
                            0,
                        )]);
                    }
                }
            }

            let raw_sx = req.x.ok_or_else(|| anyhow::anyhow!("Informe 'x' inicial para drag."))?;
            let raw_sy = req.y.ok_or_else(|| anyhow::anyhow!("Informe 'y' inicial para drag."))?;
            let raw_ex = req.end_x.ok_or_else(|| anyhow::anyhow!("Informe 'end_x' final para drag."))?;
            let raw_ey = req.end_y.ok_or_else(|| anyhow::anyhow!("Informe 'end_y' final para drag."))?;
            let (ox, oy) = resolve_window_offset(req.hwnd, req.window_query.as_deref(), req.window_relative)?;
            let (sx, sy) = (raw_sx.saturating_add(ox), raw_sy.saturating_add(oy));
            let (ex, ey) = (raw_ex.saturating_add(ox), raw_ey.saturating_add(oy));
            let (down_flag, up_flag, btn_label) = mouse_button_flags(req.button.as_deref())?;
            let modifiers = parse_modifier_keys(req.keys.as_deref())?;
            verify_interactive_desktop_accessible()?;
            validate_point_in_bounds(bounds, ex, ey)?;
            move_cursor_abs(bounds, sx, sy)?;
            let mod_guard = ModifierKeysGuard::press(&modifiers)?;
            sleep_interruptible(30, abort_signal.as_deref())?;
            send_inputs(&[mouse_input(bounds, sx, sy, down_flag, 0)])?;
            let mut btn_guard = MouseButtonGuard {
                bounds,
                up_flag,
                last_x: sx,
                last_y: sy,
                released: false,
            };
            let steps = 8;
            for step in 1..=steps {
                check_not_aborted(abort_signal.as_deref())?;
                let t = step as f64 / steps as f64;
                let ix = (i64::from(sx) + ((i64::from(ex) - i64::from(sx)) as f64 * t).round() as i64) as i32;
                let iy = (i64::from(sy) + ((i64::from(ey) - i64::from(sy)) as f64 * t).round() as i64) as i32;
                btn_guard.last_x = ix;
                btn_guard.last_y = iy;
                move_cursor_abs(bounds, ix, iy)?;
                sleep_interruptible(15, abort_signal.as_deref())?;
            }
            check_not_aborted(abort_signal.as_deref())?;
            btn_guard.last_x = ex;
            btn_guard.last_y = ey;
            send_inputs(&[mouse_input(bounds, ex, ey, up_flag, 0)])?;
            btn_guard.released = true;
            drop(mod_guard);
            sleep_interruptible(100, abort_signal.as_deref())?;
            if modifiers.is_empty() {
                format!("Arrasto ({btn_label}) de ({sx}, {sy}) ate ({ex}, {ey}).")
            } else {
                let mod_names = req.keys.as_deref().unwrap_or(&[]).join(" + ");
                format!("Arrasto ({btn_label}) com [{mod_names}] de ({sx}, {sy}) ate ({ex}, {ey}).")
            }
        }
        "scroll" => {
            let dy = req.delta_y.unwrap_or(-3);
            let dx = req.delta_x.unwrap_or(0);
            if dy == 0 && dx == 0 {
                return Err(anyhow::anyhow!(
                    "SCROLL_NOOP: Informe delta_x ou delta_y diferente de zero para scroll."
                ));
            }
            verify_interactive_desktop_accessible()?;
            let (tx, ty) = match (req.x, req.y) {
                (Some(raw_x), Some(raw_y)) => {
                    let (ox, oy) = resolve_window_offset(req.hwnd, req.window_query.as_deref(), req.window_relative)?;
                    let (x, y) = (raw_x.saturating_add(ox), raw_y.saturating_add(oy));
                    move_cursor_abs(bounds, x, y)?;
                    (x, y)
                }
                (None, None) => current_cursor(),
                _ => {
                    return Err(anyhow::anyhow!(
                        "Informe ambas as coordenadas 'x' e 'y' (ou omita ambas)."
                    ));
                }
            };
            let mut batch = Vec::new();
            if dy != 0 {
                let amount = dy.clamp(-100, 100).saturating_mul(WHEEL_DELTA as i32) as u32;
                batch.push(mouse_input(bounds, tx, ty, MOUSEEVENTF_WHEEL, amount));
            }
            if dx != 0 {
                let amount = dx.clamp(-100, 100).saturating_mul(WHEEL_DELTA as i32) as u32;
                batch.push(mouse_input(bounds, tx, ty, MOUSEEVENTF_HWHEEL, amount));
            }
            send_inputs(&batch)?;
            sleep_interruptible(120, abort_signal.as_deref())?;
            format!("Scroll em ({tx}, {ty}): dy={dy}, dx={dx}.")
        }
        "type" => {
            let txt = req
                .text
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("Informe 'text' para acao type."))?;
            verify_interactive_desktop_accessible()?;
            type_unicode_text(txt, abort_signal.as_deref())?;
            sleep_interruptible(120, abort_signal.as_deref())?;
            format!("Texto digitado ({} chars).", txt.chars().count())
        }
        "keypress" | "hotkey" => {
            let keys = req
                .keys
                .as_deref()
                .filter(|k| !k.is_empty())
                .ok_or_else(|| anyhow::anyhow!("Informe lista nao vazia 'keys' (ex: [\"ctrl\", \"c\"])."))?;
            let hkl = active_keyboard_layout();
            let resolved = resolve_keypress_sequence_for_hkl(keys, hkl)?;
            verify_interactive_desktop_accessible()?;
            let mut downs = Vec::with_capacity(resolved.len());
            for k in &resolved {
                let flags = if k.extended { KEYEVENTF_EXTENDEDKEY } else { 0 };
                downs.push(key_vk_input_with_scan(k.vk, k.scan, flags));
            }
            send_inputs(&downs)?;
            sleep_interruptible(30, abort_signal.as_deref())?;
            let mut ups = Vec::with_capacity(resolved.len());
            for k in resolved.iter().rev() {
                let flags = KEYEVENTF_KEYUP | if k.extended { KEYEVENTF_EXTENDEDKEY } else { 0 };
                ups.push(key_vk_input_with_scan(k.vk, k.scan, flags));
            }
            send_inputs(&ups)?;
            sleep_interruptible(120, abort_signal.as_deref())?;
            format!("Atalho/teclas executadas: {}.", keys.join(" + "))
        }
        "wait" => {
            let ms = req.wait_ms.unwrap_or(500).clamp(50, 10_000);
            sleep_interruptible(ms, abort_signal.as_deref())?;
            format!("Aguardou {ms}ms.")
        }
        other => {
            return Err(anyhow::anyhow!(
                "Acao desktop desconhecida '{other}'. Use screenshot, capture_window, list_windows, focus_window, click, double_click, right_click, move, drag, scroll, type, keypress ou wait."
            ));
        }
    };

    let (png_bytes, captured_width, captured_height) = if let Some((bytes, w, h)) = pre_captured {
        (Some(bytes), Some(w), Some(h))
    } else if should_capture {
        match capture_screen_region(bounds, capture_region.as_ref()) {
            Ok((bytes, w, h)) => (Some(bytes), Some(w), Some(h)),
            Err(err) => {
                if action == "screenshot" || action == "capture" || action == "capture_window" {
                    return Err(err);
                }
                message.push_str(&format!(
                    " (Observacao: captura de tela pos-acao indisponivel neste desktop/sessao: {err})"
                ));
                (None, None, None)
            }
        }
    } else {
        (None, None, None)
    };

    let (cursor_x, cursor_y) = current_cursor();
    let fg_title = unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() {
            None
        } else {
            let t = read_window_title(fg);
            if t.is_empty() { None } else { Some(t) }
        }
    };

    Ok(ComputerUseOutcome {
        action,
        message,
        screen_width: bounds.width,
        screen_height: bounds.height,
        virtual_left: bounds.left,
        virtual_top: bounds.top,
        cursor_x,
        cursor_y,
        remote_session: is_remote_session(),
        monitors: enumerate_monitors(),
        foreground_window: fg_title,
        windows,
        png_bytes,
        captured_width,
        captured_height,
    })
}

#[cfg(not(windows))]
fn execute_blocking(
    _req: DesktopActionRequest,
    _abort_signal: Option<Arc<AtomicBool>>,
) -> anyhow::Result<ComputerUseOutcome> {
    Err(anyhow::anyhow!(
        "computer_use suporta apenas ambientes Windows."
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        DesktopActionRequest, DesktopControlTracker, SyntheticInputGuard, encode_bgra_to_png,
        run_computer_use_action, run_computer_use_action_with_abort,
    };

    fn base_request(action: &str) -> DesktopActionRequest {
        DesktopActionRequest {
            action: action.to_string(),
            x: None,
            y: None,
            end_x: None,
            end_y: None,
            button: None,
            click_count: None,
            delta_x: None,
            delta_y: None,
            text: None,
            keys: None,
            window_query: None,
            hwnd: None,
            region: None,
            wait_ms: None,
            capture_after: false,
            window_relative: false,
        }
    }

    #[test]
    fn encodes_bgra_buffer_to_valid_png_bytes() {
        // 2x2 solid BGRA pixels
        let bgra = vec![
            10, 20, 30, 255, 40, 50, 60, 0, //
            70, 80, 90, 128, 100, 110, 120, 255,
        ];
        let png = encode_bgra_to_png(2, 2, &bgra).expect("png encode should succeed");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(png.len() > 24);
    }

    #[tokio::test]
    async fn lists_windows_and_reports_screen_bounds() {
        let listed = run_computer_use_action(base_request("list_windows"))
            .await
            .expect("list_windows should succeed");
        assert_eq!(listed.action, "list_windows");
        assert!(listed.screen_width > 0);
        assert!(listed.screen_height > 0);
    }

    #[tokio::test]
    async fn validates_desktop_actions_and_missing_parameters() {
        let unknown_err = run_computer_use_action(base_request("teletransport"))
            .await
            .expect_err("unknown action should fail");
        assert!(unknown_err.to_string().contains("desconhecida"));

        let mut drag_req = base_request("drag");
        drag_req.x = Some(10);
        drag_req.y = Some(10);
        let drag_err = run_computer_use_action(drag_req)
            .await
            .expect_err("drag without end_x/end_y should fail");
        assert!(drag_err.to_string().contains("end_x"));

        let mut key_req = base_request("keypress");
        key_req.keys = Some(vec!["Ctrl".to_string(), "NotARealKey99".to_string()]);
        let key_err = run_computer_use_action(key_req)
            .await
            .expect_err("invalid hotkey token should fail");
        assert!(key_err.to_string().contains("Tecla desconhecida"));

        for action in ["click", "double_click", "right_click"] {
            let mut click_req = base_request(action);
            click_req.keys = Some(vec!["ctrl".to_string(), "enter".to_string()]);
            let err = run_computer_use_action(click_req)
                .await
                .expect_err("non-modifier key on mouse action should fail");
            assert!(err.to_string().contains("Tecla modificadora invalida"));
        }

        let mut drag_mod_req = base_request("drag");
        drag_mod_req.x = Some(10);
        drag_mod_req.y = Some(10);
        drag_mod_req.end_x = Some(30);
        drag_mod_req.end_y = Some(30);
        drag_mod_req.keys = Some(vec!["a".to_string()]);
        let drag_mod_err = run_computer_use_action(drag_mod_req)
            .await
            .expect_err("non-modifier key on drag should fail");
        assert!(drag_mod_err.to_string().contains("Tecla modificadora invalida"));
    }

    #[cfg(windows)]
    fn acquire_test_hkl(lang_id: u16, klid_utf16: &[u16]) -> (windows_sys::Win32::UI::Input::KeyboardAndMouse::HKL, bool) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            GetKeyboardLayoutList, KLF_NOTELLSHELL, LoadKeyboardLayoutW,
        };
        unsafe {
            let count = GetKeyboardLayoutList(0, std::ptr::null_mut());
            if count > 0 {
                let mut list = vec![std::ptr::null_mut(); count as usize];
                let got = GetKeyboardLayoutList(count, list.as_mut_ptr());
                for &hkl in list.iter().take(got.max(0) as usize) {
                    if ((hkl as usize) & 0xFFFF) as u16 == lang_id {
                        return (hkl, false);
                    }
                }
            }
            let loaded = LoadKeyboardLayoutW(klid_utf16.as_ptr(), KLF_NOTELLSHELL);
            assert!(!loaded.is_null(), "failed to load test keyboard layout 0x{lang_id:04X}");
            (loaded, true)
        }
    }

    #[cfg(windows)]
    struct TestHklGuard {
        hkl: windows_sys::Win32::UI::Input::KeyboardAndMouse::HKL,
        unload_on_drop: bool,
    }

    #[cfg(windows)]
    impl TestHklGuard {
        fn for_lang(lang_id: u16, klid_utf16: &[u16]) -> Self {
            let (hkl, unload_on_drop) = acquire_test_hkl(lang_id, klid_utf16);
            Self { hkl, unload_on_drop }
        }
    }

    #[cfg(windows)]
    impl Drop for TestHklGuard {
        fn drop(&mut self) {
            if self.unload_on_drop && !self.hkl.is_null() {
                unsafe {
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::UnloadKeyboardLayout(self.hkl);
                }
            }
        }
    }

    #[cfg(windows)]
    fn translate_resolved_char_with_to_unicode_ex(
        seq: &[super::win_keyboard::ResolvedKey],
        hkl: windows_sys::Win32::UI::Input::KeyboardAndMouse::HKL,
    ) -> Option<char> {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            ToUnicodeEx, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_MENU, VK_RCONTROL,
            VK_RMENU, VK_RSHIFT, VK_SHIFT,
        };
        let target = seq.last()?;
        let mut key_state = [0u8; 256];
        for m in &seq[..seq.len() - 1] {
            key_state[m.vk as usize] = 0x80;
            if matches!(m.vk, VK_SHIFT | VK_LSHIFT | VK_RSHIFT) {
                key_state[VK_SHIFT as usize] = 0x80;
            } else if matches!(m.vk, VK_CONTROL | VK_LCONTROL | VK_RCONTROL) {
                key_state[VK_CONTROL as usize] = 0x80;
            } else if matches!(m.vk, VK_MENU | VK_LMENU | VK_RMENU) {
                key_state[VK_MENU as usize] = 0x80;
            }
        }
        let mut buf = [0u16; 8];
        let rc = unsafe {
            ToUnicodeEx(
                target.vk as u32,
                target.scan as u32,
                key_state.as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as i32,
                0x04,
                hkl,
            )
        };
        if rc == 1 || rc == -1 {
            char::from_u32(buf[0] as u32)
        } else {
            None
        }
    }

    #[cfg(windows)]
    #[test]
    fn resolve_keypress_sequence_supports_special_keys_locks_numpad_and_layouts() {
        use std::sync::Mutex;
        use super::win_keyboard::{active_keyboard_layout, resolve_keypress_sequence_for_hkl};
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            VK_ABNT_C1, VK_CAPITAL, VK_CONTROL, VK_DELETE, VK_LWIN, VK_MENU, VK_NUMLOCK,
            VK_NUMPAD0, VK_NUMPAD1, VK_NUMPAD2, VK_NUMPAD3, VK_NUMPAD4, VK_NUMPAD5, VK_NUMPAD6,
            VK_NUMPAD7, VK_NUMPAD8, VK_NUMPAD9, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5,
            VK_OEM_6, VK_OEM_7, VK_OEM_102, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD,
            VK_OEM_PLUS, VK_PAUSE, VK_RSHIFT, VK_SCROLL, VK_SHIFT, VK_SNAPSHOT, VK_SPACE,
        };

        static HKL_TEST_LOCK: Mutex<()> = Mutex::new(());
        let _lock = HKL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        assert!(!active_keyboard_layout().is_null());

        let abnt2_klid: Vec<u16> = "00010416\0".encode_utf16().collect();
        let us_klid: Vec<u16> = "00000409\0".encode_utf16().collect();
        let abnt2 = TestHklGuard::for_lang(0x0416, &abnt2_klid);
        let us = TestHklGuard::for_lang(0x0409, &us_klid);

        let resolve_vks = |tokens: &[&str], hkl| -> Vec<(u16, bool)> {
            let owned: Vec<String> = tokens.iter().map(|s| (*s).to_string()).collect();
            resolve_keypress_sequence_for_hkl(&owned, hkl)
                .unwrap_or_else(|e| panic!("resolve {tokens:?} failed: {e}"))
                .into_iter()
                .map(|k| (k.vk, k.extended))
                .collect()
        };

        // 1. Non-character special keys, modifiers, locks, numpad, letters/digits remain consistent across layouts.
        let special_cases = [
            ("capslock", (VK_CAPITAL, false)),
            ("numlock", (VK_NUMLOCK, true)),
            ("scrolllock", (VK_SCROLL, false)),
            ("printscreen", (VK_SNAPSHOT, true)),
            ("prtsc", (VK_SNAPSHOT, true)),
            ("pause", (VK_PAUSE, false)),
            ("delete", (VK_DELETE, true)),
            ("numpad0", (VK_NUMPAD0, false)),
            ("numpad1", (VK_NUMPAD1, false)),
            ("numpad2", (VK_NUMPAD2, false)),
            ("numpad3", (VK_NUMPAD3, false)),
            ("numpad4", (VK_NUMPAD4, false)),
            ("numpad5", (VK_NUMPAD5, false)),
            ("numpad6", (VK_NUMPAD6, false)),
            ("numpad7", (VK_NUMPAD7, false)),
            ("numpad8", (VK_NUMPAD8, false)),
            ("numpad9", (VK_NUMPAD9, false)),
            ("ctrl", (VK_CONTROL, false)),
            ("shift", (VK_SHIFT, false)),
            ("alt", (VK_MENU, false)),
            ("win", (VK_LWIN, true)),
            (" ", (VK_SPACE, false)),
        ];
        for (token, expected) in special_cases {
            assert_eq!(resolve_vks(&[token], abnt2.hkl), vec![expected], "ABNT2 {token}");
            assert_eq!(resolve_vks(&[token], us.hkl), vec![expected], "US {token}");
        }
        assert_eq!(
            resolve_vks(&["Ctrl", "C"], abnt2.hkl),
            vec![(VK_CONTROL, false), (b'C' as u16, false)]
        );
        assert_eq!(
            resolve_vks(&["Ctrl", "1"], abnt2.hkl),
            vec![(VK_CONTROL, false), (b'1' as u16, false)]
        );

        // 2. PT-BR ABNT2 (0x0416): exact regression cases from REPORT.md turn #41.
        assert_eq!(
            resolve_vks(&["ctrl", ";"], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_OEM_2, false)],
            "ABNT2 Ctrl+; must map to VK_OEM_2 (0xBF), not VK_OEM_1 (ç)"
        );
        assert_eq!(
            resolve_vks(&["ctrl", "semicolon"], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_OEM_2, false)]
        );
        assert_eq!(
            resolve_vks(&["ctrl", ":"], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_SHIFT, false), (VK_OEM_2, false)]
        );
        assert_eq!(
            resolve_vks(&["ctrl", "/"], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_ABNT_C1, false)],
            "ABNT2 Ctrl+/ must map to VK_ABNT_C1 (0xC1), not VK_OEM_2 (;)"
        );
        assert_eq!(
            resolve_vks(&["ctrl", "slash"], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_ABNT_C1, false)]
        );
        // Verify scan code wScan is populated for VK_ABNT_C1 (0x73).
        let slash_resolved =
            resolve_keypress_sequence_for_hkl(&["ctrl".to_string(), "/".to_string()], abnt2.hkl)
                .expect("ABNT2 Ctrl+/ should resolve");
        assert_eq!(slash_resolved[1].vk, VK_ABNT_C1);
        assert_eq!(slash_resolved[1].scan, 0x73);

        assert_eq!(
            resolve_vks(&["ctrl", "shift", "/"], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_SHIFT, false), (VK_ABNT_C1, false)],
            "ABNT2 Ctrl+Shift+/ must preserve Ctrl + Shift + 0xC1"
        );
        assert_eq!(
            resolve_vks(&["ctrl", "?"], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_SHIFT, false), (VK_ABNT_C1, false)],
            "ABNT2 Ctrl+? must automatically include Shift + 0xC1"
        );
        assert_eq!(
            resolve_vks(&["ctrl", "question"], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_SHIFT, false), (VK_ABNT_C1, false)]
        );
        // Deduplication when Shift is already explicitly requested.
        assert_eq!(
            resolve_vks(&["ctrl", "shift", "?"], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_SHIFT, false), (VK_ABNT_C1, false)],
            "ABNT2 Ctrl+Shift+? must not press VK_SHIFT twice"
        );
        assert_eq!(
            resolve_vks(&["ctrl", "rshift", "?"], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_RSHIFT, false), (VK_ABNT_C1, false)],
            "ABNT2 Ctrl+RShift+? must respect explicit RShift without adding VK_SHIFT"
        );
        assert_eq!(
            resolve_vks(&["ctrl", ","], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_OEM_COMMA, false)]
        );
        assert_eq!(
            resolve_vks(&["ctrl", "."], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_OEM_PERIOD, false)]
        );
        assert_eq!(
            resolve_vks(&["ctrl", "-"], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_OEM_MINUS, false)]
        );
        assert_eq!(
            resolve_vks(&["ctrl", "="], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_OEM_PLUS, false)]
        );
        assert_eq!(
            resolve_vks(&["ctrl", "+"], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_SHIFT, false), (VK_OEM_PLUS, false)]
        );
        assert_eq!(
            resolve_vks(&["'"], abnt2.hkl),
            vec![(VK_OEM_3, false)]
        );
        assert_eq!(
            resolve_vks(&["["], abnt2.hkl),
            vec![(VK_OEM_6, false)]
        );
        assert_eq!(
            resolve_vks(&["]"], abnt2.hkl),
            vec![(VK_OEM_5, false)]
        );
        assert_eq!(
            resolve_vks(&["\\"], abnt2.hkl),
            vec![(VK_OEM_102, false)]
        );
        assert_eq!(
            resolve_vks(&["ç"], abnt2.hkl),
            vec![(VK_OEM_1, false)]
        );

        // AltGr-only character on ABNT2 (`§` = Ctrl+Alt+VK_OEM_PLUS) and deduplication.
        assert_eq!(
            resolve_vks(&["§"], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_MENU, false), (VK_OEM_PLUS, false)]
        );
        assert_eq!(
            resolve_vks(&["ctrl", "§"], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_MENU, false), (VK_OEM_PLUS, false)]
        );
        assert_eq!(
            resolve_vks(&["ctrl", "alt", "§"], abnt2.hkl),
            vec![(VK_CONTROL, false), (VK_MENU, false), (VK_OEM_PLUS, false)]
        );

        // 3. US (0x0409) layout checks: same punctuation resolves per US HKL.
        assert_eq!(
            resolve_vks(&["ctrl", ";"], us.hkl),
            vec![(VK_CONTROL, false), (VK_OEM_1, false)]
        );
        assert_eq!(
            resolve_vks(&["ctrl", "/"], us.hkl),
            vec![(VK_CONTROL, false), (VK_OEM_2, false)]
        );
        assert_eq!(
            resolve_vks(&["ctrl", "?"], us.hkl),
            vec![(VK_CONTROL, false), (VK_SHIFT, false), (VK_OEM_2, false)]
        );
        assert_eq!(
            resolve_vks(&["ctrl", "shift", "?"], us.hkl),
            vec![(VK_CONTROL, false), (VK_SHIFT, false), (VK_OEM_2, false)]
        );
        assert_eq!(resolve_vks(&["'"], us.hkl), vec![(VK_OEM_7, false)]);
        assert_eq!(resolve_vks(&["["], us.hkl), vec![(VK_OEM_4, false)]);
        assert_eq!(resolve_vks(&["]"], us.hkl), vec![(VK_OEM_6, false)]);
        assert_eq!(resolve_vks(&["\\"], us.hkl), vec![(VK_OEM_5, false)]);
        assert_eq!(resolve_vks(&["`"], us.hkl), vec![(VK_OEM_3, false)]);

        // 4. Exhaustive ToUnicodeEx verification for every named punctuation alias + symbols on both HKLs.
        let alias_expected = [
            ("plus", '+'),
            ("equal", '='),
            ("minus", '-'),
            ("comma", ','),
            ("period", '.'),
            ("slash", '/'),
            ("question", '?'),
            ("semicolon", ';'),
            ("colon", ':'),
            ("quote", '\''),
            ("lbracket", '['),
            ("rbracket", ']'),
            ("backslash", '\\'),
            ("grave", '`'),
            ("backtick", '`'),
            ("underscore", '_'),
            ("exclam", '!'),
            ("at", '@'),
            ("hash", '#'),
            ("dollar", '$'),
            ("percent", '%'),
            ("caret", '^'),
            ("ampersand", '&'),
            ("asterisk", '*'),
            ("lparen", '('),
            ("rparen", ')'),
            ("lbrace", '{'),
            ("rbrace", '}'),
            ("pipe", '|'),
            ("less", '<'),
            ("greater", '>'),
            ("tilde", '~'),
        ];
        for (alias, expected_ch) in alias_expected {
            let alias_tok = alias.to_string();
            let char_tok = expected_ch.to_string();
            for (layout_name, hkl) in [("ABNT2", abnt2.hkl), ("US", us.hkl)] {
                let seq_alias = resolve_keypress_sequence_for_hkl(std::slice::from_ref(&alias_tok), hkl)
                    .unwrap_or_else(|e| panic!("{layout_name} alias '{alias}' failed: {e}"));
                let seq_char = resolve_keypress_sequence_for_hkl(std::slice::from_ref(&char_tok), hkl)
                    .unwrap_or_else(|e| panic!("{layout_name} char '{char_tok}' failed: {e}"));
                assert_eq!(
                    seq_alias, seq_char,
                    "{layout_name} alias '{alias}' must match literal '{expected_ch}'"
                );
                let translated = translate_resolved_char_with_to_unicode_ex(&seq_char, hkl);
                assert_eq!(
                    translated,
                    Some(expected_ch),
                    "{layout_name} ToUnicodeEx mismatch for '{alias}' ({seq_char:?})"
                );
            }
        }

        // 5. Reject unknown, empty, control, and unmapped tokens cleanly.
        assert!(resolve_keypress_sequence_for_hkl(&[], abnt2.hkl).is_err());
        for bad in ["NotARealKey99", "   ", "\n", "😀"] {
            let err = resolve_keypress_sequence_for_hkl(
                &["ctrl".to_string(), bad.to_string()],
                abnt2.hkl,
            )
            .expect_err("unknown/unmapped key must fail");
            assert!(!err.to_string().is_empty());
        }
        assert!(
            resolve_keypress_sequence_for_hkl(&["§".to_string()], us.hkl).is_err(),
            "§ should fail cleanly on US layout where it has no key mapping"
        );
    }

    #[cfg(windows)]
    #[test]
    fn parse_modifier_keys_validates_and_deduplicates() {
        use super::win_keyboard::{KeySpec, parse_modifier_keys};
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            VK_CONTROL, VK_LWIN, VK_MENU, VK_SHIFT,
        };

        assert!(parse_modifier_keys(None).expect("None should be empty").is_empty());
        assert!(parse_modifier_keys(Some(&[])).expect("empty should be empty").is_empty());

        let parsed = parse_modifier_keys(Some(&[
            "Ctrl".to_string(),
            " shift ".to_string(),
            "ALT".to_string(),
            "win".to_string(),
            "control".to_string(),
        ]))
        .expect("valid modifiers should parse");

        assert_eq!(
            parsed,
            vec![
                KeySpec { vk: VK_CONTROL, extended: false },
                KeySpec { vk: VK_SHIFT, extended: false },
                KeySpec { vk: VK_MENU, extended: false },
                KeySpec { vk: VK_LWIN, extended: true },
            ]
        );

        for invalid in ["a", "enter", "tab", "f1", "", "   ", "unknown"] {
            let err = parse_modifier_keys(Some(&[invalid.to_string()]))
                .expect_err("non-modifier token must fail");
            assert!(
                err.to_string().contains("Tecla modificadora invalida"),
                "unexpected error for '{invalid}': {err}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn modifier_keys_guard_releases_in_reverse_order_on_drop_and_errors() {
        use std::cell::RefCell;
        use super::win_keyboard::{ModifierKeysGuard, parse_modifier_keys};
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            INPUT_KEYBOARD, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, VK_CONTROL, VK_LWIN,
            VK_SHIFT,
        };

        let specs = parse_modifier_keys(Some(&[
            "ctrl".to_string(),
            "shift".to_string(),
            "win".to_string(),
        ]))
        .expect("modifiers should parse");

        // 1. Normal scope exit releases in reverse order: win -> shift -> ctrl.
        let events = RefCell::new(Vec::new());
        {
            let _guard = ModifierKeysGuard::press_with(&specs, |batch| {
                let mut log = events.borrow_mut();
                for inp in batch {
                    unsafe {
                        assert_eq!(inp.r#type, INPUT_KEYBOARD);
                        log.push((inp.Anonymous.ki.wVk, inp.Anonymous.ki.dwFlags));
                    }
                }
                Ok(())
            })
            .expect("press_with should succeed");
            assert_eq!(
                *events.borrow(),
                vec![
                    (VK_CONTROL, 0),
                    (VK_SHIFT, 0),
                    (VK_LWIN, KEYEVENTF_EXTENDEDKEY),
                ]
            );
        }
        assert_eq!(
            *events.borrow(),
            vec![
                (VK_CONTROL, 0),
                (VK_SHIFT, 0),
                (VK_LWIN, KEYEVENTF_EXTENDEDKEY),
                (VK_LWIN, KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY),
                (VK_SHIFT, KEYEVENTF_KEYUP),
                (VK_CONTROL, KEYEVENTF_KEYUP),
            ]
        );

        // 2. Error / Esc abort while guard is held still releases all pressed modifiers in reverse order.
        let err_events = RefCell::new(Vec::new());
        let aborted_res: anyhow::Result<()> = (|| {
            let _guard = ModifierKeysGuard::press_with(&specs[..2], |batch| {
                let mut log = err_events.borrow_mut();
                for inp in batch {
                    unsafe {
                        log.push((inp.Anonymous.ki.wVk, inp.Anonymous.ki.dwFlags));
                    }
                }
                Ok(())
            })?;
            Err(anyhow::anyhow!("Esc abort simulated"))
        })();
        assert!(aborted_res.is_err());
        assert_eq!(
            *err_events.borrow(),
            vec![
                (VK_CONTROL, 0),
                (VK_SHIFT, 0),
                (VK_SHIFT, KEYEVENTF_KEYUP),
                (VK_CONTROL, KEYEVENTF_KEYUP),
            ]
        );

        // 3. Failure while pressing the 2nd modifier still releases the 1st modifier on drop.
        let partial_events = RefCell::new(Vec::new());
        let mut step = 0usize;
        let partial_failed = ModifierKeysGuard::press_with(&specs[..2], |batch| {
            step += 1;
            if step == 2 {
                return Err(anyhow::anyhow!("SendInput blocked on 2nd modifier"));
            }
            let mut log = partial_events.borrow_mut();
            for inp in batch {
                unsafe {
                    log.push((inp.Anonymous.ki.wVk, inp.Anonymous.ki.dwFlags));
                }
            }
            Ok(())
        })
        .is_err();
        assert!(partial_failed);
        assert_eq!(
            *partial_events.borrow(),
            vec![(VK_CONTROL, 0), (VK_CONTROL, KEYEVENTF_KEYUP)]
        );
    }

    #[tokio::test]
    async fn desktop_tracker_tracks_active_window_and_aborts_cleanly() {
        let tracker = DesktopControlTracker::new_isolated();
        assert!(!tracker.status().active);
        assert!(!tracker.status().aborted);

        // Ignoring Esc when computer_use is idle avoids false aborts during normal typing.
        assert!(!tracker.trigger_abort_if_active());
        assert!(!tracker.status().aborted);

        let guard = tracker.begin_action("click em 'Salvar'").expect("begin_action");
        let mid = tracker.status();
        assert!(mid.active);
        assert!(!mid.aborted);
        assert_eq!(mid.last_action.as_deref(), Some("click em 'Salvar'"));
        guard.complete();

        let after_finish = tracker.status();
        assert!(after_finish.active);
        assert!(!after_finish.aborted);

        assert!(tracker.trigger_abort_if_active());
        let aborted = tracker.status();
        assert!(!aborted.active);
        assert!(aborted.aborted);

        let blocked_err = match tracker.begin_action("screenshot") {
            Ok(_) => panic!("begin_action while aborted must fail"),
            Err(err) => err,
        };
        assert!(blocked_err.to_string().contains("interrompido"));

        let wait_err = run_computer_use_action_with_abort(
            DesktopActionRequest {
                wait_ms: Some(150),
                ..base_request("wait")
            },
            Some(tracker.abort_signal()),
        )
        .await
        .expect_err("wait with active abort signal should abort immediately");
        assert!(wait_err.to_string().contains("interrompido"));

        tracker.clear_abort();
        let resumed = tracker.status();
        assert!(!resumed.aborted);
        assert!(!resumed.active);

        let guard2 = tracker.begin_action("screenshot").expect("resumed begin_action");
        guard2.complete();
        tracker.end_idle_window();
        assert!(!tracker.status().active);

        let _synth = SyntheticInputGuard::enter();
    }

    #[tokio::test]
    async fn desktop_tracker_keeps_active_while_in_flight_and_rejects_offscreen_region() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let tracker = DesktopControlTracker::new_isolated();
        let emits = Arc::new(AtomicUsize::new(0));
        let emits_cb = Arc::clone(&emits);
        tracker.set_on_change(Some(Arc::new(move || {
            emits_cb.fetch_add(1, Ordering::SeqCst);
        })));

        let g = tracker.begin_action("typing").unwrap();
        tracker.end_idle_window();
        assert!(tracker.status().active);

        let before_abort_emits = emits.load(Ordering::SeqCst);
        assert!(tracker.trigger_abort_if_active());
        assert_eq!(emits.load(Ordering::SeqCst), before_abort_emits + 1);
        assert!(!tracker.trigger_abort_if_active());
        let _ = tracker.status();
        assert_eq!(emits.load(Ordering::SeqCst), before_abort_emits + 1);
        drop(g);

        #[cfg(windows)]
        {
            let err = run_computer_use_action_with_abort(
                DesktopActionRequest {
                    region: Some(super::ScreenRegion {
                        x: -32000,
                        y: -32000,
                        width: 160,
                        height: 30,
                    }),
                    ..base_request("screenshot")
                },
                None,
            )
            .await
            .expect_err("offscreen minimized region must be rejected");
            assert!(err.to_string().contains("fora da area visivel"));
        }
    }

    #[test]
    fn is_solid_black_frame_detects_uniform_black_and_sparse_corner_pixels() {
        let black = vec![0u8; 256 * 256 * 4];
        assert!(super::is_solid_black_frame(&black, 256, 256));

        let mut corner_lit = black.clone();
        // Light up bottom-right pixel (missed by old take(4096) top-rows check, caught by 16x16 full-frame grid!).
        let last = (255 * 256 + 255) * 4;
        corner_lit[last] = 200;
        assert!(!super::is_solid_black_frame(&corner_lit, 256, 256));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn monitors_and_strict_bounds_and_zero_scroll_and_capture_skip_work() {
        let listed = run_computer_use_action(base_request("list_windows"))
            .await
            .unwrap();
        assert!(!listed.monitors.is_empty(), "expected >= 1 monitor");
        assert!(listed.monitors.iter().all(|m| m.width > 0 && m.height > 0 && m.scale_factor > 0.5));
        assert!(listed.png_bytes.is_none());

        // include_image / capture_after false skips post-action screenshot capture cleanly
        let wait_no_shot = run_computer_use_action(DesktopActionRequest {
            wait_ms: Some(50),
            capture_after: false,
            ..base_request("wait")
        })
        .await
        .unwrap();
        assert!(wait_no_shot.png_bytes.is_none());

        // Out-of-bounds move/click MUST be rejected cleanly instead of clamped or falsely succeeding
        let oob = run_computer_use_action(DesktopActionRequest {
            x: Some(999_999),
            y: Some(999_999),
            capture_after: false,
            ..base_request("move")
        })
        .await
        .expect_err("out-of-bounds move must fail");
        assert!(oob.to_string().contains("COORDINATE_OUT_OF_BOUNDS"), "{oob}");

        // Zero scroll delta must be rejected cleanly
        let noop_scroll = run_computer_use_action(DesktopActionRequest {
            delta_x: Some(0),
            delta_y: Some(0),
            capture_after: false,
            ..base_request("scroll")
        })
        .await
        .expect_err("zero scroll must fail");
        assert!(noop_scroll.to_string().contains("SCROLL_NOOP"), "{noop_scroll}");
    }
}
