use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::Utc;
#[cfg(not(windows))]
use portable_pty::{ChildKiller, CommandBuilder, PtySize, native_pty_system};
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex as AsyncMutex, Notify};

use crate::db::{Database, normalize_workspace_key};
use crate::job_object::WindowsJob;
use crate::models::PtySessionInfo;

const MAX_BUFFER_BYTES: usize = 256 * 1024;
const MAX_UI_TAIL_BYTES: usize = 16 * 1024;
const MAX_LOG_LINES: usize = 3000;
const MAX_LINE_BYTES: usize = 4096;
const MAX_LOG_PARTIAL_BYTES: usize = 16 * 1024;
const MAX_ACTIVE_SESSIONS: usize = 32;
const UI_UPDATE_THROTTLE: Duration = Duration::from_millis(100);

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// PowerShell prelude configuring UTF-8 console/pipeline I/O and shadowing WindowsApps Python stubs.
const PS_PRELUDE: &str = "[Console]::InputEncoding = [Console]::OutputEncoding = $OutputEncoding = [System.Text.UTF8Encoding]::new($false); if (-not (Get-Command python -ErrorAction SilentlyContinue) -or ((Get-Command python -ErrorAction SilentlyContinue).Source -like '*WindowsApps*')) { function global:python { py @args } }; if (-not (Get-Command python3 -ErrorAction SilentlyContinue) -or ((Get-Command python3 -ErrorAction SilentlyContinue).Source -like '*WindowsApps*')) { function global:python3 { py -3 @args } }";

/// Windows OEM CP850 mapping for bytes 0x80..=0xFF used when native tools bypass UTF-8.
const CP850_HIGH: [char; 128] = [
    '\u{00C7}', '\u{00FC}', '\u{00E9}', '\u{00E2}', '\u{00E4}', '\u{00E0}', '\u{00E5}', '\u{00E7}', // 0x80..0x87
    '\u{00EA}', '\u{00EB}', '\u{00E8}', '\u{00EF}', '\u{00EE}', '\u{00EC}', '\u{00C4}', '\u{00C5}', // 0x88..0x8F
    '\u{00C9}', '\u{00E6}', '\u{00C6}', '\u{00F4}', '\u{00F6}', '\u{00F2}', '\u{00FB}', '\u{00F9}', // 0x90..0x97
    '\u{00FF}', '\u{00D6}', '\u{00DC}', '\u{00F8}', '\u{00A3}', '\u{00D8}', '\u{00D7}', '\u{0192}', // 0x98..0x9F
    '\u{00E1}', '\u{00ED}', '\u{00F3}', '\u{00FA}', '\u{00F1}', '\u{00D1}', '\u{00AA}', '\u{00BA}', // 0xA0..0xA7
    '\u{00BF}', '\u{00AE}', '\u{00AC}', '\u{00BD}', '\u{00BC}', '\u{00A1}', '\u{00AB}', '\u{00BB}', // 0xA8..0xAF
    '\u{2591}', '\u{2592}', '\u{2593}', '\u{2502}', '\u{2524}', '\u{00C1}', '\u{00C2}', '\u{00C0}', // 0xB0..0xB7
    '\u{00A9}', '\u{2563}', '\u{2551}', '\u{2557}', '\u{255D}', '\u{00A2}', '\u{00A5}', '\u{2510}', // 0xB8..0xBF
    '\u{2514}', '\u{2534}', '\u{252C}', '\u{251C}', '\u{2500}', '\u{253C}', '\u{00E3}', '\u{00C3}', // 0xC0..0xC7
    '\u{255A}', '\u{2554}', '\u{2569}', '\u{2566}', '\u{2560}', '\u{2550}', '\u{256C}', '\u{00A4}', // 0xC8..0xCF
    '\u{00F0}', '\u{00D0}', '\u{00CA}', '\u{00CB}', '\u{00C8}', '\u{0131}', '\u{00CD}', '\u{00CE}', // 0xD0..0xD7
    '\u{00CF}', '\u{2518}', '\u{250C}', '\u{2588}', '\u{2584}', '\u{00A6}', '\u{00CC}', '\u{2580}', // 0xD8..0xDF
    '\u{00D3}', '\u{00DF}', '\u{00D4}', '\u{00D2}', '\u{00F5}', '\u{00D5}', '\u{00B5}', '\u{00FE}', // 0xE0..0xE7
    '\u{00DE}', '\u{00DA}', '\u{00DB}', '\u{00D9}', '\u{00FD}', '\u{00DD}', '\u{00AF}', '\u{00B4}', // 0xE8..0xEF
    '\u{00AD}', '\u{00B1}', '\u{2017}', '\u{00BE}', '\u{00B6}', '\u{00A7}', '\u{00F7}', '\u{00B8}', // 0xF0..0xF7
    '\u{00B0}', '\u{00A8}', '\u{00B7}', '\u{00B9}', '\u{00B3}', '\u{00B2}', '\u{25A0}', '\u{00A0}', // 0xF8..0xFF
];

#[derive(Clone)]
struct UiNotifier {
    on_update: Option<Arc<dyn Fn() + Send + Sync>>,
    last_emit: Arc<StdMutex<Instant>>,
}

impl UiNotifier {
    fn new(on_update: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        Self {
            on_update,
            last_emit: Arc::new(StdMutex::new(Instant::now() - Duration::from_secs(1))),
        }
    }

    fn notify(&self, force: bool) {
        let Some(cb) = &self.on_update else {
            return;
        };
        if force {
            if let Ok(mut g) = self.last_emit.lock() {
                *g = Instant::now();
            }
            cb();
            return;
        }
        let should_emit = if let Ok(mut g) = self.last_emit.lock() {
            if g.elapsed() >= UI_UPDATE_THROTTLE {
                *g = Instant::now();
                true
            } else {
                false
            }
        } else {
            true
        };
        if should_emit {
            cb();
        }
    }
}

fn trailing_incomplete_utf8_len(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    let check_start = bytes.len().saturating_sub(4);
    for i in (check_start..bytes.len()).rev() {
        let b = bytes[i];
        if b < 0x80 {
            return 0;
        }
        // Check if `b` is a UTF-8 leading byte (0b11xxxxxx)
        if b >= 0xC0 {
            let expected_len = if b < 0xE0 {
                2
            } else if b < 0xF0 {
                3
            } else if b <= 0xF4 {
                4
            } else {
                return 0;
            };
            let actual_tail = bytes.len() - i;
            if actual_tail < expected_len
                && bytes[i + 1..].iter().all(|&cont| (cont & 0xC0) == 0x80)
            {
                return actual_tail;
            }
            return 0;
        }
    }
    0
}

fn truncate_str_to_max_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{} ... [truncated]", &s[..end])
}

struct SessionOutput {
    buffer: VecDeque<u8>,
    read_offset: usize,
    total_written: usize,
    log_lines: VecDeque<String>,
    log_partial: String,
    log_partial_truncated: bool,
    utf8_pending: Vec<u8>,
    ansi_pending: String,
    pending_cr: bool,
    dropped_lines: usize,
    alive: bool,
    exit_code: Option<i32>,
    readers_alive: u8,
}

impl SessionOutput {
    fn new(readers_alive: u8) -> Self {
        Self {
            buffer: VecDeque::with_capacity(8192),
            read_offset: 0,
            total_written: 0,
            log_lines: VecDeque::with_capacity(128),
            log_partial: String::new(),
            log_partial_truncated: false,
            utf8_pending: Vec::new(),
            ansi_pending: String::new(),
            pending_cr: false,
            dropped_lines: 0,
            alive: true,
            exit_code: None,
            readers_alive,
        }
    }

    fn commit_partial_line(&mut self) {
        let mut line = std::mem::take(&mut self.log_partial);
        let was_truncated = std::mem::take(&mut self.log_partial_truncated);
        if was_truncated && !line.ends_with("... [truncated]") {
            line.push_str(" ... [truncated]");
        } else if line.len() > MAX_LINE_BYTES {
            line = truncate_str_to_max_bytes(&line, MAX_LINE_BYTES);
        }
        if self.log_lines.len() >= MAX_LOG_LINES {
            self.log_lines.pop_front();
            self.dropped_lines += 1;
        }
        self.log_lines.push_back(line);
    }

    fn process_decoded_str(&mut self, decoded: &str) {
        let mut combined_ansi = if self.ansi_pending.is_empty() {
            decoded.to_string()
        } else {
            let mut s = std::mem::take(&mut self.ansi_pending);
            s.push_str(decoded);
            s
        };
        let (clean, leftover_ansi) = strip_ansi_escapes_streaming(&combined_ansi);
        combined_ansi.clear();
        let _ = combined_ansi;
        self.ansi_pending = leftover_ansi;

        for ch in clean.chars() {
            if ch == '\n' {
                self.pending_cr = false;
                self.commit_partial_line();
            } else if ch == '\r' {
                self.pending_cr = true;
            } else {
                if self.pending_cr {
                    self.log_partial.clear();
                    self.log_partial_truncated = false;
                    self.pending_cr = false;
                }
                if self.log_partial.len() + ch.len_utf8() <= MAX_LINE_BYTES {
                    self.log_partial.push(ch);
                } else {
                    self.log_partial_truncated = true;
                }
                if self.log_partial.len() >= MAX_LOG_PARTIAL_BYTES {
                    self.log_partial_truncated = true;
                }
            }
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if self.buffer.len() >= MAX_BUFFER_BYTES {
                self.buffer.pop_front();
                if self.read_offset > 0 {
                    self.read_offset -= 1;
                }
            }
            self.buffer.push_back(b);
            self.total_written += 1;
        }
        let mut combined = if self.utf8_pending.is_empty() {
            bytes.to_vec()
        } else {
            let mut v = std::mem::take(&mut self.utf8_pending);
            v.extend_from_slice(bytes);
            v
        };
        // Hold back incomplete trailing UTF-8 sequence (up to 3 bytes) when buffer is small enough to continue.
        let tail_incomplete = if combined.len() <= 65536 {
            trailing_incomplete_utf8_len(&combined)
        } else {
            0
        };
        if tail_incomplete > 0 && tail_incomplete < combined.len() {
            let split_at = combined.len() - tail_incomplete;
            self.utf8_pending = combined.split_off(split_at);
        } else if tail_incomplete == combined.len() && tail_incomplete > 0 {
            self.utf8_pending = combined;
            return;
        }
        let decoded = decode_terminal_bytes(&combined);
        self.process_decoded_str(&decoded);
    }

    fn flush_pending(&mut self) {
        if !self.utf8_pending.is_empty() {
            let rem = std::mem::take(&mut self.utf8_pending);
            let decoded = decode_terminal_bytes(&rem);
            self.process_decoded_str(&decoded);
        }
        if !self.ansi_pending.is_empty() {
            let rem = strip_ansi_escapes(&std::mem::take(&mut self.ansi_pending));
            for ch in rem.chars() {
                if ch == '\n' {
                    self.pending_cr = false;
                    self.commit_partial_line();
                } else if ch == '\r' {
                    self.pending_cr = true;
                } else {
                    if self.pending_cr {
                        self.log_partial.clear();
                        self.log_partial_truncated = false;
                        self.pending_cr = false;
                    }
                    if self.log_partial.len() + ch.len_utf8() <= MAX_LINE_BYTES {
                        self.log_partial.push(ch);
                    } else {
                        self.log_partial_truncated = true;
                    }
                }
            }
        }
    }

    fn total_lines_count(&self) -> usize {
        self.dropped_lines + self.log_lines.len() + usize::from(!self.log_partial.is_empty())
    }

    fn read_log_page(&self, offset: usize, limit: usize) -> (Vec<String>, usize, usize, bool) {
        let total = self.total_lines_count();
        let lim = limit.clamp(1, 500);
        let first_available = self.dropped_lines;
        let effective_offset = offset.max(first_available);
        let rel_start = effective_offset.saturating_sub(first_available);
        let mut lines = Vec::new();
        for line in self.log_lines.iter().skip(rel_start).take(lim) {
            lines.push(line.clone());
        }
        if lines.len() < lim && !self.log_partial.is_empty() {
            let partial_idx = first_available + self.log_lines.len();
            if partial_idx >= effective_offset && partial_idx < effective_offset + lim {
                let mut partial = self.log_partial.clone();
                if self.log_partial_truncated && !partial.ends_with("... [truncated]") {
                    partial.push_str(" ... [truncated]");
                }
                lines.push(partial);
            }
        }
        let has_more = effective_offset + lines.len() < total;
        (lines, effective_offset, total, has_more)
    }

    fn drain_unread(&mut self, max_chars: usize) -> String {
        if self.read_offset >= self.buffer.len() {
            return String::new();
        }
        let bytes: Vec<u8> = self.buffer.iter().skip(self.read_offset).copied().collect();
        self.read_offset = self.buffer.len();
        let text = strip_ansi_escapes(&decode_terminal_bytes(&bytes));
        compact_terminal_output(&text, max_chars)
    }

    fn tail_text(&self) -> String {
        let len = self.buffer.len();
        let skip = len.saturating_sub(MAX_UI_TAIL_BYTES);
        let bytes: Vec<u8> = self.buffer.iter().skip(skip).copied().collect();
        strip_ansi_escapes(&decode_terminal_bytes(&bytes))
    }
}

enum SessionInput {
    PtyWriter(Arc<StdMutex<Option<Box<dyn Write + Send>>>>),
    PipeWriter(Arc<AsyncMutex<Option<tokio::process::ChildStdin>>>),
}

enum SessionKiller {
    #[cfg(windows)]
    WinConPty {
        proc_handle: Arc<std::os::windows::io::OwnedHandle>,
        con_handle: Arc<StdMutex<Option<win_conpty::PseudoConHandle>>>,
        writer: Arc<StdMutex<Option<Box<dyn Write + Send>>>>,
    },
    #[cfg(not(windows))]
    Pty(Box<dyn ChildKiller + Send + Sync>),
    TokioKill(Arc<tokio::sync::Notify>),
}

#[cfg(windows)]
fn process_creation_time_100ns(pid: u32) -> Option<i64> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if pid == 0 {
        return None;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut creation = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exit_t = creation;
        let mut kernel_t = creation;
        let mut user_t = creation;
        let ok = GetProcessTimes(h, &mut creation, &mut exit_t, &mut kernel_t, &mut user_t);
        CloseHandle(h);
        if ok == 0 {
            None
        } else {
            Some(((creation.dwHighDateTime as i64) << 32) | (creation.dwLowDateTime as u32 as i64))
        }
    }
}

#[cfg(not(windows))]
fn process_creation_time_100ns(_pid: u32) -> Option<i64> {
    None
}

#[cfg(windows)]
pub(crate) fn is_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if pid == 0 {
        return false;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let mut code: u32 = 0;
        let ok = GetExitCodeProcess(h, &mut code);
        CloseHandle(h);
        ok != 0 && code == STILL_ACTIVE as u32
    }
}

#[cfg(not(windows))]
pub(crate) fn is_pid_alive(_pid: u32) -> bool {
    false
}

#[cfg(windows)]
pub(crate) fn kill_process_tree_by_pid(root_pid: u32) -> usize {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

    if root_pid == 0 || root_pid == std::process::id() {
        return 0;
    }

    let mut children_map: HashMap<u32, Vec<u32>> = HashMap::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap != INVALID_HANDLE_VALUE && !snap.is_null() {
            let mut pe: PROCESSENTRY32W = std::mem::zeroed();
            pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            if Process32FirstW(snap, &mut pe) != 0 {
                loop {
                    children_map
                        .entry(pe.th32ParentProcessID)
                        .or_default()
                        .push(pe.th32ProcessID);
                    if Process32NextW(snap, &mut pe) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
        }
    }

    let mut to_kill: Vec<u32> = Vec::new();
    let mut visited: HashSet<u32> = HashSet::new();
    let mut queue: VecDeque<u32> = VecDeque::new();
    queue.push_back(root_pid);
    visited.insert(root_pid);
    let self_pid = std::process::id();

    while let Some(pid) = queue.pop_front() {
        if pid != self_pid {
            to_kill.push(pid);
        }
        if let Some(kids) = children_map.get(&pid) {
            for &kid in kids {
                if kid != self_pid && visited.insert(kid) {
                    queue.push_back(kid);
                }
            }
        }
    }

    // Kill leaves/children before parent so grandchildren cannot re-spawn or outlive parent.
    let mut killed = 0usize;
    for pid in to_kill.into_iter().rev() {
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !h.is_null() {
                if TerminateProcess(h, 1) != 0 {
                    killed += 1;
                }
                CloseHandle(h);
            }
        }
    }
    killed
}

#[cfg(not(windows))]
pub(crate) fn kill_process_tree_by_pid(_root_pid: u32) -> usize {
    0
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ProcessStatusInfo {
    pub session_id: u64,
    pub label: Option<String>,
    pub workspace_key: Option<String>,
    pub is_daemon: bool,
    pub pid: Option<u32>,
    pub cmd: String,
    pub workdir: String,
    pub tty: bool,
    pub alive: bool,
    pub exit_code: Option<i32>,
    pub started_at: String,
    pub total_lines: usize,
    pub total_bytes: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ProcessLogsPage {
    pub session_id: u64,
    pub alive: bool,
    pub exit_code: Option<i32>,
    pub offset: usize,
    pub returned: usize,
    pub total_lines: usize,
    pub has_more: bool,
    pub lines: Vec<String>,
}

struct SessionRecord {
    id: u64,
    label: Option<String>,
    workspace_key: Option<String>,
    is_daemon: bool,
    pid: Option<u32>,
    cmd: String,
    workdir: String,
    tty: bool,
    started_at: String,
    output: Arc<StdMutex<SessionOutput>>,
    notify: Arc<Notify>,
    input: SessionInput,
    killer: Option<SessionKiller>,
    job: Arc<StdMutex<Option<WindowsJob>>>,
}

fn terminate_detached(
    killer: Option<SessionKiller>,
    job: Arc<StdMutex<Option<WindowsJob>>>,
    pid: Option<u32>,
) {
    if let Some(p) = pid {
        let _ = kill_process_tree_by_pid(p);
    }
    if let Some(k) = killer {
        match k {
            #[cfg(windows)]
            SessionKiller::WinConPty {
                proc_handle,
                con_handle,
                writer,
            } => {
                use std::os::windows::io::AsRawHandle;
                unsafe {
                    windows_sys::Win32::System::Threading::TerminateProcess(
                        proc_handle.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
                        1,
                    );
                }
                if let Ok(mut g) = job.lock() {
                    g.take();
                }
                if let Ok(mut g) = con_handle.lock() {
                    g.take();
                }
                if let Ok(mut g) = writer.try_lock() {
                    g.take();
                }
            }
            #[cfg(not(windows))]
            SessionKiller::Pty(mut k) => {
                let _ = k.kill();
            }
            SessionKiller::TokioKill(n) => n.notify_one(),
        }
    }
    if let Ok(mut g) = job.lock() {
        g.take();
    }
}

impl SessionRecord {
    fn take_termination_parts(
        &mut self,
    ) -> (Option<SessionKiller>, Arc<StdMutex<Option<WindowsJob>>>, Option<u32>) {
        if let Ok(mut out) = self.output.lock() {
            out.alive = false;
        }
        (self.killer.take(), Arc::clone(&self.job), self.pid.take())
    }
}

impl Drop for SessionRecord {
    fn drop(&mut self) {
        let alive = self.output.lock().map(|g| g.alive).unwrap_or(false);
        if alive || self.killer.is_some() {
            let (killer, job, pid) = self.take_termination_parts();
            if killer.is_some() || pid.is_some() {
                terminate_detached(killer, job, pid);
            }
        }
    }
}

pub struct ExecResult {
    pub session_id: u64,
    pub output: String,
    pub alive: bool,
    pub exit_code: Option<i32>,
}

pub struct PtyManager {
    next_id: AtomicU64,
    sessions: Arc<AsyncMutex<HashMap<u64, SessionRecord>>>,
    notifier: UiNotifier,
    db: OnceLock<Arc<Database>>,
}

impl PtyManager {
    pub fn new(on_update: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        Self {
            next_id: AtomicU64::new(1),
            sessions: Arc::new(AsyncMutex::new(HashMap::new())),
            notifier: UiNotifier::new(on_update),
            db: OnceLock::new(),
        }
    }

    pub fn attach_db(&self, db: Arc<Database>) {
        let _ = self.db.set(db);
    }

    fn record_pid_started(
        &self,
        pid: Option<u32>,
        workspace_key: Option<&str>,
        label: Option<&str>,
        cmd: &str,
    ) {
        let (Some(db), Some(p)) = (self.db.get(), pid) else {
            return;
        };
        let ctime = process_creation_time_100ns(p).unwrap_or(0);
        let _ = db.upsert_managed_process(p, ctime, workspace_key, label, cmd);
    }

    fn record_pid_stopped(&self, pid: Option<u32>) {
        let (Some(db), Some(p)) = (self.db.get(), pid) else {
            return;
        };
        let _ = db.remove_managed_process(p);
    }

    async fn prepare_session_slot(&self) -> anyhow::Result<()> {
        let (evicted_parts, live_count) = {
            let mut map = self.sessions.lock().await;
            let mut dead_ids: Vec<(u64, bool)> = map
                .iter()
                .filter_map(|(id, rec)| {
                    let alive = rec.output.lock().map(|g| g.alive).unwrap_or(false);
                    if alive { None } else { Some((*id, true)) }
                })
                .collect();
            dead_ids.sort_by_key(|(id, _)| *id);
            let mut parts = Vec::new();
            // Prune finished sessions proactively once map exceeds half capacity or when full.
            if map.len() >= MAX_ACTIVE_SESSIONS {
                for (id, _) in dead_ids {
                    if map.len() < MAX_ACTIVE_SESSIONS {
                        break;
                    }
                    if let Some(mut rec) = map.remove(&id) {
                        parts.push(rec.take_termination_parts());
                    }
                }
            }
            let live = map
                .values()
                .filter(|rec| rec.output.lock().map(|g| g.alive).unwrap_or(false))
                .count();
            (parts, live)
        };
        for &(_, _, pid) in &evicted_parts {
            self.record_pid_stopped(pid);
        }
        if !evicted_parts.is_empty() {
            let _ = tokio::task::spawn_blocking(move || {
                for (killer, job, pid) in evicted_parts {
                    terminate_detached(killer, job, pid);
                }
            })
            .await;
        }
        if live_count >= MAX_ACTIVE_SESSIONS {
            return Err(anyhow::anyhow!(
                "Limite de {MAX_ACTIVE_SESSIONS} sessoes de processo ativas atingido. Encerre sessoes via process_manage(action='kill') ou cleanup_orphans."
            ));
        }
        Ok(())
    }

    pub async fn exec_command(
        &self,
        cmd: &str,
        workdir: &Path,
        tty: bool,
        yield_time_ms: u64,
        shell: Option<&str>,
        max_chars: usize,
    ) -> anyhow::Result<ExecResult> {
        self.exec_command_tagged(cmd, workdir, tty, yield_time_ms, shell, max_chars, false, None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn exec_command_tagged(
        &self,
        cmd: &str,
        workdir: &Path,
        tty: bool,
        yield_time_ms: u64,
        shell: Option<&str>,
        max_chars: usize,
        is_daemon: bool,
        label: Option<String>,
    ) -> anyhow::Result<ExecResult> {
        self.prepare_session_slot().await?;
        let session_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let workdir_str = workdir.to_string_lossy().to_string();

        if tty {
            self.spawn_pty_session(session_id, cmd, workdir, &workdir_str, shell, is_daemon, label)
                .await?;
        } else {
            self.spawn_pipe_session(session_id, cmd, workdir, &workdir_str, shell, is_daemon, label)
                .await?;
        }

        self.notifier.notify(true);

        self.collect_output(session_id, yield_time_ms.clamp(100, 30_000), max_chars)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn spawn_pty_session(
        &self,
        session_id: u64,
        cmd: &str,
        workdir: &Path,
        workdir_str: &str,
        shell: Option<&str>,
        is_daemon: bool,
        label: Option<String>,
    ) -> anyhow::Result<()> {
        let invocation = build_shell_invocation(cmd, shell);
        let ws_key = Some(normalize_workspace_key(workdir_str));

        #[cfg(windows)]
        {
            let exe_clone = invocation.exe.clone();
            let args_clone = invocation.args.clone();
            let raw_cmd = invocation.raw_cmd_line_arg;
            let workdir_clone = workdir.to_path_buf();
            let extra_env_clone = invocation.extra_env.clone();
            let spawned = tokio::task::spawn_blocking(move || {
                let mut env_overrides = child_env_overrides();
                env_overrides.extend(extra_env_clone);
                win_conpty::spawn_conpty(
                    &exe_clone,
                    &args_clone,
                    raw_cmd,
                    &workdir_clone,
                    &env_overrides,
                    120,
                    32,
                )
            })
            .await??;

            let output = Arc::new(StdMutex::new(SessionOutput::new(1)));
            let notify = Arc::new(Notify::new());
            let writer_arc: Arc<StdMutex<Option<Box<dyn Write + Send>>>> =
                Arc::new(StdMutex::new(Some(Box::new(spawned.writer))));
            let proc_handle = Arc::new(spawned.proc_handle);
            let pid = {
                use std::os::windows::io::AsRawHandle;
                let p = unsafe {
                    windows_sys::Win32::System::Threading::GetProcessId(
                        proc_handle.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
                    )
                };
                if p == 0 { None } else { Some(p) }
            };
            let con_handle = Arc::new(StdMutex::new(Some(spawned.con_handle)));
            let job_arc = Arc::new(StdMutex::new(spawned.job));

            self.record_pid_started(pid, ws_key.as_deref(), label.as_deref(), cmd);

            let record = SessionRecord {
                id: session_id,
                label,
                workspace_key: ws_key,
                is_daemon,
                pid,
                cmd: cmd.to_string(),
                workdir: workdir_str.to_string(),
                tty: true,
                started_at: Utc::now().to_rfc3339(),
                output: Arc::clone(&output),
                notify: Arc::clone(&notify),
                input: SessionInput::PtyWriter(Arc::clone(&writer_arc)),
                killer: Some(SessionKiller::WinConPty {
                    proc_handle: Arc::clone(&proc_handle),
                    con_handle: Arc::clone(&con_handle),
                    writer: Arc::clone(&writer_arc),
                }),
                job: Arc::clone(&job_arc),
            };

            {
                let mut map = self.sessions.lock().await;
                map.insert(session_id, record);
            }

            let out_reader = Arc::clone(&output);
            let notify_reader = Arc::clone(&notify);
            let notifier_reader = self.notifier.clone();
            let mut reader = spawned.reader;
            tokio::task::spawn_blocking(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Ok(mut guard) = out_reader.lock() {
                                guard.push_bytes(&buf[..n]);
                            }
                            notify_reader.notify_waiters();
                            notifier_reader.notify(false);
                        }
                        Err(_) => break,
                    }
                }
                if let Ok(mut guard) = out_reader.lock() {
                    guard.readers_alive = guard.readers_alive.saturating_sub(1);
                    if guard.readers_alive == 0 {
                        guard.flush_pending();
                    }
                }
                notify_reader.notify_waiters();
                notifier_reader.notify(true);
            });

            let out_wait = Arc::clone(&output);
            let notify_wait = Arc::clone(&notify);
            let notifier_wait = self.notifier.clone();
            let writer_wait = Arc::clone(&writer_arc);
            let job_wait = Arc::clone(&job_arc);
            let db_wait = self.db.get().cloned();
            tokio::task::spawn_blocking(move || {
                let exit_code = win_conpty::wait_process_exit(&proc_handle);
                // Close PseudoConsole and job before writer so blocked WriteFile unblocks without deadlock.
                if let Ok(mut guard) = con_handle.lock() {
                    guard.take();
                }
                if let Ok(mut guard) = job_wait.lock() {
                    guard.take();
                }
                if let Ok(mut guard) = writer_wait.try_lock() {
                    guard.take();
                }
                if let (Some(db), Some(p)) = (&db_wait, pid) {
                    let _ = db.remove_managed_process(p);
                }
                if let Ok(mut guard) = out_wait.lock() {
                    guard.alive = false;
                    guard.exit_code = exit_code;
                    if guard.readers_alive == 0 {
                        guard.flush_pending();
                    }
                }
                notify_wait.notify_waiters();
                notifier_wait.notify(true);
            });

            Ok(())
        }

        #[cfg(not(windows))]
        {
            let pty_system = native_pty_system();
            let pair = pty_system.openpty(PtySize {
                rows: 32,
                cols: 120,
                pixel_width: 0,
                pixel_height: 0,
            })?;

            let mut cmd_builder = CommandBuilder::new(invocation.exe);
            cmd_builder.args(invocation.args);
            cmd_builder.cwd(workdir);
            for (k, v) in child_env_overrides() {
                cmd_builder.env(k, v);
            }
            for (k, v) in invocation.extra_env {
                cmd_builder.env(k, v);
            }

            let mut child = pair.slave.spawn_command(cmd_builder)?;
            drop(pair.slave);

            let job = WindowsJob::new().ok();
            if let (Some(j), Some(pid)) = (&job, child.process_id()) {
                let _ = j.assign_pid(pid);
            }

            let killer = child.clone_killer();
            let mut reader = pair.master.try_clone_reader()?;
            let writer = pair.master.take_writer()?;

            let output = Arc::new(StdMutex::new(SessionOutput::new(1)));
            let notify = Arc::new(Notify::new());
            let writer_arc: Arc<StdMutex<Option<Box<dyn Write + Send>>>> =
                Arc::new(StdMutex::new(Some(writer)));
            let master_arc = Arc::new(StdMutex::new(Some(pair.master)));

            let record = SessionRecord {
                id: session_id,
                label,
                is_daemon,
                pid: None,
                cmd: cmd.to_string(),
                workdir: workdir_str.to_string(),
                tty: true,
                started_at: Utc::now().to_rfc3339(),
                output: Arc::clone(&output),
                notify: Arc::clone(&notify),
                input: SessionInput::PtyWriter(Arc::clone(&writer_arc)),
                killer: Some(SessionKiller::Pty(killer)),
                job: Arc::new(StdMutex::new(job)),
            };

            {
                let mut map = self.sessions.lock().await;
                map.insert(session_id, record);
            }

            let out_reader = Arc::clone(&output);
            let notify_reader = Arc::clone(&notify);
            let on_update_reader = self.on_update.clone();
            tokio::task::spawn_blocking(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Ok(mut guard) = out_reader.lock() {
                                guard.push_bytes(&buf[..n]);
                            }
                            notify_reader.notify_waiters();
                            if let Some(cb) = &on_update_reader {
                                cb();
                            }
                        }
                        Err(_) => break,
                    }
                }
                if let Ok(mut guard) = out_reader.lock() {
                    guard.readers_alive = guard.readers_alive.saturating_sub(1);
                }
                notify_reader.notify_waiters();
            });

            let out_wait = Arc::clone(&output);
            let notify_wait = Arc::clone(&notify);
            let on_update_wait = self.on_update.clone();
            tokio::task::spawn_blocking(move || {
                let exit_code = match child.wait() {
                    Ok(status) => Some(status.exit_code() as i32),
                    Err(_) => None,
                };
                if let Ok(mut guard) = writer_arc.lock() {
                    guard.take();
                }
                if let Ok(mut guard) = master_arc.lock() {
                    guard.take();
                }
                if let Ok(mut guard) = out_wait.lock() {
                    guard.alive = false;
                    guard.exit_code = exit_code;
                }
                notify_wait.notify_waiters();
                if let Some(cb) = &on_update_wait {
                    cb();
                }
            });

            Ok(())
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn spawn_pipe_session(
        &self,
        session_id: u64,
        cmd: &str,
        workdir: &Path,
        workdir_str: &str,
        shell: Option<&str>,
        is_daemon: bool,
        label: Option<String>,
    ) -> anyhow::Result<()> {
        let invocation = build_shell_invocation(cmd, shell);
        let ws_key = Some(normalize_workspace_key(workdir_str));
        let env_overrides = tokio::task::spawn_blocking(child_env_overrides)
            .await
            .unwrap_or_default();

        let mut command = tokio::process::Command::new(&invocation.exe);
        #[cfg(windows)]
        if invocation.raw_cmd_line_arg && !invocation.args.is_empty() {
            let last_idx = invocation.args.len() - 1;
            for flag in &invocation.args[..last_idx] {
                command.as_std_mut().raw_arg(flag);
            }
            command
                .as_std_mut()
                .raw_arg(format!("\"{}\"", invocation.args[last_idx]));
        } else {
            command.args(&invocation.args);
        }
        #[cfg(not(windows))]
        command.args(&invocation.args);

        command
            .current_dir(workdir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        for (k, v) in env_overrides {
            command.env(k, v);
        }
        for (k, v) in &invocation.extra_env {
            command.env(k, v);
        }

        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);

        let mut child = command.spawn()?;
        let pid = child.id();
        let job = WindowsJob::new().ok();
        if let (Some(j), Some(pid)) = (&job, pid) {
            let _ = j.assign_pid(pid);
        }
        self.record_pid_started(pid, ws_key.as_deref(), label.as_deref(), cmd);

        let stdin = Arc::new(AsyncMutex::new(child.stdin.take()));
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let kill_signal = Arc::new(Notify::new());

        let stream_count = u8::from(stdout.is_some()) + u8::from(stderr.is_some());
        let output = Arc::new(StdMutex::new(SessionOutput::new(stream_count)));
        let notify = Arc::new(Notify::new());
        let job_arc = Arc::new(StdMutex::new(job));

        let record = SessionRecord {
            id: session_id,
            label,
            workspace_key: ws_key,
            is_daemon,
            pid,
            cmd: cmd.to_string(),
            workdir: workdir_str.to_string(),
            tty: false,
            started_at: Utc::now().to_rfc3339(),
            output: Arc::clone(&output),
            notify: Arc::clone(&notify),
            input: SessionInput::PipeWriter(Arc::clone(&stdin)),
            killer: Some(SessionKiller::TokioKill(Arc::clone(&kill_signal))),
            job: Arc::clone(&job_arc),
        };

        {
            let mut map = self.sessions.lock().await;
            map.insert(session_id, record);
        }

        if let Some(mut out_stream) = stdout {
            let out_arc = Arc::clone(&output);
            let notify_arc = Arc::clone(&notify);
            let notifier_arc = self.notifier.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = out_stream.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut guard) = out_arc.lock() {
                        guard.push_bytes(&buf[..n]);
                    }
                    notify_arc.notify_waiters();
                    notifier_arc.notify(false);
                }
                if let Ok(mut guard) = out_arc.lock() {
                    guard.readers_alive = guard.readers_alive.saturating_sub(1);
                    if guard.readers_alive == 0 {
                        guard.flush_pending();
                    }
                }
                notify_arc.notify_waiters();
            });
        }

        if let Some(mut err_stream) = stderr {
            let out_arc = Arc::clone(&output);
            let notify_arc = Arc::clone(&notify);
            let notifier_arc = self.notifier.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = err_stream.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut guard) = out_arc.lock() {
                        guard.push_bytes(&buf[..n]);
                    }
                    notify_arc.notify_waiters();
                    notifier_arc.notify(false);
                }
                if let Ok(mut guard) = out_arc.lock() {
                    guard.readers_alive = guard.readers_alive.saturating_sub(1);
                    if guard.readers_alive == 0 {
                        guard.flush_pending();
                    }
                }
                notify_arc.notify_waiters();
            });
        }

        let out_wait = Arc::clone(&output);
        let notify_wait = Arc::clone(&notify);
        let notifier_wait = self.notifier.clone();
        let job_wait = Arc::clone(&job_arc);
        let stdin_wait = Arc::clone(&stdin);
        let db_wait = self.db.get().cloned();
        tokio::spawn(async move {
            let exit_code = tokio::select! {
                res = child.wait() => res.ok().and_then(|s| s.code()),
                _ = kill_signal.notified() => {
                    if let Some(p) = pid {
                        let _ = kill_process_tree_by_pid(p);
                    }
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    None
                }
            };
            if let Ok(mut g) = job_wait.lock() {
                g.take();
            }
            {
                let mut sg = stdin_wait.lock().await;
                sg.take();
            }
            if let (Some(db), Some(p)) = (&db_wait, pid) {
                let _ = db.remove_managed_process(p);
            }
            if let Ok(mut guard) = out_wait.lock() {
                guard.alive = false;
                guard.exit_code = exit_code;
                if guard.readers_alive == 0 {
                    guard.flush_pending();
                }
            }
            notify_wait.notify_waiters();
            notifier_wait.notify(true);
        });

        Ok(())
    }

    pub async fn write_stdin(
        &self,
        session_id: u64,
        chars: &str,
        yield_time_ms: u64,
        max_chars: usize,
    ) -> anyhow::Result<ExecResult> {
        let input_handle = {
            let map = self.sessions.lock().await;
            let rec = map
                .get(&session_id)
                .ok_or_else(|| anyhow::anyhow!("Sessao #{session_id} nao encontrada"))?;
            match &rec.input {
                SessionInput::PtyWriter(w) => SessionInput::PtyWriter(Arc::clone(w)),
                SessionInput::PipeWriter(w) => SessionInput::PipeWriter(Arc::clone(w)),
            }
        };

        if !chars.is_empty() {
            match input_handle {
                SessionInput::PtyWriter(w) => {
                    #[cfg(windows)]
                    let data = chars.replace("\r\n", "\r").replace('\n', "\r").into_bytes();
                    #[cfg(not(windows))]
                    let data = chars.as_bytes().to_vec();
                    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                        let mut guard = w.lock().map_err(|_| anyhow::anyhow!("pty writer lock"))?;
                        let writer = guard
                            .as_mut()
                            .ok_or_else(|| anyhow::anyhow!("Stdin encerrado na sessao #{session_id}"))?;
                        writer.write_all(&data)?;
                        writer.flush()?;
                        Ok(())
                    })
                    .await??;
                }
                SessionInput::PipeWriter(w) => {
                    use tokio::io::AsyncWriteExt;
                    let mut guard = w.lock().await;
                    if let Some(stdin) = guard.as_mut() {
                        stdin.write_all(chars.as_bytes()).await?;
                        stdin.flush().await?;
                    } else {
                        return Err(anyhow::anyhow!("Stdin encerrado na sessao #{session_id}"));
                    }
                }
            }
        }

        self.collect_output(session_id, yield_time_ms.clamp(100, 30_000), max_chars)
            .await
    }

    async fn collect_output(
        &self,
        session_id: u64,
        yield_time_ms: u64,
        max_chars: usize,
    ) -> anyhow::Result<ExecResult> {
        let (output, notify, is_tty) = {
            let map = self.sessions.lock().await;
            let rec = map
                .get(&session_id)
                .ok_or_else(|| anyhow::anyhow!("Sessao #{session_id} nao encontrada"))?;
            (Arc::clone(&rec.output), Arc::clone(&rec.notify), rec.tty)
        };

        let deadline = Instant::now() + Duration::from_millis(yield_time_ms);
        let mut exit_drain_deadline: Option<Instant> = None;
        loop {
            let (alive, readers_alive) = output
                .lock()
                .map(|g| (g.alive, g.readers_alive))
                .unwrap_or((false, 0));
            if !alive && readers_alive == 0 {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            if !alive {
                let drain_cap = if is_tty { 60 } else { 15 };
                let drain_until = *exit_drain_deadline
                    .get_or_insert_with(|| now + Duration::from_millis(drain_cap));
                if now >= drain_until {
                    break;
                }
                let step = drain_until
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(5));
                let _ = tokio::time::timeout(step, notify.notified()).await;
            } else {
                let remaining = deadline.saturating_duration_since(now);
                let _ = tokio::time::timeout(remaining.min(Duration::from_millis(120)), notify.notified()).await;
            }
        }

        let mut guard = output.lock().map_err(|_| anyhow::anyhow!("output lock"))?;
        let text = guard.drain_unread(max_chars);
        Ok(ExecResult {
            session_id,
            output: text,
            alive: guard.alive,
            exit_code: guard.exit_code,
        })
    }

    pub async fn kill_session(&self, session_id: u64) -> anyhow::Result<()> {
        let parts = {
            let mut map = self.sessions.lock().await;
            let rec = map
                .get_mut(&session_id)
                .ok_or_else(|| anyhow::anyhow!("Sessao #{session_id} nao encontrada"))?;
            rec.take_termination_parts()
        };
        self.record_pid_stopped(parts.2);
        let _ = tokio::task::spawn_blocking(move || terminate_detached(parts.0, parts.1, parts.2))
            .await;
        self.notifier.notify(true);
        Ok(())
    }

    pub async fn clear_finished(&self) -> usize {
        let removed_parts: Vec<_> = {
            let mut map = self.sessions.lock().await;
            let to_remove: Vec<u64> = map
                .iter()
                .filter_map(|(id, rec)| {
                    let alive = rec.output.lock().map(|g| g.alive).unwrap_or(false);
                    if alive { None } else { Some(*id) }
                })
                .collect();
            let mut parts = Vec::with_capacity(to_remove.len());
            for id in to_remove {
                if let Some(mut rec) = map.remove(&id) {
                    parts.push(rec.take_termination_parts());
                }
            }
            parts
        };
        let count = removed_parts.len();
        for &(_, _, pid) in &removed_parts {
            self.record_pid_stopped(pid);
        }
        if count > 0 {
            let _ = tokio::task::spawn_blocking(move || {
                for (killer, job, pid) in removed_parts {
                    terminate_detached(killer, job, pid);
                }
            })
            .await;
            self.notifier.notify(true);
        }
        count
    }

    pub async fn list_sessions(&self) -> Vec<PtySessionInfo> {
        let (evicted_parts, out) = {
            let mut map = self.sessions.lock().await;
            let mut finished_ids: Vec<u64> = map
                .iter()
                .filter_map(|(id, rec)| {
                    let alive = rec.output.lock().map(|g| g.alive).unwrap_or(false);
                    if alive { None } else { Some(*id) }
                })
                .collect();
            finished_ids.sort_unstable_by(|a, b| b.cmp(a));
            let mut evicted = Vec::new();
            for old_id in finished_ids.into_iter().skip(5) {
                if let Some(mut rec) = map.remove(&old_id) {
                    evicted.push(rec.take_termination_parts());
                }
            }

            let mut out: Vec<PtySessionInfo> = map
                .values()
                .map(|rec| {
                    let (alive, exit_code, tail) = rec
                        .output
                        .lock()
                        .map(|g| (g.alive, g.exit_code, g.tail_text()))
                        .unwrap_or((false, None, String::new()));
                    PtySessionInfo {
                        session_id: rec.id,
                        cmd: rec.cmd.clone(),
                        workdir: rec.workdir.clone(),
                        tty: rec.tty,
                        alive,
                        exit_code,
                        started_at: rec.started_at.clone(),
                        output_tail: tail,
                    }
                })
                .collect();
            out.sort_by(|a, b| b.session_id.cmp(&a.session_id));
            (evicted, out)
        };
        for &(_, _, pid) in &evicted_parts {
            self.record_pid_stopped(pid);
        }
        if !evicted_parts.is_empty() {
            tokio::task::spawn_blocking(move || {
                for (killer, job, pid) in evicted_parts {
                    terminate_detached(killer, job, pid);
                }
            });
        }
        out
    }

    pub async fn list_processes(&self) -> Vec<ProcessStatusInfo> {
        let map = self.sessions.lock().await;
        let mut out: Vec<ProcessStatusInfo> = map
            .values()
            .map(|rec| {
                let (alive, exit_code, total_lines, total_bytes) = rec
                    .output
                    .lock()
                    .map(|g| (g.alive, g.exit_code, g.total_lines_count(), g.total_written))
                    .unwrap_or((false, None, 0, 0));
                ProcessStatusInfo {
                    session_id: rec.id,
                    label: rec.label.clone(),
                    workspace_key: rec.workspace_key.clone(),
                    is_daemon: rec.is_daemon,
                    pid: rec.pid,
                    cmd: rec.cmd.clone(),
                    workdir: rec.workdir.clone(),
                    tty: rec.tty,
                    alive,
                    exit_code,
                    started_at: rec.started_at.clone(),
                    total_lines,
                    total_bytes,
                }
            })
            .collect();
        out.sort_by(|a, b| b.session_id.cmp(&a.session_id));
        out
    }

    pub async fn session_status(&self, session_id: u64) -> anyhow::Result<ProcessStatusInfo> {
        let map = self.sessions.lock().await;
        let rec = map
            .get(&session_id)
            .ok_or_else(|| anyhow::anyhow!("Sessao #{session_id} nao encontrada"))?;
        let (alive, exit_code, total_lines, total_bytes) = rec
            .output
            .lock()
            .map(|g| (g.alive, g.exit_code, g.total_lines_count(), g.total_written))
            .unwrap_or((false, None, 0, 0));
        Ok(ProcessStatusInfo {
            session_id: rec.id,
            label: rec.label.clone(),
            workspace_key: rec.workspace_key.clone(),
            is_daemon: rec.is_daemon,
            pid: rec.pid,
            cmd: rec.cmd.clone(),
            workdir: rec.workdir.clone(),
            tty: rec.tty,
            alive,
            exit_code,
            started_at: rec.started_at.clone(),
            total_lines,
            total_bytes,
        })
    }

    pub async fn find_live_by_label(&self, label: &str) -> Option<ProcessStatusInfo> {
        let map = self.sessions.lock().await;
        map.values().find_map(|rec| {
            if rec.label.as_deref() != Some(label) {
                return None;
            }
            let (alive, exit_code, total_lines, total_bytes) = rec
                .output
                .lock()
                .map(|g| (g.alive, g.exit_code, g.total_lines_count(), g.total_written))
                .unwrap_or((false, None, 0, 0));
            if !alive {
                return None;
            }
            if let Some(p) = rec.pid {
                if !is_pid_alive(p) {
                    return None;
                }
            }
            Some(ProcessStatusInfo {
                session_id: rec.id,
                label: rec.label.clone(),
                workspace_key: rec.workspace_key.clone(),
                is_daemon: rec.is_daemon,
                pid: rec.pid,
                cmd: rec.cmd.clone(),
                workdir: rec.workdir.clone(),
                tty: rec.tty,
                alive,
                exit_code,
                started_at: rec.started_at.clone(),
                total_lines,
                total_bytes,
            })
        })
    }

    pub async fn session_logs(
        &self,
        session_id: u64,
        offset: usize,
        limit: usize,
    ) -> anyhow::Result<ProcessLogsPage> {
        let map = self.sessions.lock().await;
        let rec = map
            .get(&session_id)
            .ok_or_else(|| anyhow::anyhow!("Sessao #{session_id} nao encontrada"))?;
        let guard = rec
            .output
            .lock()
            .map_err(|_| anyhow::anyhow!("output lock"))?;
        let (lines, effective_offset, total_lines, has_more) = guard.read_log_page(offset, limit);
        Ok(ProcessLogsPage {
            session_id,
            alive: guard.alive,
            exit_code: guard.exit_code,
            offset: effective_offset,
            returned: lines.len(),
            total_lines,
            has_more,
            lines,
        })
    }

    /// Terminates only sessions matching the exact label (e.g. a subproject's dev server) without touching unrelated processes.
    pub async fn kill_by_label(&self, label: &str) -> usize {
        let items: Vec<_> = {
            let mut map = self.sessions.lock().await;
            map.values_mut()
                .filter(|rec| rec.label.as_deref() == Some(label))
                .map(|rec| rec.take_termination_parts())
                .collect()
        };
        let count = items.len();
        for &(_, _, pid) in &items {
            self.record_pid_stopped(pid);
        }
        if count > 0 {
            let _ = tokio::task::spawn_blocking(move || {
                for (killer, job, pid) in items {
                    terminate_detached(killer, job, pid);
                }
            })
            .await;
            self.notifier.notify(true);
        }
        count
    }

    /// Safely reaps exited/orphaned sessions and verified crash-orphan PIDs without touching any active session.
    pub async fn cleanup_orphans(&self) -> usize {
        self.cleanup_orphans_for_workspace(None).await
    }

    pub async fn cleanup_orphans_for_workspace(&self, workspace_key: Option<&str>) -> usize {
        let (finished_parts, live_pids) = {
            let mut map = self.sessions.lock().await;
            let mut dead_ids: Vec<u64> = Vec::new();
            let mut active_pids: HashSet<u32> = HashSet::new();
            for (id, rec) in map.iter() {
                if let Some(wk) = workspace_key {
                    if rec.workspace_key.as_deref() != Some(wk) {
                        if let Some(p) = rec.pid {
                            active_pids.insert(p);
                        }
                        continue;
                    }
                }
                let mut is_alive = rec.output.lock().map(|g| g.alive).unwrap_or(false);
                if is_alive {
                    if let Some(p) = rec.pid {
                        if !is_pid_alive(p) {
                            if let Ok(mut g) = rec.output.lock() {
                                g.alive = false;
                            }
                            is_alive = false;
                        }
                    }
                }
                if !is_alive {
                    dead_ids.push(*id);
                } else if let Some(p) = rec.pid {
                    active_pids.insert(p);
                }
            }
            let mut parts = Vec::with_capacity(dead_ids.len());
            for id in dead_ids {
                if let Some(mut rec) = map.remove(&id) {
                    parts.push(rec.take_termination_parts());
                }
            }
            (parts, active_pids)
        };

        let mut count = finished_parts.len();
        for &(_, _, pid) in &finished_parts {
            self.record_pid_stopped(pid);
        }
        if !finished_parts.is_empty() {
            let _ = tokio::task::spawn_blocking(move || {
                for (killer, job, pid) in finished_parts {
                    terminate_detached(killer, job, pid);
                }
            })
            .await;
        }

        // Check persistent managed_processes DB rows for crash-orphaned child trees.
        if let Some(db) = self.db.get() {
            if let Ok(rows) = db.list_managed_processes() {
                let mut pids_to_kill = Vec::new();
                let mut pids_to_forget = Vec::new();
                for (db_pid, db_ctime, db_ws, _, _) in rows {
                    if live_pids.contains(&db_pid) {
                        continue;
                    }
                    if let Some(wk) = workspace_key {
                        if db_ws.as_deref() != Some(wk) {
                            continue;
                        }
                    }
                    match process_creation_time_100ns(db_pid) {
                        Some(cur_ctime) if cur_ctime == db_ctime && db_ctime != 0 => {
                            pids_to_kill.push(db_pid);
                        }
                        _ => {
                            // Dead process or PID reused by OS for unrelated process: only drop stale DB record.
                            pids_to_forget.push(db_pid);
                        }
                    }
                }
                for p in pids_to_forget {
                    let _ = db.remove_managed_process(p);
                }
                if !pids_to_kill.is_empty() {
                    let kill_list = pids_to_kill.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        for p in kill_list {
                            let _ = kill_process_tree_by_pid(p);
                        }
                    })
                    .await;
                    for p in pids_to_kill {
                        let _ = db.remove_managed_process(p);
                        count += 1;
                    }
                }
            }
        }

        if count > 0 {
            self.notifier.notify(true);
        }
        count
    }

    pub async fn shutdown_all(&self) {
        let items: Vec<_> = {
            let mut map = self.sessions.lock().await;
            map.values_mut()
                .map(|rec| rec.take_termination_parts())
                .collect()
        };
        for &(_, _, pid) in &items {
            self.record_pid_stopped(pid);
        }
        let _ = tokio::task::spawn_blocking(move || {
            for (killer, job, pid) in items {
                terminate_detached(killer, job, pid);
            }
        })
        .await;
    }
}

/// Returns environment variable overrides applied to every spawned PTY and Pipe child.
fn child_env_overrides() -> Vec<(&'static str, String)> {
    let mut vars = vec![
        ("PYTHONUTF8", "1".to_string()),
        ("PYTHONIOENCODING", "utf-8".to_string()),
    ];
    if let Some(path) = resolved_python_env_path() {
        vars.push(("PATH", path));
    }
    vars
}

/// Resolves and caches a `PATH` value with real Python directories placed ahead of `WindowsApps`.
pub(crate) fn resolved_python_env_path() -> Option<String> {
    static PYTHON_ENV_PATH: OnceLock<Option<String>> = OnceLock::new();
    PYTHON_ENV_PATH
        .get_or_init(discover_python_env_path)
        .clone()
}

#[cfg(not(windows))]
fn discover_python_env_path() -> Option<String> {
    None
}

#[cfg(windows)]
fn discover_python_env_path() -> Option<String> {
    let mut prepend_dirs: Vec<String> = Vec::new();
    let mut push_unique_dir = |candidate: &Path| {
        if !candidate.is_dir() {
            return;
        }
        let s = candidate.to_string_lossy().to_string();
        if s.to_ascii_lowercase().contains("windowsapps") {
            return;
        }
        if !prepend_dirs.iter().any(|existing| existing.eq_ignore_ascii_case(&s)) {
            prepend_dirs.push(s);
        }
    };

    // 1. Ask Windows Python Launcher (`py -3`) for the active Python installation directory.
    let mut python_root: Option<std::path::PathBuf> = None;
    if let Ok(out) = std::process::Command::new("py")
        .args(["-3", "-c", "import sys,os;print(os.path.dirname(sys.executable))"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        if out.status.success() {
            let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let candidate = std::path::PathBuf::from(&raw);
            if !raw.is_empty()
                && !raw.to_ascii_lowercase().contains("windowsapps")
                && candidate.join("python.exe").is_file()
            {
                python_root = Some(candidate);
            }
        }
    }

    // 2. Fallback: scan `%LOCALAPPDATA%\Programs\Python\Python*` (newest version first).
    if python_root.is_none() {
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            let programs_python = Path::new(&local_app_data).join("Programs").join("Python");
            if let Ok(entries) = std::fs::read_dir(programs_python) {
                let mut candidates: Vec<std::path::PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .map(|n| n.to_ascii_lowercase().starts_with("python"))
                            .unwrap_or(false)
                            && p.join("python.exe").is_file()
                    })
                    .collect();
                candidates.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
                python_root = candidates.into_iter().next();
            }
        }
    }

    if let Some(root) = python_root {
        push_unique_dir(&root);
        push_unique_dir(&root.join("Scripts"));
    }

    // 3. Include `%LOCALAPPDATA%\Python\bin` when present (provides `python3.exe` / `pip3.exe`).
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let py_bin = Path::new(&local_app_data).join("Python").join("bin");
        if py_bin.join("python.exe").is_file() || py_bin.join("python3.exe").is_file() {
            push_unique_dir(&py_bin);
        }
    }

    if prepend_dirs.is_empty() {
        return None;
    }

    let current_path = std::env::var("PATH").unwrap_or_default();
    let existing: Vec<String> = current_path
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();

    let insert_at = existing
        .iter()
        .position(|p| p.to_ascii_lowercase().contains("windowsapps"))
        .unwrap_or(0);

    let mut combined: Vec<String> = Vec::with_capacity(existing.len() + prepend_dirs.len());
    for entry in existing.iter().take(insert_at) {
        if !combined.iter().any(|c| c.eq_ignore_ascii_case(entry)) {
            combined.push(entry.clone());
        }
    }
    for dir in &prepend_dirs {
        if !combined.iter().any(|c| c.eq_ignore_ascii_case(dir)) {
            combined.push(dir.clone());
        }
    }
    for entry in existing.iter().skip(insert_at) {
        if !combined.iter().any(|c| c.eq_ignore_ascii_case(entry)) {
            combined.push(entry.clone());
        }
    }

    Some(combined.join(";"))
}

#[cfg(windows)]
mod win_conpty {
    use std::collections::BTreeMap;
    use std::ffi::{OsStr, OsString, c_void};
    use std::fs::File;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::path::Path;
    use std::ptr;

    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, STILL_ACTIVE};
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Threading::{
        CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
        EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
        LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES,
        STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
    };

    use crate::job_object::WindowsJob;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Coord {
        x: i16,
        y: i16,
    }

    type Hpcon = *mut c_void;
    const PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE: usize = 0x0002_0016;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreatePipe(
            h_read_pipe: *mut HANDLE,
            h_write_pipe: *mut HANDLE,
            lp_pipe_attributes: *const SECURITY_ATTRIBUTES,
            n_size: u32,
        ) -> i32;
        fn CreatePseudoConsole(
            size: Coord,
            h_input: HANDLE,
            h_output: HANDLE,
            dw_flags: u32,
            ph_pc: *mut Hpcon,
        ) -> i32;
        fn ClosePseudoConsole(h_pc: Hpcon);
    }

    /// Owns an `HPCON` handle and closes it cleanly on drop so ConPTY signals pipe EOF.
    pub struct PseudoConHandle(Hpcon);

    // SAFETY: ConPTY HPCON handles are thread-safe kernel/conhost tokens closed once on drop.
    unsafe impl Send for PseudoConHandle {}
    unsafe impl Sync for PseudoConHandle {}

    impl Drop for PseudoConHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { ClosePseudoConsole(self.0) };
                self.0 = ptr::null_mut();
            }
        }
    }

    struct ProcAttrList {
        buf: Vec<usize>,
        initialized: bool,
    }

    impl ProcAttrList {
        fn with_pseudoconsole(hpc: Hpcon) -> anyhow::Result<Self> {
            unsafe {
                let mut bytes_required: usize = 0;
                InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut bytes_required);
                if bytes_required == 0 {
                    return Err(anyhow::anyhow!(
                        "InitializeProcThreadAttributeList retornou tamanho 0: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                let words = bytes_required.div_ceil(std::mem::size_of::<usize>());
                let mut buf = vec![0usize; words];
                let ptr_list = buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
                if InitializeProcThreadAttributeList(ptr_list, 1, 0, &mut bytes_required) == 0 {
                    return Err(anyhow::anyhow!(
                        "InitializeProcThreadAttributeList falhou: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                let mut list = Self {
                    buf,
                    initialized: true,
                };
                if UpdateProcThreadAttribute(
                    list.as_mut_ptr(),
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
                    hpc,
                    std::mem::size_of::<Hpcon>(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ) == 0
                {
                    return Err(anyhow::anyhow!(
                        "UpdateProcThreadAttribute falhou: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                Ok(list)
            }
        }

        fn as_mut_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
            self.buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST
        }
    }

    impl Drop for ProcAttrList {
        fn drop(&mut self) {
            if self.initialized {
                unsafe { DeleteProcThreadAttributeList(self.as_mut_ptr()) };
            }
        }
    }

    pub struct SpawnedConPty {
        pub con_handle: PseudoConHandle,
        pub proc_handle: OwnedHandle,
        pub reader: File,
        pub writer: File,
        pub job: Option<WindowsJob>,
    }

    fn create_pipe_pair() -> anyhow::Result<(OwnedHandle, OwnedHandle)> {
        unsafe {
            let mut r: HANDLE = ptr::null_mut();
            let mut w: HANDLE = ptr::null_mut();
            if CreatePipe(&mut r, &mut w, ptr::null(), 0) == 0 {
                return Err(anyhow::anyhow!(
                    "CreatePipe falhou: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok((
                OwnedHandle::from_raw_handle(r as RawHandle),
                OwnedHandle::from_raw_handle(w as RawHandle),
            ))
        }
    }

    fn resolve_exe_in_overrides(exe: &str, overrides: &[(&str, String)]) -> Option<OsString> {
        let p = Path::new(exe);
        if p.is_absolute() || exe.contains('\\') || exe.contains('/') {
            return p.is_file().then(|| OsString::from(exe));
        }
        let path_val = overrides
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
            .map(|(_, v)| OsString::from(v))
            .or_else(|| std::env::var_os("PATH"))?;
        for dir in std::env::split_paths(&path_val) {
            let cand = dir.join(exe);
            if cand.is_file() {
                return Some(cand.into_os_string());
            }
            if !exe.to_ascii_lowercase().ends_with(".exe") {
                let cand_exe = dir.join(format!("{exe}.exe"));
                if cand_exe.is_file() {
                    return Some(cand_exe.into_os_string());
                }
            }
        }
        None
    }

    fn append_msvc_quoted(arg: &str, out: &mut Vec<u16>) {
        if !arg.is_empty() && !arg.chars().any(|c| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '"')) {
            out.extend(OsStr::new(arg).encode_wide());
            return;
        }
        out.push('"' as u16);
        let wide: Vec<u16> = OsStr::new(arg).encode_wide().collect();
        let mut i = 0;
        while i < wide.len() {
            let mut bs = 0;
            while i < wide.len() && wide[i] == '\\' as u16 {
                i += 1;
                bs += 1;
            }
            if i == wide.len() {
                for _ in 0..bs * 2 {
                    out.push('\\' as u16);
                }
                break;
            } else if wide[i] == '"' as u16 {
                for _ in 0..bs * 2 + 1 {
                    out.push('\\' as u16);
                }
                out.push('"' as u16);
            } else {
                for _ in 0..bs {
                    out.push('\\' as u16);
                }
                out.push(wide[i]);
            }
            i += 1;
        }
        out.push('"' as u16);
    }

    fn build_windows_cmdline(
        exe: &str,
        args: &[String],
        raw_cmd_line_arg: bool,
    ) -> anyhow::Result<Vec<u16>> {
        let mut cmdline = Vec::new();
        append_msvc_quoted(exe, &mut cmdline);
        if raw_cmd_line_arg && !args.is_empty() {
            let last_idx = args.len() - 1;
            for flag in &args[..last_idx] {
                anyhow::ensure!(!flag.contains('\0'), "argumento invalido com NUL");
                cmdline.push(' ' as u16);
                cmdline.extend(OsStr::new(flag).encode_wide());
            }
            let last = &args[last_idx];
            anyhow::ensure!(!last.contains('\0'), "comando invalido com NUL");
            cmdline.push(' ' as u16);
            cmdline.push('"' as u16);
            cmdline.extend(OsStr::new(last).encode_wide());
            cmdline.push('"' as u16);
        } else {
            for arg in args {
                anyhow::ensure!(!arg.contains('\0'), "argumento invalido com NUL");
                cmdline.push(' ' as u16);
                append_msvc_quoted(arg, &mut cmdline);
            }
        }
        cmdline.push(0);
        Ok(cmdline)
    }

    fn build_windows_env_block(overrides: &[(&str, String)]) -> anyhow::Result<Vec<u16>> {
        let mut map: BTreeMap<String, (OsString, OsString)> = BTreeMap::new();
        for (k, v) in std::env::vars_os() {
            let key_str = k.to_string_lossy();
            if key_str.is_empty()
                || key_str.starts_with('=')
                || k.encode_wide().any(|u| u == 0)
                || v.encode_wide().any(|u| u == 0)
            {
                continue;
            }
            map.insert(key_str.to_ascii_uppercase(), (k, v));
        }
        for (k, v) in overrides {
            anyhow::ensure!(
                !k.is_empty() && !k.contains('\0') && !k.contains('=') && !v.contains('\0'),
                "variavel de ambiente invalida no PTY"
            );
            map.insert(
                k.to_ascii_uppercase(),
                (OsString::from(k), OsString::from(v)),
            );
        }
        let mut block = Vec::new();
        for (_, (k, v)) in map {
            block.extend(k.encode_wide());
            block.push(b'=' as u16);
            block.extend(v.encode_wide());
            block.push(0);
        }
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        Ok(block)
    }

    pub fn spawn_conpty(
        exe: &str,
        args: &[String],
        raw_cmd_line_arg: bool,
        workdir: &Path,
        env_overrides: &[(&str, String)],
        cols: i16,
        rows: i16,
    ) -> anyhow::Result<SpawnedConPty> {
        let (in_read, in_write) = create_pipe_pair()?;
        let (out_read, out_write) = create_pipe_pair()?;

        // Create ConPTY with dwFlags=0 so conhost does not block startup waiting for ESC[6n.
        let mut hpc: Hpcon = ptr::null_mut();
        let hr = unsafe {
            CreatePseudoConsole(
                Coord { x: cols, y: rows },
                in_read.as_raw_handle() as HANDLE,
                out_write.as_raw_handle() as HANDLE,
                0,
                &mut hpc,
            )
        };
        if hr != 0 || hpc.is_null() {
            return Err(anyhow::anyhow!(
                "CreatePseudoConsole falhou: HRESULT {hr:#x}"
            ));
        }
        let con_handle = PseudoConHandle(hpc);
        // Close the child-side pipe ends immediately after CreatePseudoConsole duplicates them.
        drop(in_read);
        drop(out_write);

        let mut attr_list = ProcAttrList::with_pseudoconsole(con_handle.0)?;
        let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
        si.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
        si.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
        si.lpAttributeList = attr_list.as_mut_ptr();

        let resolved_exe = resolve_exe_in_overrides(exe, env_overrides);
        let mut app_w: Option<Vec<u16>> = resolved_exe
            .as_ref()
            .map(|p| p.encode_wide().chain(Some(0)).collect());
        let mut cmdline_w = build_windows_cmdline(exe, args, raw_cmd_line_arg)?;
        let mut env_w = build_windows_env_block(env_overrides)?;

        let normalized_cwd = crate::security::strip_verbatim_prefix(workdir);
        let cwd_w: Vec<u16> = normalized_cwd
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();

        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            CreateProcessW(
                app_w
                    .as_mut()
                    .map_or(ptr::null(), |v| v.as_mut_ptr()),
                cmdline_w.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
                env_w.as_mut_ptr().cast(),
                cwd_w.as_ptr(),
                &si.StartupInfo,
                &mut pi,
            )
        };
        drop(attr_list);
        if ok == 0 {
            return Err(anyhow::anyhow!(
                "CreateProcessW falhou para `{exe}`: {}",
                std::io::Error::last_os_error()
            ));
        }

        let proc_handle = unsafe { OwnedHandle::from_raw_handle(pi.hProcess as RawHandle) };
        let thread_handle = unsafe { OwnedHandle::from_raw_handle(pi.hThread as RawHandle) };

        let job = WindowsJob::new().ok();
        if let Some(j) = &job {
            let _ = j.assign_handle(proc_handle.as_raw_handle() as HANDLE);
        }
        let resume_res = unsafe { ResumeThread(thread_handle.as_raw_handle() as HANDLE) };
        drop(thread_handle);
        if resume_res == u32::MAX {
            let err = std::io::Error::last_os_error();
            unsafe {
                windows_sys::Win32::System::Threading::TerminateProcess(
                    proc_handle.as_raw_handle() as HANDLE,
                    1,
                );
            }
            return Err(anyhow::anyhow!("ResumeThread falhou para `{exe}`: {err}"));
        }

        let reader = File::from(out_read);
        let writer = File::from(in_write);

        Ok(SpawnedConPty {
            con_handle,
            proc_handle,
            reader,
            writer,
            job,
        })
    }

    pub fn wait_process_exit(proc_handle: &OwnedHandle) -> Option<i32> {
        unsafe {
            let wait_res =
                WaitForSingleObject(proc_handle.as_raw_handle() as HANDLE, INFINITE);
            if wait_res != 0 {
                return None;
            }
            let mut status: u32 = STILL_ACTIVE as u32;
            if GetExitCodeProcess(proc_handle.as_raw_handle() as HANDLE, &mut status) != 0
                && status != STILL_ACTIVE as u32
            {
                Some(status as i32)
            } else {
                None
            }
        }
    }
}

/// Windows-1252 mapping for bytes 0x80..=0x9F; 0xA0..=0xFF map directly to Unicode U+00A0..=U+00FF.
const CP1252_80_9F: [Option<char>; 32] = [
    Some('\u{20AC}'), None,             Some('\u{201A}'), Some('\u{0192}'), // 0x80..0x83
    Some('\u{201E}'), Some('\u{2026}'), Some('\u{2020}'), Some('\u{2021}'), // 0x84..0x87
    Some('\u{02C6}'), Some('\u{2030}'), Some('\u{0160}'), Some('\u{2039}'), // 0x88..0x8B
    Some('\u{0152}'), None,             Some('\u{017D}'), None,             // 0x8C..0x8F
    None,             Some('\u{2018}'), Some('\u{2019}'), Some('\u{201C}'), // 0x90..0x93
    Some('\u{201D}'), Some('\u{2022}'), Some('\u{2013}'), Some('\u{2014}'), // 0x94..0x97
    Some('\u{02DC}'), Some('\u{2122}'), Some('\u{0161}'), Some('\u{203A}'), // 0x98..0x9B
    Some('\u{0153}'), None,             Some('\u{017E}'), Some('\u{0178}'), // 0x9C..0x9F
];

fn decode_cp1252_byte(b: u8) -> char {
    if b < 0x80 {
        b as char
    } else if b < 0xA0 {
        CP1252_80_9F[(b - 0x80) as usize].unwrap_or_else(|| CP850_HIGH[(b - 0x80) as usize])
    } else {
        b as char
    }
}

fn is_cp850_box_drawing(b: u8) -> bool {
    matches!(
        b,
        0xB0..=0xB4 | 0xB9..=0xBC | 0xBF..=0xC5 | 0xC8..=0xCE | 0xD9..=0xDF | 0xFE
    )
}

fn is_ascii_letter(b: Option<u8>) -> bool {
    b.is_some_and(|v| v.is_ascii_alphabetic())
}

fn score_cp1252_byte(b: u8, prev: Option<u8>, next: Option<u8>) -> i32 {
    if b >= 0x80 && b < 0xA0 && CP1252_80_9F[(b - 0x80) as usize].is_none() {
        return -50;
    }
    let ch = decode_cp1252_byte(b);
    let near_ascii = is_ascii_letter(prev) || is_ascii_letter(next);
    let inside_word = is_ascii_letter(prev) && is_ascii_letter(next);
    let adj_bonus = if near_ascii { 4 } else { 0 };

    if matches!(
        ch,
        'á' | 'é' | 'í' | 'ó' | 'ú' | 'â' | 'ê' | 'ô' | 'ã' | 'õ' | 'à' | 'ç' | 'ü' | 'ñ' | 'è'
            | 'ì' | 'ò' | 'ù'
    ) {
        return 12 + adj_bonus;
    }
    if matches!(
        ch,
        'Á' | 'É' | 'Í' | 'Ó' | 'Ú' | 'Â' | 'Ê' | 'Ô' | 'Ã' | 'Õ' | 'À' | 'Ç' | 'Ü' | 'Ñ' | 'È'
            | 'Ì' | 'Ò' | 'Ù'
    ) {
        let prev_lower = prev.is_some_and(|v| v.is_ascii_lowercase());
        let next_lower = next.is_some_and(|v| v.is_ascii_lowercase());
        return if prev_lower && next_lower {
            3
        } else if inside_word {
            7
        } else {
            8
        };
    }
    if matches!(
        ch,
        '€' | '–' | '—' | '‘' | '’' | '“' | '”' | '•' | '…' | '™' | '©' | '®' | '°' | '±'
            | '²' | '³' | '·' | 'º' | 'ª' | '«' | '»' | '§' | '£' | '¥' | '¢'
    ) {
        return if near_ascii { -4 } else { 3 };
    }
    2
}

fn score_cp850_byte(b: u8, prev: Option<u8>, next: Option<u8>) -> i32 {
    let ch = CP850_HIGH[(b - 0x80) as usize];
    let near_ascii = is_ascii_letter(prev) || is_ascii_letter(next);
    let inside_word = is_ascii_letter(prev) && is_ascii_letter(next);
    let adj_bonus = if near_ascii { 4 } else { 0 };

    if matches!(
        ch,
        'á' | 'é' | 'í' | 'ó' | 'ú' | 'â' | 'ê' | 'ô' | 'ã' | 'õ' | 'à' | 'ç' | 'ü' | 'ñ' | 'è'
            | 'ì' | 'ò' | 'ù'
    ) {
        return 12 + adj_bonus;
    }
    if matches!(
        ch,
        'Á' | 'É' | 'Í' | 'Ó' | 'Ú' | 'Â' | 'Ê' | 'Ô' | 'Ã' | 'Õ' | 'À' | 'Ç' | 'Ü' | 'Ñ' | 'È'
            | 'Ì' | 'Ò' | 'Ù'
    ) {
        let prev_lower = prev.is_some_and(|v| v.is_ascii_lowercase());
        let next_lower = next.is_some_and(|v| v.is_ascii_lowercase());
        return if prev_lower && next_lower {
            3
        } else if inside_word {
            7
        } else {
            8
        };
    }
    if is_cp850_box_drawing(b) {
        if near_ascii {
            return -6;
        }
        let adj_box =
            prev.is_some_and(is_cp850_box_drawing) || next.is_some_and(is_cp850_box_drawing);
        return if adj_box { 10 } else { 2 };
    }
    if matches!(
        ch,
        '¾' | '§' | '¶' | '÷' | '±' | '‗' | '¸' | '°' | '¨' | '·' | '¹' | '³' | '²' | '¯' | '´'
            | '¡' | '¿' | '¬' | '½' | '¼' | '«' | '»' | '×' | 'ƒ' | 'ª' | 'º' | '¤' | '¦' | 'µ'
    ) {
        return if near_ascii { -6 } else { 1 };
    }
    1
}

fn score_utf8_non_ascii_char(ch: char, byte_len: usize) -> i32 {
    if byte_len >= 3 {
        return 16;
    }
    if matches!(
        ch,
        'á' | 'é' | 'í' | 'ó' | 'ú' | 'â' | 'ê' | 'ô' | 'ã' | 'õ' | 'à' | 'ç' | 'ü' | 'ñ' | 'è'
            | 'ì' | 'ò' | 'ù'
    ) {
        return 16;
    }
    if matches!(
        ch,
        'Á' | 'É' | 'Í' | 'Ó' | 'Ú' | 'Â' | 'Ê' | 'Ô' | 'Ã' | 'Õ' | 'À' | 'Ç' | 'Ü' | 'Ñ' | 'È'
            | 'Ì' | 'Ò' | 'Ù'
    ) {
        return 10;
    }
    if (ch as u32) <= 0xFF {
        return 3;
    }
    // 2-byte U+0100..=U+07FF sequences often arise accidentally from adjacent CP850 bytes (e.g. `─┐`).
    0
}

fn score_bytes_pair<I: Iterator<Item = usize>>(line: &[u8], indices: I) -> (i32, i32) {
    let mut cp1252 = 0i32;
    let mut cp850 = 0i32;
    for idx in indices {
        let b = line[idx];
        if b < 0x80 {
            continue;
        }
        let prev = idx.checked_sub(1).and_then(|p| line.get(p).copied());
        let next = line.get(idx + 1).copied();
        cp1252 += score_cp1252_byte(b, prev, next);
        cp850 += score_cp850_byte(b, prev, next);
    }
    (cp1252, cp850)
}

fn decode_line_single_byte(line: &[u8], use_cp1252: bool, out: &mut String) {
    for &b in line {
        if b < 0x80 {
            out.push(b as char);
        } else if use_cp1252 {
            out.push(decode_cp1252_byte(b));
        } else {
            out.push(CP850_HIGH[(b - 0x80) as usize]);
        }
    }
}

/// Decodes terminal bytes line-by-line, preserving valid UTF-8 and choosing CP1252 vs OEM CP850
/// for non-UTF-8 fallback bytes so native Windows tools never produce mojibake or `\u{FFFD}`.
fn decode_terminal_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        if let Ok(valid) = std::str::from_utf8(line) {
            out.push_str(valid);
            continue;
        }

        let (pure_cp1252, pure_cp850) = score_bytes_pair(line, 0..line.len());

        let mut chunks: Vec<Result<&str, u8>> = Vec::new();
        let mut fallback_indices: Vec<usize> = Vec::new();
        let mut utf8_non_ascii_score = 0i32;
        let mut has_utf8_non_ascii = false;
        let mut pos = 0;
        while pos < line.len() {
            match std::str::from_utf8(&line[pos..]) {
                Ok(valid) => {
                    for ch in valid.chars() {
                        if !ch.is_ascii() {
                            has_utf8_non_ascii = true;
                            utf8_non_ascii_score += score_utf8_non_ascii_char(ch, ch.len_utf8());
                        }
                    }
                    chunks.push(Ok(valid));
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(valid) = std::str::from_utf8(&line[pos..pos + valid_up_to]) {
                            for ch in valid.chars() {
                                if !ch.is_ascii() {
                                    has_utf8_non_ascii = true;
                                    utf8_non_ascii_score +=
                                        score_utf8_non_ascii_char(ch, ch.len_utf8());
                                }
                            }
                            chunks.push(Ok(valid));
                        }
                        pos += valid_up_to;
                    }
                    if pos < line.len() {
                        if line[pos] >= 0x80 {
                            fallback_indices.push(pos);
                        }
                        chunks.push(Err(line[pos]));
                        pos += 1;
                    }
                }
            }
        }

        if has_utf8_non_ascii {
            let (fb_cp1252, fb_cp850) = score_bytes_pair(line, fallback_indices.iter().copied());
            let mixed_score = utf8_non_ascii_score + fb_cp1252.max(fb_cp850);
            if mixed_score >= pure_cp1252.max(pure_cp850) {
                let mixed_use_cp1252 = fb_cp1252 >= fb_cp850;
                for item in chunks {
                    match item {
                        Ok(s) => out.push_str(s),
                        Err(b) if b < 0x80 => out.push(b as char),
                        Err(b) if mixed_use_cp1252 => out.push(decode_cp1252_byte(b)),
                        Err(b) => out.push(CP850_HIGH[(b - 0x80) as usize]),
                    }
                }
                continue;
            }
        }

        decode_line_single_byte(line, pure_cp1252 >= pure_cp850, &mut out);
    }
    out
}

struct ShellInvocation {
    exe: String,
    args: Vec<String>,
    raw_cmd_line_arg: bool,
    extra_env: Vec<(&'static str, String)>,
}

fn build_shell_invocation(cmd: &str, shell: Option<&str>) -> ShellInvocation {
    let trimmed = cmd.trim();
    let lower_cmd = trimmed.to_lowercase();
    let chosen = shell
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_else(|| "powershell".to_string());

    if chosen.contains("cmd") {
        if lower_cmd == "cmd" || lower_cmd == "cmd.exe" {
            return ShellInvocation {
                exe: "cmd.exe".to_string(),
                args: vec!["/K".to_string(), "chcp 65001 >nul".to_string()],
                raw_cmd_line_arg: true,
                extra_env: Vec::new(),
            };
        }
        #[cfg(windows)]
        {
            // Run `chcp 65001` first, then launch inner `cmd.exe /D /S /C "!_GPTC_CMD!"`
            // so CMD initializes its internal codepage to 65001 and preserves exact quoting.
            return ShellInvocation {
                exe: "cmd.exe".to_string(),
                args: vec![
                    "/V:ON".to_string(),
                    "/D".to_string(),
                    "/C".to_string(),
                    "chcp 65001 >nul & cmd.exe /D /S /C \"!_GPTC_CMD!\"".to_string(),
                ],
                raw_cmd_line_arg: true,
                extra_env: vec![("_GPTC_CMD", trimmed.to_string())],
            };
        }
        #[cfg(not(windows))]
        {
            return ShellInvocation {
                exe: "cmd.exe".to_string(),
                args: vec![
                    "/C".to_string(),
                    format!("chcp 65001 >nul & {trimmed}"),
                ],
                raw_cmd_line_arg: false,
                extra_env: Vec::new(),
            };
        }
    }

    let exe = if chosen.contains("pwsh") {
        "pwsh.exe"
    } else {
        "powershell.exe"
    };

    if lower_cmd == "powershell"
        || lower_cmd == "powershell.exe"
        || lower_cmd == "pwsh"
        || lower_cmd == "pwsh.exe"
    {
        return ShellInvocation {
            exe: exe.to_string(),
            args: vec![
                "-NoLogo".to_string(),
                "-NoExit".to_string(),
                "-Command".to_string(),
                PS_PRELUDE.to_string(),
            ],
            raw_cmd_line_arg: false,
            extra_env: Vec::new(),
        };
    }

    ShellInvocation {
        exe: exe.to_string(),
        args: vec![
            "-NoLogo".to_string(),
            "-NoProfile".to_string(),
            "-Command".to_string(),
            format!("{PS_PRELUDE}; {trimmed}"),
        ],
        raw_cmd_line_arg: false,
        extra_env: Vec::new(),
    }
}

fn consume_csi_sequence<I: Iterator<Item = char>>(chars: &mut I, out: &mut String) {
    let mut params = String::new();
    let mut final_ch = None;
    for nc in chars.by_ref() {
        if ('@'..='~').contains(&nc) {
            final_ch = Some(nc);
            break;
        }
        params.push(nc);
    }
    match final_ch {
        Some('H') | Some('f') => {
            // Preserve line breaks when ConPTY repositions the cursor to column 1 of a new row.
            if let Some((row_s, col_s)) = params.split_once(';') {
                if let (Ok(row), Ok(col)) = (row_s.parse::<u32>(), col_s.parse::<u32>()) {
                    if row > 1 && col == 1 && !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
            }
        }
        Some('C') => {
            let count = if params.is_empty() {
                1
            } else {
                params.parse::<usize>().unwrap_or(0)
            };
            if (1..=4).contains(&count) && !out.ends_with(' ') && !out.ends_with('\n') {
                for _ in 0..count {
                    out.push(' ');
                }
            }
        }
        _ => {}
    }
}

fn strip_ansi_escapes_streaming(input: &str) -> (String, String) {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut pending = String::new();
    while i < bytes.len() {
        if bytes[i] == b'\x1b' {
            if i + 1 >= bytes.len() {
                pending.push('\x1b');
                break;
            }
            match bytes[i + 1] {
                b'[' => {
                    let mut j = i + 2;
                    let mut final_byte = None;
                    while j < bytes.len() {
                        let b = bytes[j];
                        if (b'@'..=b'~').contains(&b) {
                            final_byte = Some(b);
                            break;
                        }
                        if j - i > 256 {
                            break;
                        }
                        j += 1;
                    }
                    if let Some(fb) = final_byte {
                        let params = &input[i + 2..j];
                        match fb {
                            b'H' | b'f' => {
                                if let Some((row_s, col_s)) = params.split_once(';') {
                                    if let (Ok(row), Ok(col)) =
                                        (row_s.parse::<u32>(), col_s.parse::<u32>())
                                    {
                                        if row > 1
                                            && col == 1
                                            && !out.is_empty()
                                            && !out.ends_with('\n')
                                        {
                                            out.push('\n');
                                        }
                                    }
                                }
                            }
                            b'C' => {
                                let count = if params.is_empty() {
                                    1
                                } else {
                                    params.parse::<usize>().unwrap_or(0)
                                };
                                if (1..=4).contains(&count)
                                    && !out.ends_with(' ')
                                    && !out.ends_with('\n')
                                {
                                    for _ in 0..count {
                                        out.push(' ');
                                    }
                                }
                            }
                            _ => {}
                        }
                        i = j + 1;
                    } else if j - i > 256 {
                        i += 2;
                    } else {
                        pending.push_str(&input[i..]);
                        break;
                    }
                }
                b']' => {
                    let mut j = i + 2;
                    let mut end_idx = None;
                    while j < bytes.len() {
                        if bytes[j] == b'\x07' {
                            end_idx = Some(j + 1);
                            break;
                        }
                        if bytes[j] == b'\x1b' && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                            end_idx = Some(j + 2);
                            break;
                        }
                        if j - i > 1024 {
                            break;
                        }
                        j += 1;
                    }
                    if let Some(next_i) = end_idx {
                        i = next_i;
                    } else if j - i > 1024 {
                        i += 2;
                    } else {
                        pending.push_str(&input[i..]);
                        break;
                    }
                }
                b'(' | b')' | b'*' | b'+' => {
                    if i + 2 >= bytes.len() {
                        pending.push_str(&input[i..]);
                        break;
                    }
                    i += 3;
                }
                b'=' | b'>' | b'7' | b'8' | b'M' => {
                    i += 2;
                }
                _ => {
                    i += 1;
                }
            }
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, pending)
}

fn strip_ansi_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut pending_cr = false;
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek() {
                Some(&'[') => {
                    chars.next();
                    let prev_len = out.len();
                    consume_csi_sequence(&mut chars, &mut out);
                    if out.len() > prev_len && out.ends_with('\n') {
                        pending_cr = false;
                    }
                }
                Some(&']') => {
                    chars.next();
                    while let Some(nc) = chars.next() {
                        if nc == '\x07' {
                            break;
                        }
                        if nc == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(&'(') | Some(&')') | Some(&'*') | Some(&'+') => {
                    chars.next();
                    chars.next();
                }
                Some(&'=') | Some(&'>') | Some(&'7') | Some(&'8') | Some(&'M') => {
                    chars.next();
                }
                _ => {}
            }
        } else if c == '\r' {
            pending_cr = chars.peek() != Some(&'\n');
        } else if c == '\n' {
            pending_cr = false;
            out.push('\n');
        } else {
            if pending_cr {
                let line_start = out.rfind('\n').map(|i| i + 1).unwrap_or(0);
                out.truncate(line_start);
                pending_cr = false;
            }
            out.push(c);
        }
    }
    out
}

fn is_diagnostic_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    const NEEDLES: &[&str] = &[
        "error[",
        "error:",
        "error ts",
        " failed",
        "failed ",
        "... failed",
        "panicked at",
        "traceback (most recent call last)",
        "exception:",
        "typeerror:",
        "syntaxerror:",
        "referenceerror:",
        "fatal:",
        "npm err!",
        "assertion failed",
        "cannot find ",
        "unresolved import",
    ];
    NEEDLES.iter().any(|needle| lower.contains(needle))
}

fn is_safe_progress_chatter(line: &str) -> bool {
    if is_diagnostic_line(line) {
        return false;
    }
    let t = line.trim_start();
    t.starts_with("Compiling ")
        || t.starts_with("Downloading ")
        || t.starts_with("Downloaded ")
        || t.starts_with("Checking ")
        || t.starts_with("Fresh ")
        || t.starts_with("Updating ")
        || t.starts_with("Locking ")
        || t.starts_with("Adding ")
        || t.starts_with("Removing ")
        || (t.starts_with("test ") && t.ends_with(" ... ok"))
        || t.starts_with("PASS ")
        || t.starts_with("npm http fetch ")
}

fn compact_terminal_output(text: &str, max_chars: usize) -> String {
    if text.is_empty() || max_chars == 0 {
        return String::new();
    }
    let had_trailing_nl = text.ends_with('\n');
    let mut lines: Vec<&str> = text.split('\n').collect();
    if had_trailing_nl {
        lines.pop();
    }

    let mut step_a: Vec<String> = Vec::with_capacity(lines.len());
    let mut i = 0usize;
    while i < lines.len() {
        if lines[i].trim().is_empty() {
            let start = i;
            while i < lines.len() && lines[i].trim().is_empty() {
                i += 1;
            }
            if i - start >= 3 {
                step_a.push(String::new());
            } else {
                for &bl in &lines[start..i] {
                    step_a.push(bl.to_string());
                }
            }
        } else {
            let line = lines[i];
            let start = i;
            while i < lines.len() && lines[i] == line {
                i += 1;
            }
            let run_len = i - start;
            if (line.trim().len() >= 10 && run_len >= 3) || run_len >= 6 {
                step_a.push(line.to_string());
                step_a.push(format!("... [repetido mais {} vezes]", run_len - 1));
            } else {
                for _ in start..i {
                    step_a.push(line.to_string());
                }
            }
        }
    }

    let final_lines: Vec<String> = if text.len() >= 2_000 {
        let mut collapsed = Vec::with_capacity(step_a.len());
        let mut j = 0usize;
        while j < step_a.len() {
            if is_safe_progress_chatter(&step_a[j]) {
                let start = j;
                while j < step_a.len() && is_safe_progress_chatter(&step_a[j]) {
                    j += 1;
                }
                let run_len = j - start;
                if run_len >= 8 {
                    collapsed.push(step_a[start].clone());
                    collapsed.push(step_a[start + 1].clone());
                    collapsed.push(format!(
                        "... [{} linhas de progresso/ok omitidas]",
                        run_len - 4
                    ));
                    collapsed.push(step_a[j - 2].clone());
                    collapsed.push(step_a[j - 1].clone());
                } else {
                    collapsed.extend(step_a[start..j].iter().cloned());
                }
            } else {
                collapsed.push(step_a[j].clone());
                j += 1;
            }
        }
        collapsed
    } else {
        step_a
    };

    let mut compacted = final_lines.join("\n");
    if had_trailing_nl {
        compacted.push('\n');
    }
    truncate_output(&compacted, max_chars)
}

fn char_prefix_byte_end(s: &str, n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    s.char_indices()
        .nth(n)
        .map(|(idx, _)| idx)
        .unwrap_or(s.len())
}

fn char_suffix_byte_start(s: &str, n: usize) -> usize {
    if n == 0 {
        return s.len();
    }
    s.char_indices()
        .rev()
        .nth(n - 1)
        .map(|(idx, _)| idx)
        .unwrap_or(0)
}

fn extract_middle_diagnostics(middle: &str, budget_chars: usize) -> String {
    if budget_chars == 0 || middle.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = middle.lines().collect();
    if lines.is_empty() {
        return String::new();
    }

    let mut intervals: Vec<(usize, usize)> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if is_diagnostic_line(line) {
            let start = idx.saturating_sub(1);
            let end = (idx + 2).min(lines.len() - 1);
            if let Some(last) = intervals.last_mut() {
                if start <= last.1 + 1 {
                    last.1 = last.1.max(end);
                    continue;
                }
            }
            intervals.push((start, end));
        }
    }
    if intervals.is_empty() {
        return String::new();
    }

    let mut out = String::new();
    let mut used_chars = 0usize;
    for (start, end) in intervals {
        let block = lines[start..=end].join("\n");
        let sep_len = if out.is_empty() { 0 } else { 5 }; // "\n...\n"
        if used_chars + sep_len >= budget_chars {
            break;
        }
        let remaining = budget_chars - used_chars - sep_len;
        let block_chars = block.chars().count();
        if !out.is_empty() {
            out.push_str("\n...\n");
            used_chars += sep_len;
        }
        if block_chars <= remaining {
            out.push_str(&block);
            used_chars += block_chars;
        } else {
            let end_byte = char_prefix_byte_end(&block, remaining);
            out.push_str(&block[..end_byte]);
            break;
        }
    }
    out
}

fn truncate_output(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars < 240 {
        let head_len = max_chars / 2;
        let tail_len = max_chars - head_len;
        let head = &text[..char_prefix_byte_end(text, head_len)];
        let tail = &text[char_suffix_byte_start(text, tail_len)..];
        if max_chars < 64 {
            return format!("{head}{tail}");
        }
        return format!("{head}\n...[omitido]...\n{tail}");
    }

    let tent_head = char_prefix_byte_end(text, max_chars / 3);
    let tent_tail = char_suffix_byte_start(text, max_chars.saturating_sub(max_chars / 3));
    if tent_head < tent_tail {
        let diag = extract_middle_diagnostics(&text[tent_head..tent_tail], max_chars / 3);
        if !diag.is_empty() {
            let head_budget = max_chars / 4;
            let diag_chars = diag.chars().count();
            let tail_budget = max_chars
                .saturating_sub(head_budget + diag_chars)
                .clamp(max_chars / 4, (max_chars * 2) / 3);
            let head = &text[..char_prefix_byte_end(text, head_budget)];
            let tail = &text[char_suffix_byte_start(text, tail_budget)..];
            return format!(
                "{head}\n\n...[trecho omitido — diagnosticos/erros do meio preservados abaixo]...\n\n{diag}\n\n...[trecho omitido]...\n\n{tail}"
            );
        }
    }

    let head_len = max_chars / 3;
    let tail_len = max_chars.saturating_sub(head_len);
    let head = &text[..char_prefix_byte_end(text, head_len)];
    let tail = &text[char_suffix_byte_start(text, tail_len)..];
    format!(
        "{head}\n\n...[{} caracteres omitidos no meio]...\n\n{tail}",
        count - max_chars
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_terminal_bytes_handles_utf8_cp850_and_cp1252() {
        let utf8 = "São Paulo ação coração";
        assert_eq!(decode_terminal_bytes(utf8.as_bytes()), utf8);

        // Windows-1252 output from native tools like `chcp.com`
        let cp1252_chcp = b"P\xe1gina de c\xf3digo ativa: 65001";
        let decoded_chcp = decode_terminal_bytes(cp1252_chcp);
        assert_eq!(decoded_chcp, "Página de código ativa: 65001");
        assert!(!decoded_chcp.contains('ß'));
        assert!(!decoded_chcp.contains('¾'));
        assert!(!decoded_chcp.contains('\u{FFFD}'));

        let cp1252_pt = b"Configura\xe7\xf5es avan\xe7adas: A\xc7\xc3O na \xc1rea";
        assert_eq!(
            decode_terminal_bytes(cp1252_pt),
            "Configurações avançadas: AÇÃO na Área"
        );

        // Mixed valid UTF-8 prefix + CP1252 suffix on the same line
        let mixed = b"C:\\\xc3\x81rea> P\xe1gina de c\xf3digo ativa: 65001\r\n";
        assert_eq!(
            decode_terminal_bytes(mixed),
            "C:\\Área> Página de código ativa: 65001\r\n"
        );

        // Raw OEM CP850 bytes for "São Paulo ação coração"
        let cp850_sao_paulo = [
            b'S', 0xC6, b'o', b' ', b'P', b'a', b'u', b'l', b'o', b' ',
            b'a', 0x87, 0xC6, b'o', b' ',
            b'c', b'o', b'r', b'a', 0x87, 0xC6, b'o',
        ];
        let decoded = decode_terminal_bytes(&cp850_sao_paulo);
        assert_eq!(decoded, "São Paulo ação coração");
        assert!(!decoded.contains('\u{FFFD}'));

        // All common Portuguese accents in CP850 (space-separated words)
        let cp850_accents = [
            0xC6, b' ', 0xE4, b' ', 0x87, b' ', 0xA0, b' ', 0x82, b' ', 0xA1, b' ',
            0xA2, b' ', 0xA3, b' ', 0x83, b' ', 0x88, b' ', 0x93, b' ', 0x85, b' ',
            0xC7, b' ', 0xE5, b' ', 0x80, b' ', 0xB5, b' ', 0x90, b' ', 0xD6, b' ',
            0xE0, b' ', 0xE9, b' ', 0xB6, b' ', 0xD2, b' ', 0xE2, b' ', 0xB7,
        ];
        let decoded_accents = decode_terminal_bytes(&cp850_accents);
        assert_eq!(
            decoded_accents,
            "ã õ ç á é í ó ú â ê ô à Ã Õ Ç Á É Í Ó Ú Â Ê Ô À"
        );
        assert!(!decoded_accents.contains('\u{FFFD}'));

        // CP850 box-drawing sequence
        assert_eq!(decode_terminal_bytes(&[0xDA, 0xC4, 0xC4, 0xBF]), "┌──┐");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_shells_preserve_utf8_and_resolve_python() {
        let pty = PtyManager::new(None);
        let workdir = std::env::temp_dir();

        let ps_utf8 = pty
            .exec_command(
                "Write-Output 'São Vicente – coração – 🎮 – 漢字'",
                &workdir,
                false,
                10_000,
                Some("powershell"),
                8000,
            )
            .await
            .expect("powershell utf8 exec");
        assert_eq!(ps_utf8.exit_code, Some(0), "output: {}", ps_utf8.output);
        assert!(
            ps_utf8.output.contains("São Vicente – coração – 🎮 – 漢字"),
            "ps output: {:?}",
            ps_utf8.output
        );
        assert!(!ps_utf8.output.contains('\u{FFFD}'));

        let cmd_utf8 = pty
            .exec_command(
                "echo São Vicente – coração – 🎮 – 漢字",
                &workdir,
                false,
                10_000,
                Some("cmd"),
                8000,
            )
            .await
            .expect("cmd utf8 exec");
        assert_eq!(cmd_utf8.exit_code, Some(0), "output: {}", cmd_utf8.output);
        assert!(
            cmd_utf8.output.contains("São Vicente – coração – 🎮 – 漢字"),
            "cmd output: {:?}",
            cmd_utf8.output
        );
        assert!(!cmd_utf8.output.contains('\u{FFFD}'));

        let cmd_chcp = pty
            .exec_command("chcp", &workdir, false, 10_000, Some("cmd"), 8000)
            .await
            .expect("cmd chcp exec");
        assert_eq!(cmd_chcp.exit_code, Some(0), "output: {}", cmd_chcp.output);
        assert!(
            cmd_chcp.output.contains("65001"),
            "cmd chcp output: {:?}",
            cmd_chcp.output
        );
        assert!(!cmd_chcp.output.contains('ß'), "output: {:?}", cmd_chcp.output);
        assert!(!cmd_chcp.output.contains('¾'), "output: {:?}", cmd_chcp.output);
        assert!(!cmd_chcp.output.contains('\u{FFFD}'));
        if cmd_chcp.output.to_lowercase().contains("ativa") {
            assert!(
                cmd_chcp.output.contains("Página de código ativa"),
                "localized chcp output: {:?}",
                cmd_chcp.output
            );
        }

        let ps_py = pty
            .exec_command(
                "python --version",
                &workdir,
                false,
                10_000,
                Some("powershell"),
                8000,
            )
            .await
            .expect("powershell python exec");
        assert_eq!(ps_py.exit_code, Some(0), "output: {}", ps_py.output);
        assert!(
            ps_py.output.contains("Python 3."),
            "ps python output: {:?}",
            ps_py.output
        );
        assert!(!ps_py.output.contains('\u{FFFD}'));

        let cmd_py = pty
            .exec_command(
                "python --version",
                &workdir,
                false,
                10_000,
                Some("cmd"),
                8000,
            )
            .await
            .expect("cmd python exec");
        assert_eq!(cmd_py.exit_code, Some(0), "output: {}", cmd_py.output);
        assert!(
            cmd_py.output.contains("Python 3."),
            "cmd python output: {:?}",
            cmd_py.output
        );
        assert!(!cmd_py.output.contains('\u{FFFD}'));

        let cmd_py_utf8 = pty
            .exec_command(
                "python -c \"print('São Paulo ação coração')\"",
                &workdir,
                false,
                10_000,
                Some("cmd"),
                8000,
            )
            .await
            .expect("cmd python utf8 exec");
        assert_eq!(
            cmd_py_utf8.exit_code,
            Some(0),
            "output: {}",
            cmd_py_utf8.output
        );
        assert!(
            cmd_py_utf8.output.contains("São Paulo ação coração"),
            "cmd python utf8 output: {:?}",
            cmd_py_utf8.output
        );
        assert!(!cmd_py_utf8.output.contains('\u{FFFD}'));

        pty.shutdown_all().await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_conpty_runs_powershell_and_cmd_with_file_probes() {
        let pty = PtyManager::new(None);
        let workdir = std::env::temp_dir();
        let pid = std::process::id();

        let ps_res = pty
            .exec_command(
                "'TTY_PS_OK'; exit 0",
                &workdir,
                true,
                10_000,
                Some("powershell"),
                8000,
            )
            .await
            .expect("ps conpty echo");
        assert!(!ps_res.alive, "ps_res remained alive: {:?}", ps_res.output);
        assert_eq!(ps_res.exit_code, Some(0), "output: {:?}", ps_res.output);
        assert!(
            ps_res.output.contains("TTY_PS_OK"),
            "ps_res output: {:?}",
            ps_res.output
        );

        let ps_probe = workdir.join(format!("gptc_tty_ps_probe_{pid}.txt"));
        std::fs::write(&ps_probe, "pending").expect("seed ps probe");
        let ps_probe_cmd = format!(
            "python -u -c \"open(r'{}', 'w').write('RAN')\"",
            ps_probe.display()
        );
        let ps_probe_res = pty
            .exec_command(&ps_probe_cmd, &workdir, true, 10_000, Some("powershell"), 8000)
            .await
            .expect("ps conpty probe");
        assert!(!ps_probe_res.alive);
        assert_eq!(ps_probe_res.exit_code, Some(0), "output: {:?}", ps_probe_res.output);
        assert_eq!(
            std::fs::read_to_string(&ps_probe).expect("read ps probe"),
            "RAN"
        );
        let _ = std::fs::remove_file(&ps_probe);

        let cmd_res = pty
            .exec_command(
                "echo TTY_CMD_OK & exit /b 0",
                &workdir,
                true,
                10_000,
                Some("cmd"),
                8000,
            )
            .await
            .expect("cmd conpty echo");
        assert!(!cmd_res.alive, "cmd_res remained alive: {:?}", cmd_res.output);
        assert_eq!(cmd_res.exit_code, Some(0), "output: {:?}", cmd_res.output);
        assert!(
            cmd_res.output.contains("TTY_CMD_OK"),
            "cmd_res output: {:?}",
            cmd_res.output
        );

        let cmd_probe = workdir.join(format!("gptc_tty_cmd_probe_{pid}.txt"));
        std::fs::write(&cmd_probe, "pending").expect("seed cmd probe");
        let cmd_probe_cmd = format!(
            "python -u -c \"open(r'{}', 'w').write('RAN')\"",
            cmd_probe.display()
        );
        let cmd_probe_res = pty
            .exec_command(&cmd_probe_cmd, &workdir, true, 10_000, Some("cmd"), 8000)
            .await
            .expect("cmd conpty probe");
        assert!(!cmd_probe_res.alive);
        assert_eq!(
            cmd_probe_res.exit_code,
            Some(0),
            "output: {:?}",
            cmd_probe_res.output
        );
        assert_eq!(
            std::fs::read_to_string(&cmd_probe).expect("read cmd probe"),
            "RAN"
        );
        let _ = std::fs::remove_file(&cmd_probe);

        let mut cmd_chcp = pty
            .exec_command("chcp", &workdir, true, 10_000, Some("cmd"), 8000)
            .await
            .expect("cmd conpty chcp");
        for _ in 0..4 {
            if !cmd_chcp.alive {
                break;
            }
            let more = pty
                .write_stdin(cmd_chcp.session_id, "", 1500, 8000)
                .await
                .expect("wait cmd chcp");
            cmd_chcp.output.push_str(&more.output);
            cmd_chcp.alive = more.alive;
            cmd_chcp.exit_code = more.exit_code;
        }
        assert!(!cmd_chcp.alive, "cmd_chcp stayed alive: {:?}", cmd_chcp.output);
        assert_eq!(cmd_chcp.exit_code, Some(0));
        assert!(cmd_chcp.output.contains("65001"), "output: {:?}", cmd_chcp.output);
        assert!(!cmd_chcp.output.contains('ß'), "output: {:?}", cmd_chcp.output);
        assert!(!cmd_chcp.output.contains('¾'), "output: {:?}", cmd_chcp.output);
        assert!(!cmd_chcp.output.contains('\u{FFFD}'));
        if cmd_chcp.output.to_lowercase().contains("ativa") {
            assert!(
                cmd_chcp.output.contains("Página de código ativa"),
                "localized conpty chcp output: {:?}",
                cmd_chcp.output
            );
        }

        let cmd_unicode = pty
            .exec_command(
                "echo São Vicente – coração – 🎮 – 漢字",
                &workdir,
                true,
                10_000,
                Some("cmd"),
                8000,
            )
            .await
            .expect("cmd conpty unicode");
        assert!(!cmd_unicode.alive);
        assert_eq!(cmd_unicode.exit_code, Some(0));
        assert!(
            cmd_unicode.output.contains("São Vicente – coração – 🎮 – 漢字"),
            "output: {:?}",
            cmd_unicode.output
        );

        pty.shutdown_all().await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_conpty_interactive_stdin_and_kill_teardown() {
        let pty = PtyManager::new(None);
        let workdir = std::env::temp_dir();

        // Interactive CMD roundtrip
        let cmd_sess = pty
            .exec_command("cmd", &workdir, true, 1200, Some("cmd"), 8000)
            .await
            .expect("start interactive cmd");
        assert!(cmd_sess.alive, "cmd should stay alive; out={:?}", cmd_sess.output);

        let mut cmd_out = String::new();
        let after_echo = pty
            .write_stdin(cmd_sess.session_id, "echo CMD_STDIN_OK\n", 1200, 8000)
            .await
            .expect("write echo to cmd");
        cmd_out.push_str(&after_echo.output);
        assert!(
            cmd_out.contains("CMD_STDIN_OK"),
            "interactive cmd output: {cmd_out:?}"
        );

        let mut after_exit = pty
            .write_stdin(cmd_sess.session_id, "exit\n", 1500, 8000)
            .await
            .expect("write exit to cmd");
        if after_exit.alive {
            after_exit = pty
                .write_stdin(cmd_sess.session_id, "", 2000, 8000)
                .await
                .expect("wait cmd exit");
        }
        assert!(!after_exit.alive);
        assert_eq!(after_exit.exit_code, Some(0));

        // Interactive PowerShell roundtrip
        let ps_sess = pty
            .exec_command("powershell", &workdir, true, 1800, Some("powershell"), 8000)
            .await
            .expect("start interactive ps");
        assert!(ps_sess.alive, "ps should stay alive; out={:?}", ps_sess.output);

        let mut boot_out = ps_sess.output.clone();
        for _ in 0..8 {
            // Wait for the actual interactive PowerShell prompt, not an arbitrary
            // greater-than character that may appear in startup output.
            if boot_out.contains("PS ") && boot_out.contains('>') {
                break;
            }
            let more = pty
                .write_stdin(ps_sess.session_id, "", 1000, 8000)
                .await
                .expect("wait ps prompt");
            boot_out.push_str(&more.output);
        }

        let mut ps_out = String::new();
        let step1 = pty
            .write_stdin(
                ps_sess.session_id,
                "Write-Output 'PS_STDIN_OK'\r\n",
                2000,
                8000,
            )
            .await
            .expect("write to ps");
        ps_out.push_str(&step1.output);
        for _ in 0..8 {
            if ps_out.contains("PS_STDIN_OK") {
                break;
            }
            let more = pty
                .write_stdin(ps_sess.session_id, "", 1000, 8000)
                .await
                .expect("poll ps out");
            ps_out.push_str(&more.output);
        }
        assert!(
            ps_out.contains("PS_STDIN_OK"),
            "interactive ps output: {ps_out:?}"
        );

        let mut ps_exit = pty
            .write_stdin(ps_sess.session_id, "exit\n", 2000, 8000)
            .await
            .expect("exit interactive ps");
        for _ in 0..12 {
            if !ps_exit.alive {
                break;
            }
            ps_exit = pty
                .write_stdin(ps_sess.session_id, "", 1000, 8000)
                .await
                .expect("wait ps exit");
        }
        assert!(!ps_exit.alive);
        assert_eq!(ps_exit.exit_code, Some(0));

        // Kill long-running ConPTY child cleanly without blocking teardown
        let sleeper = pty
            .exec_command(
                "python -u -c \"import time; print('SLEEP_READY', flush=True); time.sleep(30)\"",
                &workdir,
                true,
                1200,
                Some("cmd"),
                8000,
            )
            .await
            .expect("start sleeping conpty");
        assert!(sleeper.alive, "sleeper exited early: {:?}", sleeper.output);

        let kill_t0 = Instant::now();
        pty.kill_session(sleeper.session_id)
            .await
            .expect("kill conpty session");
        let after_kill = pty
            .write_stdin(sleeper.session_id, "", 1500, 8000)
            .await
            .expect("collect after kill");
        assert!(!after_kill.alive);
        assert!(
            kill_t0.elapsed() < Duration::from_secs(3),
            "kill took too long: {:?}",
            kill_t0.elapsed()
        );

        pty.shutdown_all().await;
    }

    #[test]
    fn terminal_compactor_handles_cr_utf8_edge_cases_without_data_loss() {
        assert_eq!(strip_ansi_escapes("a\r\nb\r\n"), "a\nb\n");
        assert_eq!(strip_ansi_escapes("hello\r"), "hello");
        assert_eq!(strip_ansi_escapes("ok\r\x1b[0m\n"), "ok\n");
        assert_eq!(strip_ansi_escapes("10%\r50%\r100%\r\n"), "100%\n");
        assert_eq!(strip_ansi_escapes("a\r\x1b[2;1Hb"), "a\nb");

        let short_diff = "diff --git a/src/lib.rs b/src/lib.rs\n@@ -1,3 +1,4 @@\n {\n }\n }\n }\n";
        assert_eq!(compact_terminal_output(short_diff, 32_000), short_diff);

        let multi = "ação 🚀 日本語\n".repeat(40);
        for limit in [0, 1, 10, 50, 120, 240, 500] {
            let truncated = compact_terminal_output(&multi, limit);
            if limit == 0 {
                assert!(truncated.is_empty());
            } else {
                assert!(!truncated.is_empty());
            }
        }
    }

    #[test]
    fn ab_terminal_compactor_benchmark() {
        fn baseline_a_strip_and_truncate(input: &str, max_chars: usize) -> String {
            let mut out = String::with_capacity(input.len());
            let mut chars = input.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '\x1b' {
                    match chars.peek() {
                        Some(&'[') => {
                            chars.next();
                            consume_csi_sequence(&mut chars, &mut out);
                        }
                        Some(&']') => {
                            chars.next();
                            while let Some(nc) = chars.next() {
                                if nc == '\x07' {
                                    break;
                                }
                                if nc == '\x1b' && chars.peek() == Some(&'\\') {
                                    chars.next();
                                    break;
                                }
                            }
                        }
                        Some(&'(') | Some(&')') | Some(&'*') | Some(&'+') => {
                            chars.next();
                            chars.next();
                        }
                        Some(&'=') | Some(&'>') | Some(&'7') | Some(&'8') | Some(&'M') => {
                            chars.next();
                        }
                        _ => {}
                    }
                } else if c != '\r' {
                    out.push(c);
                }
            }
            let count = out.chars().count();
            if count <= max_chars {
                return out;
            }
            let head_len = max_chars / 3;
            let tail_len = max_chars.saturating_sub(head_len);
            let head: String = out.chars().take(head_len).collect();
            let tail: String = out.chars().skip(count.saturating_sub(tail_len)).collect();
            format!(
                "{head}\n\n...[{} caracteres omitidos no meio]...\n\n{tail}",
                count - max_chars
            )
        }

        let mut progress_raw = String::new();
        for pct in 0..200 {
            progress_raw.push_str(&format!(
                "Downloading crates [{:>3}%] (12.4 MB/s)\r",
                (pct * 100) / 199
            ));
        }
        progress_raw.push_str("\nFinished release in 1.24s\n");

        let mut cargo_build_raw = String::new();
        for i in 0..160 {
            cargo_build_raw.push_str(&format!("   Compiling dep_{i:03} v0.1.{i}\n"));
        }
        cargo_build_raw.push_str(
            "\x1b[31merror[E0308]\x1b[0m: mismatched types\n  --> src/lib.rs:42:5\n   |\n42 |     expected usize, found &str\n",
        );
        for i in 160..290 {
            cargo_build_raw.push_str(&format!("   Compiling dep_{i:03} v0.1.{i}\n"));
        }
        cargo_build_raw.push_str("error: could not compile `app` due to 1 previous error\n");

        let mut cargo_test_raw = String::from("running 81 tests\n");
        for i in 0..40 {
            cargo_test_raw.push_str(&format!("test suite::case_{i:02} ... ok\n"));
        }
        cargo_test_raw.push_str("test suite::critical_guard ... FAILED\n");
        for i in 40..80 {
            cargo_test_raw.push_str(&format!("test suite::case_{i:02} ... ok\n"));
        }
        cargo_test_raw.push_str(
            "\nfailures:\n---- suite::critical_guard stdout ----\nthread 'suite::critical_guard' panicked at src/lib.rs:99:9\ntest result: FAILED. 80 passed; 1 failed\n",
        );

        let mut spam_raw = String::new();
        for _ in 0..120 {
            spam_raw.push_str("[warn] retrying upstream connection to 127.0.0.1:8080\n");
        }
        spam_raw.push_str("\n\n\n\n\n\n\n\n\n\nstatus: recovered\n");

        let short_diff_raw = "diff --git a/src/main.rs b/src/main.rs\n@@ -10,4 +10,5 @@\n fn run() {\n-    old();\n+    new();\n }\n";

        let scenarios: [(&str, &str, usize, Option<&str>); 6] = [
            ("1. Progress bar (200 frames \\r)", &progress_raw, 32_000, None),
            (
                "2a. Cargo build (max 32k chars)",
                &cargo_build_raw,
                32_000,
                Some("error[E0308]"),
            ),
            (
                "2b. Cargo build (max 4k chars)",
                &cargo_build_raw,
                4_000,
                Some("error[E0308]"),
            ),
            (
                "3. Cargo test (80 ok + 1 FAILED)",
                &cargo_test_raw,
                32_000,
                Some("critical_guard ... FAILED"),
            ),
            ("4. Spam repetido + 10 brancas", &spam_raw, 32_000, None),
            ("5. Curto git diff (< 2k chars)", short_diff_raw, 32_000, None),
        ];

        let mut total_a_noisy = 0usize;
        let mut total_b_noisy = 0usize;
        println!("\n=== A/B BENCHMARK: COMPACTADOR TERMINAL (exec_command / write_stdin) ===");
        println!(
            "{:<33} | {:>10} | {:>10} | {:>8} | Erro A / B",
            "Cenario", "A (chars)", "B (chars)", "Ganho"
        );
        println!("{:-<85}", "");

        for (idx, (name, raw, max_chars, err_needle)) in scenarios.iter().enumerate() {
            let out_a = baseline_a_strip_and_truncate(raw, *max_chars);
            let clean_b = strip_ansi_escapes(raw);
            let out_b = compact_terminal_output(&clean_b, *max_chars);

            let chars_a = out_a.chars().count();
            let chars_b = out_b.chars().count();
            let tok_a = chars_a.div_ceil(4);
            let tok_b = chars_b.div_ceil(4);
            let pct = if chars_a > 0 {
                (chars_a as f64 - chars_b as f64) * 100.0 / chars_a as f64
            } else {
                0.0
            };

            let err_col = match err_needle {
                Some(n) => format!(
                    "{} / {}",
                    if out_a.contains(n) { "OK" } else { "PERDIDO" },
                    if out_b.contains(n) { "OK" } else { "PERDIDO" }
                ),
                None => "-".to_string(),
            };

            println!(
                "{:<33} | {:>5} (~{:>4}t) | {:>5} (~{:>4}t) | {:>6.1}% | {}",
                name, chars_a, tok_a, chars_b, tok_b, pct, err_col
            );

            if idx < 5 {
                assert!(chars_b < chars_a, "{name}: expected B < A ({chars_b} vs {chars_a})");
                total_a_noisy += chars_a;
                total_b_noisy += chars_b;
            } else {
                assert_eq!(out_b, out_a, "short output must remain lossless");
            }
            if idx == 2 {
                assert!(
                    !out_a.contains("error[E0308]"),
                    "2b baseline A unexpectedly retained middle error"
                );
            }
            if let Some(needle) = err_needle {
                assert!(out_b.contains(needle), "{name}: B lost needle `{needle}`");
            }
        }

        let total_tok_a = total_a_noisy.div_ceil(4);
        let total_tok_b = total_b_noisy.div_ceil(4);
        let total_pct = (total_a_noisy as f64 - total_b_noisy as f64) * 100.0 / total_a_noisy as f64;
        println!("{:-<85}", "");
        println!(
            "{:<33} | {:>5} (~{:>4}t) | {:>5} (~{:>4}t) | {:>6.1}% | (cenarios ruidosos)",
            "TOTAL (ruidosos)", total_a_noisy, total_tok_a, total_b_noisy, total_tok_b, total_pct
        );
    }

    #[tokio::test]
    async fn process_manager_paginates_logs_tracks_labels_and_cleans_orphans() {
        let mgr = PtyManager::new(None);
        let cwd = std::env::temp_dir();
        let res = mgr
            .exec_command_tagged(
                "echo line1 && echo line2 && echo line3 && echo line4",
                &cwd,
                false,
                5000,
                Some("cmd"),
                8000,
                false,
                Some("test-worker".to_string()),
            )
            .await
            .unwrap();
        assert!(!res.alive);
        let status = mgr.session_status(res.session_id).await.unwrap();
        assert_eq!(status.label.as_deref(), Some("test-worker"));
        assert!(status.total_lines >= 4);

        let p1 = mgr.session_logs(res.session_id, 0, 2).await.unwrap();
        assert_eq!(p1.returned, 2);
        assert!(p1.has_more);
        let p2 = mgr.session_logs(res.session_id, 2, 10).await.unwrap();
        assert!(p2.returned >= 2);

        let cleaned = mgr.cleanup_orphans().await;
        assert_eq!(cleaned, 1);
        assert!(mgr.list_processes().await.is_empty());
    }

    #[test]
    fn split_utf8_ansi_chunks_giant_line_cap_and_over_3000_line_pagination() {
        let mut out = SessionOutput::new(1);
        // Split 3-byte UTF-8 '€' (E2 82 AC) and split ANSI CSI across chunks!
        out.push_bytes(b"\x1b[3");
        out.push_bytes(b"2mok ");
        out.push_bytes(&[0xE2, 0x82]);
        out.push_bytes(&[0xAC, b'\r']);
        out.push_bytes(b"\n");

        let (p0, off0, tot0, _) = out.read_log_page(0, 10);
        assert_eq!(off0, 0);
        assert_eq!(tot0, 1);
        assert_eq!(p0, vec!["ok €"]);

        // Giant line exceeding MAX_LINE_BYTES (4096) without newline must be safely bounded.
        let giant = vec![b'X'; MAX_LINE_BYTES + 2500];
        out.push_bytes(&giant);
        out.push_bytes(b"\n");
        let (p_giant, _, _, _) = out.read_log_page(1, 5);
        assert_eq!(p_giant.len(), 1);
        assert!(p_giant[0].len() <= MAX_LINE_BYTES + 32, "len={}", p_giant[0].len());
        assert!(p_giant[0].ends_with("... [truncated]"));

        // Over 3000 lines pagination checks MAX_LOG_LINES sliding window + dropped_lines offset.
        for i in 0..3150 {
            out.push_bytes(format!("line_{i}\n").as_bytes());
        }
        let total = out.total_lines_count();
        assert_eq!(total, 3152);
        let (page, eff_off, tot_reported, has_more) = out.read_log_page(0, 10);
        assert_eq!(tot_reported, 3152);
        assert_eq!(eff_off, 3152 - MAX_LOG_LINES);
        assert_eq!(page.len(), 10);
        assert!(has_more);
        assert_eq!(page[0], format!("line_{}", 152 - 2));

        let (tail, tail_off, _, tail_more) = out.read_log_page(3140, 50);
        assert_eq!(tail_off, 3140);
        assert_eq!(tail.len(), 12);
        assert!(!tail_more);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn grandchild_process_tree_kill_and_db_crash_orphan_reaping() {
        let tmp_dir = std::env::temp_dir().join(format!("gptc_pm_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let pid_file = tmp_dir.join("grandchild.pid");
        let db_path = tmp_dir.join("pm.db");
        let db = Arc::new(Database::open(&db_path).unwrap());

        let mgr = PtyManager::new(None);
        mgr.attach_db(Arc::clone(&db));

        // 1. Spawn parent cmd that launches a child powershell sleeper and prints child PID to file.
        let pid_file_ps = pid_file.to_string_lossy().replace('\'', "''");
        let ps_cmd = format!(
            "$p = Start-Process powershell -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 30' -WindowStyle Hidden -PassThru; Set-Content -LiteralPath '{}' -Value $p.Id; Start-Sleep -Seconds 30",
            pid_file_ps
        );
        let exec = mgr
            .exec_command_tagged(&ps_cmd, &tmp_dir, false, 1500, Some("powershell"), 8000, true, Some("tree-test".to_string()))
            .await
            .unwrap();
        assert!(exec.alive);

        let mut child_pid = None;
        for _ in 0..40 {
            if let Ok(txt) = std::fs::read_to_string(&pid_file) {
                if let Ok(p) = txt.trim().parse::<u32>() {
                    child_pid = Some(p);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let gpid = child_pid.expect("grandchild PID file was not written");
        assert!(is_pid_alive(gpid), "grandchild {gpid} should be alive before kill");

        mgr.kill_session(exec.session_id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!is_pid_alive(gpid), "grandchild {gpid} must be terminated on tree kill");

        // 2. Spawn an independent orphan process simulating a leftover crash child registered in SQLite.
        let mut orphan_child = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        let orphan_pid = orphan_child.id();
        let orphan_ctime = process_creation_time_100ns(orphan_pid).unwrap();
        db.upsert_managed_process(orphan_pid, orphan_ctime, Some("ws/test"), Some("dev_server:test"), "sleep")
            .unwrap();
        // Also insert current process PID with mismatched creation_time to prove reused PIDs are NEVER killed!
        db.upsert_managed_process(std::process::id(), 12345, Some("ws/test"), None, "fake-reused")
            .unwrap();

        let reaped = mgr.cleanup_orphans().await;
        assert!(reaped >= 1, "expected orphan reap >= 1, got {reaped}");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!is_pid_alive(orphan_pid), "orphan PID {orphan_pid} should be reaped");
        let _ = orphan_child.wait();
        assert!(db.list_managed_processes().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
