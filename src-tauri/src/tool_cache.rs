use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ignore::WalkBuilder;

use crate::fs_tools::{
    compile_wildcard_matcher, decode_text_lossy_with_encoding, is_onedrive_cloud_placeholder,
    open_file_with_retry, read_large_file_streaming,
};
use crate::models::{ApprovalMode, WorkspaceFolder};
use crate::security::{
    clean_canonical_path, is_sensitive_path, is_windows_reparse_junction_or_symlink,
    resolve_in_workspaces,
};

const MAX_CACHED_FILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_READABLE_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TOTAL_CACHE_BYTES: usize = 24 * 1024 * 1024;
const MAX_CACHED_FILES: usize = 128;
const MAX_DIR_INDEX_WORKSPACES: usize = 8;
const MAX_DIR_INDEX_ENTRIES: usize = 120_000;
const MAX_GREP_ENTRIES: usize = 128;
const MAX_AGENTS_MD_BYTES: usize = 12_288;
const DIR_INDEX_TTL: Duration = Duration::from_secs(20);
const GREP_CACHE_TTL: Duration = Duration::from_secs(15);
const DEDUP_MIN_BYTES: usize = 1500;
const MAX_SESSION_READ_KEYS: usize = 512;
const NTFS_TICK_GUARD_WINDOW: Duration = Duration::from_millis(60);

#[derive(Clone)]
struct CachedFileEntry {
    mtime_ns: u128,
    ctime_ns: u128,
    byte_len: u64,
    cached_at: Instant,
    has_crlf: bool,
    encoding_label: &'static str,
    text: Arc<String>,
    line_spans: Arc<Vec<(usize, usize)>>,
    sensitive: bool,
}

impl CachedFileEntry {
    fn estimated_ram_bytes(&self) -> usize {
        self.text.len()
            + self.line_spans.capacity() * std::mem::size_of::<(usize, usize)>()
    }
}

struct FileCacheState {
    entries: HashMap<PathBuf, CachedFileEntry>,
    lru: VecDeque<PathBuf>,
    total_bytes: usize,
}

impl FileCacheState {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            lru: VecDeque::new(),
            total_bytes: 0,
        }
    }

    fn touch_lru(&mut self, key: &Path) {
        if let Some(pos) = self.lru.iter().position(|k| k == key) {
            if pos + 1 != self.lru.len() {
                if let Some(item) = self.lru.remove(pos) {
                    self.lru.push_back(item);
                }
            }
        }
    }

    fn remove_path(&mut self, key: &Path) {
        if let Some(old) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.estimated_ram_bytes());
            self.lru.retain(|k| k != key);
        }
    }

    fn remove_under_prefix(&mut self, prefix: &Path) {
        let doomed: Vec<PathBuf> = self
            .entries
            .keys()
            .filter(|p| path_starts_with_ci(p, prefix))
            .cloned()
            .collect();
        for p in doomed {
            self.remove_path(&p);
        }
    }

    fn insert(&mut self, key: PathBuf, entry: CachedFileEntry) {
        self.remove_path(&key);
        let add_len = entry.estimated_ram_bytes();
        while (self.total_bytes + add_len > MAX_TOTAL_CACHE_BYTES
            || self.entries.len() >= MAX_CACHED_FILES)
            && !self.lru.is_empty()
        {
            if let Some(evict_key) = self.lru.pop_front() {
                if let Some(evicted) = self.entries.remove(&evict_key) {
                    self.total_bytes = self
                        .total_bytes
                        .saturating_sub(evicted.estimated_ram_bytes());
                }
            }
        }
        self.total_bytes += add_len;
        self.lru.push_back(key.clone());
        self.entries.insert(key, entry);
    }
}

#[derive(Clone)]
pub struct IndexedEntry {
    pub rel_path: String,
    pub is_dir: bool,
    pub depth: usize,
}

#[derive(Clone)]
struct CachedDirIndex {
    generation: u64,
    built_at: Instant,
    truncated: bool,
    entries: Arc<Vec<IndexedEntry>>,
}

#[derive(Clone)]
struct CachedGrepEntry {
    ws_key: String,
    generation: u64,
    built_at: Instant,
    output: String,
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct GrepKey {
    ws_path: String,
    target_rel: String,
    pattern: String,
    glob: String,
    case_insensitive: bool,
    limit: usize,
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct ReadDedupKey {
    chat_id: i64,
    path: PathBuf,
    start_line: usize,
    end_line: usize,
    max_bytes: usize,
}

#[derive(Clone, Copy)]
struct ReadDedupState {
    mtime_ns: u128,
    ctime_ns: u128,
    byte_len: u64,
    hinted_last_time: bool,
}

#[derive(Clone)]
struct CachedAgentsDoc {
    resolved_path: Option<PathBuf>,
    file_name: Option<&'static str>,
    mtime_ns: u128,
    byte_len: u64,
    content: Option<String>,
}

struct WatcherEntry {
    stop: Arc<AtomicBool>,
    healthy: Arc<AtomicBool>,
    started_at: Instant,
    #[cfg(windows)]
    stop_event: usize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for WatcherEntry {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        #[cfg(windows)]
        if self.stop_event != 0 {
            unsafe {
                windows_sys::Win32::System::Threading::SetEvent(
                    self.stop_event as windows_sys::Win32::Foundation::HANDLE,
                );
            }
        }
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

struct CacheInner {
    files: Mutex<FileCacheState>,
    dir_indexes: Mutex<HashMap<String, CachedDirIndex>>,
    grep_results: Mutex<HashMap<GrepKey, CachedGrepEntry>>,
    ws_generations: RwLock<HashMap<String, u64>>,
    global_generation: AtomicU64,
    meta_workspaces: RwLock<Option<(u64, Vec<WorkspaceFolder>)>>,
    meta_approval_mode: RwLock<Option<(u64, ApprovalMode)>>,
    meta_approved_prefixes: RwLock<Option<(u64, Vec<String>)>>,
    meta_auth_state: RwLock<Option<(u64, (String, bool))>>,
    agents_docs: Mutex<HashMap<String, CachedAgentsDoc>>,
    session_reads: Mutex<HashMap<ReadDedupKey, ReadDedupState>>,
    watchers: Mutex<HashMap<String, WatcherEntry>>,
    watcher_events: AtomicU64,
}

pub struct ToolCache {
    inner: Arc<CacheInner>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ToolCacheStats {
    pub cached_files: usize,
    pub cached_bytes: usize,
    pub dir_indexes: usize,
    pub grep_entries: usize,
    pub session_read_keys: usize,
    pub active_watchers: usize,
    pub watcher_events: u64,
}

pub fn parse_path_with_line_range(raw: &str) -> (String, Option<usize>, Option<usize>) {
    let trimmed = raw.trim();
    if let Some(colon_idx) = trimmed.rfind(':') {
        if colon_idx > 0 {
            let prefix = &trimmed[..colon_idx];
            let suffix = trimmed[colon_idx + 1..].trim();
            if !prefix.is_empty() && !suffix.is_empty() {
                if let Some((s_str, e_str)) = suffix.split_once('-') {
                    if let (Ok(s), Ok(e)) = (s_str.trim().parse::<usize>(), e_str.trim().parse::<usize>()) {
                        if s > 0 && e >= s {
                            return (prefix.to_string(), Some(s), Some(e));
                        }
                    }
                } else if let Ok(line) = suffix.parse::<usize>() {
                    if line > 0 {
                        return (prefix.to_string(), Some(line), Some(line));
                    }
                }
            }
        }
    }
    (trimmed.to_string(), None, None)
}

fn path_starts_with_ci(path: &Path, prefix: &Path) -> bool {
    #[cfg(windows)]
    {
        let p = path
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_ascii_lowercase();
        let b = prefix
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_ascii_lowercase();
        p == b || p.starts_with(&format!("{b}/"))
    }
    #[cfg(not(windows))]
    {
        path.starts_with(prefix)
    }
}

fn file_timestamps_ns(meta: &std::fs::Metadata) -> (u128, u128, Option<SystemTime>) {
    let modified = meta.modified().ok();
    let mtime_ns = modified
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let ctime_ns = meta
        .created()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    (mtime_ns, ctime_ns, modified)
}

impl CacheInner {
    fn invalidate_paths_from_watcher(&self, ws_key: &str, ws_root: &Path, changed_paths: &[PathBuf]) {
        self.watcher_events.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut gens) = self.ws_generations.write() {
            let entry = gens.entry(ws_key.to_string()).or_insert(0);
            *entry = entry.wrapping_add(1);
        }
        if let Ok(mut idxs) = self.dir_indexes.lock() {
            idxs.remove(ws_key);
        }
        if let Ok(mut greps) = self.grep_results.lock() {
            greps.retain(|_, v| v.ws_key != ws_key);
        }
        if changed_paths.is_empty() {
            if let Ok(mut files) = self.files.lock() {
                files.remove_under_prefix(ws_root);
            }
            if let Ok(mut reads) = self.session_reads.lock() {
                reads.retain(|k, _| !path_starts_with_ci(&k.path, ws_root));
            }
            if let Ok(mut agents) = self.agents_docs.lock() {
                agents.remove(ws_key);
            }
            return;
        }

        if let Ok(mut files) = self.files.lock() {
            for p in changed_paths {
                files.remove_path(p);
                // Also match case-insensitively on Windows if path casing differed
                #[cfg(windows)]
                {
                    let target_s = p.to_string_lossy().to_ascii_lowercase();
                    let matches: Vec<PathBuf> = files
                        .entries
                        .keys()
                        .filter(|k| k.to_string_lossy().to_ascii_lowercase() == target_s)
                        .cloned()
                        .collect();
                    for m in matches {
                        files.remove_path(&m);
                    }
                }
            }
        }
        if let Ok(mut reads) = self.session_reads.lock() {
            for p in changed_paths {
                let target_s = p.to_string_lossy().to_ascii_lowercase();
                reads.retain(|k, _| k.path.to_string_lossy().to_ascii_lowercase() != target_s);
            }
        }
        if let Ok(mut agents) = self.agents_docs.lock() {
            if changed_paths.iter().any(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case("AGENTS.md") || n.eq_ignore_ascii_case("AGENTS.override.md"))
            }) {
                agents.remove(ws_key);
            }
        }
    }
}

#[cfg(windows)]
fn start_windows_watcher(
    inner: Arc<CacheInner>,
    ws_key: String,
    ws_root: PathBuf,
) -> Option<WatcherEntry> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_IO_PENDING, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED,
        FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_CREATION,
        FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
        FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING, ReadDirectoryChangesW,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, INFINITE, ResetEvent, WaitForMultipleObjects,
    };

    let wide: Vec<u16> = ws_root
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let dir_handle: HANDLE = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            std::ptr::null_mut(),
        )
    };
    if dir_handle == INVALID_HANDLE_VALUE || dir_handle.is_null() {
        return None;
    }

    let io_event: HANDLE = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    let stop_event: HANDLE = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if io_event.is_null() || stop_event.is_null() {
        unsafe {
            CloseHandle(dir_handle);
            if !io_event.is_null() {
                CloseHandle(io_event);
            }
            if !stop_event.is_null() {
                CloseHandle(stop_event);
            }
        }
        return None;
    }

    let dir_raw = dir_handle as usize;
    let io_raw = io_event as usize;
    let stop_raw = stop_event as usize;
    let stop = Arc::new(AtomicBool::new(false));
    let healthy = Arc::new(AtomicBool::new(true));
    let stop_flag = Arc::clone(&stop);
    let healthy_flag = Arc::clone(&healthy);

    let thread = std::thread::Builder::new()
        .name(format!("gptc-fs-watch"))
        .spawn(move || {
            let dir_h = dir_raw as HANDLE;
            let io_h = io_raw as HANDLE;
            let stop_h = stop_raw as HANDLE;
            let mut buf = vec![0u32; 16 * 1024]; // 64 KiB aligned to 4 bytes

            while !stop_flag.load(Ordering::Acquire) {
                unsafe {
                    ResetEvent(io_h);
                }
                let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
                overlapped.hEvent = io_h;
                let mut bytes_returned: u32 = 0;

                let ok = unsafe {
                    ReadDirectoryChangesW(
                        dir_h,
                        buf.as_mut_ptr().cast::<c_void>(),
                        (buf.len() * std::mem::size_of::<u32>()) as u32,
                        1, // bWatchSubtree = TRUE
                        FILE_NOTIFY_CHANGE_FILE_NAME
                            | FILE_NOTIFY_CHANGE_DIR_NAME
                            | FILE_NOTIFY_CHANGE_SIZE
                            | FILE_NOTIFY_CHANGE_LAST_WRITE
                            | FILE_NOTIFY_CHANGE_CREATION,
                        &mut bytes_returned,
                        &mut overlapped,
                        None,
                    )
                };
                if ok == 0 {
                    let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
                    if err != ERROR_IO_PENDING {
                        healthy_flag.store(false, Ordering::Release);
                        inner.invalidate_paths_from_watcher(&ws_key, &ws_root, &[]);
                        break;
                    }
                }

                let handles = [stop_h, io_h];
                let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                if wait == WAIT_OBJECT_0 || stop_flag.load(Ordering::Acquire) {
                    unsafe {
                        CancelIoEx(dir_h, &overlapped);
                    }
                    break;
                }
                if wait != WAIT_OBJECT_0 + 1 {
                    healthy_flag.store(false, Ordering::Release);
                    inner.invalidate_paths_from_watcher(&ws_key, &ws_root, &[]);
                    break;
                }

                let mut transferred: u32 = 0;
                let got = unsafe { GetOverlappedResult(dir_h, &overlapped, &mut transferred, 0) };
                if got == 0 || transferred == 0 {
                    // Buffer overflow or error -> conservatively invalidate whole workspace
                    inner.invalidate_paths_from_watcher(&ws_key, &ws_root, &[]);
                    continue;
                }

                let byte_slice = unsafe {
                    std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), transferred as usize)
                };
                let mut changed = Vec::new();
                let mut offset = 0usize;
                loop {
                    if offset + std::mem::size_of::<FILE_NOTIFY_INFORMATION>() > byte_slice.len() {
                        break;
                    }
                    let info = unsafe {
                        &*(byte_slice.as_ptr().add(offset).cast::<FILE_NOTIFY_INFORMATION>())
                    };
                    let name_len_bytes = info.FileNameLength as usize;
                    let name_start = offset + std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName);
                    if name_start + name_len_bytes <= byte_slice.len() {
                        let u16_count = name_len_bytes / 2;
                        let name_u16 = unsafe {
                            std::slice::from_raw_parts(
                                byte_slice.as_ptr().add(name_start).cast::<u16>(),
                                u16_count,
                            )
                        };
                        let rel = String::from_utf16_lossy(name_u16);
                        if matches!(
                            info.Action,
                            FILE_ACTION_ADDED
                                | FILE_ACTION_REMOVED
                                | FILE_ACTION_MODIFIED
                                | FILE_ACTION_RENAMED_OLD_NAME
                                | FILE_ACTION_RENAMED_NEW_NAME
                        ) {
                            changed.push(ws_root.join(&rel));
                        }
                    }
                    if info.NextEntryOffset == 0 {
                        break;
                    }
                    offset += info.NextEntryOffset as usize;
                }
                inner.invalidate_paths_from_watcher(&ws_key, &ws_root, &changed);
            }

            unsafe {
                CloseHandle(dir_h);
                CloseHandle(io_h);
                CloseHandle(stop_h);
            }
        })
        .ok()?;

    Some(WatcherEntry {
        stop,
        healthy,
        started_at: Instant::now(),
        stop_event: stop_raw,
        thread: Some(thread),
    })
}

impl ToolCache {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(CacheInner {
                files: Mutex::new(FileCacheState::new()),
                dir_indexes: Mutex::new(HashMap::new()),
                grep_results: Mutex::new(HashMap::new()),
                ws_generations: RwLock::new(HashMap::new()),
                global_generation: AtomicU64::new(0),
                meta_workspaces: RwLock::new(None),
                meta_approval_mode: RwLock::new(None),
                meta_approved_prefixes: RwLock::new(None),
                meta_auth_state: RwLock::new(None),
                agents_docs: Mutex::new(HashMap::new()),
                session_reads: Mutex::new(HashMap::new()),
                watchers: Mutex::new(HashMap::new()),
                watcher_events: AtomicU64::new(0),
            }),
        }
    }

    fn ensure_watcher(&self, ws_path: &str, ws_root: &Path) -> bool {
        #[cfg(windows)]
        {
            let ws_key = crate::db::normalize_workspace_key(ws_path);
            let Ok(mut map) = self.inner.watchers.lock() else {
                return false;
            };
            if let Some(existing) = map.get(&ws_key) {
                return existing.healthy.load(Ordering::Acquire)
                    && existing.started_at.elapsed() >= Duration::from_millis(50);
            }
            if map.len() >= 12 {
                return false;
            }
            let canon = clean_canonical_path(ws_root).unwrap_or_else(|_| ws_root.to_path_buf());
            if let Some(entry) = start_windows_watcher(Arc::clone(&self.inner), ws_key.clone(), canon) {
                map.insert(ws_key, entry);
            }
            // Newly started watcher needs ~50ms to warm up before trusting mtime-only hits
            false
        }
        #[cfg(not(windows))]
        {
            let _ = (ws_path, ws_root);
            false
        }
    }

    pub fn list_workspaces_cached<F>(
        &self,
        version: u64,
        loader: F,
    ) -> anyhow::Result<Vec<WorkspaceFolder>>
    where
        F: FnOnce() -> anyhow::Result<Vec<WorkspaceFolder>>,
    {
        cached_meta_get_or_load(&self.inner.meta_workspaces, version, loader)
    }

    pub fn approval_mode_cached<F>(&self, version: u64, loader: F) -> anyhow::Result<ApprovalMode>
    where
        F: FnOnce() -> anyhow::Result<ApprovalMode>,
    {
        cached_meta_get_or_load(&self.inner.meta_approval_mode, version, loader)
    }

    pub fn list_approved_prefixes_cached<F>(
        &self,
        version: u64,
        loader: F,
    ) -> anyhow::Result<Vec<String>>
    where
        F: FnOnce() -> anyhow::Result<Vec<String>>,
    {
        cached_meta_get_or_load(&self.inner.meta_approved_prefixes, version, loader)
    }

    pub fn auth_state_cached<F>(&self, version: u64, loader: F) -> anyhow::Result<(String, bool)>
    where
        F: FnOnce() -> anyhow::Result<(String, bool)>,
    {
        cached_meta_get_or_load(&self.inner.meta_auth_state, version, loader)
    }

    pub fn load_workspace_agents_md(&self, ws_path: &str) -> Option<String> {
        let ws_key = crate::db::normalize_workspace_key(ws_path);
        let ws_root_path = Path::new(ws_path);

        // Fast-path: check cached path/absence via single symlink_metadata without canonicalizing
        if let Ok(guard) = self.inner.agents_docs.lock() {
            if let Some(hit) = guard.get(&ws_key) {
                match (&hit.resolved_path, hit.file_name) {
                    (Some(cached_p), Some(fname)) => {
                        // If AGENTS.md was cached, make sure AGENTS.override.md wasn't newly created
                        let override_exists = fname != "AGENTS.override.md"
                            && std::fs::symlink_metadata(ws_root_path.join("AGENTS.override.md")).is_ok();
                        if !override_exists {
                            if let Ok(sym_meta) = std::fs::symlink_metadata(cached_p) {
                                let (mtime_ns, _, _) = file_timestamps_ns(&sym_meta);
                                if !is_windows_reparse_junction_or_symlink(&sym_meta)
                                    && sym_meta.is_file()
                                    && mtime_ns > 0
                                    && mtime_ns == hit.mtime_ns
                                    && sym_meta.len() == hit.byte_len
                                {
                                    return hit.content.clone();
                                }
                            }
                        }
                    }
                    (None, None) => {
                        let has_any = std::fs::symlink_metadata(ws_root_path.join("AGENTS.override.md")).is_ok()
                            || std::fs::symlink_metadata(ws_root_path.join("AGENTS.md")).is_ok();
                        if !has_any {
                            return None;
                        }
                    }
                    _ => {}
                }
            }
        }

        let root = clean_canonical_path(ws_root_path).ok()?;
        let fake_ws = [WorkspaceFolder {
            id: 0,
            path: root.to_string_lossy().to_string(),
            name: String::new(),
            enabled: true,
            is_active: true,
            created_at: String::new(),
        }];
        let mut chosen: Option<(&'static str, PathBuf, u128, u64)> = None;
        for name in ["AGENTS.override.md", "AGENTS.md"] {
            let candidate = root.join(name);
            let Ok(sym_meta) = std::fs::symlink_metadata(&candidate) else {
                continue;
            };
            if is_windows_reparse_junction_or_symlink(&sym_meta)
                || !sym_meta.is_file()
                || sym_meta.len() == 0
            {
                continue;
            }
            let Ok((resolved, _)) = resolve_in_workspaces(&fake_ws, Some(name), false) else {
                continue;
            };
            if is_sensitive_path(&resolved) {
                continue;
            }
            let (mtime_ns, _, _) = file_timestamps_ns(&sym_meta);
            chosen = Some((name, resolved, mtime_ns, sym_meta.len()));
            break;
        }

        let Some((file_name, candidate_path, mtime_ns, byte_len)) = chosen else {
            if let Ok(mut guard) = self.inner.agents_docs.lock() {
                guard.insert(
                    ws_key,
                    CachedAgentsDoc {
                        resolved_path: None,
                        file_name: None,
                        mtime_ns: 0,
                        byte_len: 0,
                        content: None,
                    },
                );
            }
            return None;
        };

        let file = open_file_with_retry(&candidate_path).ok()?;
        let mut buf = Vec::with_capacity((byte_len as usize).min(MAX_AGENTS_MD_BYTES + 64));
        file.take((MAX_AGENTS_MD_BYTES + 64) as u64)
            .read_to_end(&mut buf)
            .ok()?;
        let raw = String::from_utf8_lossy(&buf);
        let trimmed = raw.trim();
        let content = if trimmed.is_empty() {
            None
        } else if trimmed.len() > MAX_AGENTS_MD_BYTES {
            const TRUNC_NOTE: &str = "\n...[AGENTS.md truncado em 12 KiB]";
            let cut = floor_char_boundary_utf8(
                trimmed,
                MAX_AGENTS_MD_BYTES.saturating_sub(TRUNC_NOTE.len()),
            );
            Some(format!("{}{}", &trimmed[..cut], TRUNC_NOTE))
        } else {
            Some(trimmed.to_string())
        };

        if mtime_ns > 0 {
            if let Ok(mut guard) = self.inner.agents_docs.lock() {
                guard.insert(
                    ws_key,
                    CachedAgentsDoc {
                        resolved_path: Some(candidate_path),
                        file_name: Some(file_name),
                        mtime_ns,
                        byte_len,
                        content: content.clone(),
                    },
                );
            }
        }

        content
    }

    pub fn stats(&self) -> ToolCacheStats {
        let (cached_files, cached_bytes) = self
            .inner
            .files
            .lock()
            .map(|g| (g.entries.len(), g.total_bytes))
            .unwrap_or((0, 0));
        let dir_indexes = self.inner.dir_indexes.lock().map(|g| g.len()).unwrap_or(0);
        let grep_entries = self.inner.grep_results.lock().map(|g| g.len()).unwrap_or(0);
        let session_read_keys = self.inner.session_reads.lock().map(|g| g.len()).unwrap_or(0);
        let active_watchers = self
            .inner
            .watchers
            .lock()
            .map(|g| {
                g.values()
                    .filter(|w| w.healthy.load(Ordering::Acquire))
                    .count()
            })
            .unwrap_or(0);
        ToolCacheStats {
            cached_files,
            cached_bytes,
            dir_indexes,
            grep_entries,
            session_read_keys,
            active_watchers,
            watcher_events: self.inner.watcher_events.load(Ordering::Acquire),
        }
    }

    pub fn bump_workspace(&self, ws_path: Option<&str>) {
        match ws_path {
            Some(p) => {
                let key = crate::db::normalize_workspace_key(p);
                let canon_prefix = clean_canonical_path(Path::new(p)).unwrap_or_else(|_| PathBuf::from(p));
                if let Ok(mut gens) = self.inner.ws_generations.write() {
                    let entry = gens.entry(key.clone()).or_insert(0);
                    *entry = entry.wrapping_add(1);
                }
                if let Ok(mut idxs) = self.inner.dir_indexes.lock() {
                    idxs.remove(&key);
                }
                if let Ok(mut agents) = self.inner.agents_docs.lock() {
                    agents.remove(&key);
                }
                if let Ok(mut files) = self.inner.files.lock() {
                    files.remove_under_prefix(&canon_prefix);
                }
                if let Ok(mut reads) = self.inner.session_reads.lock() {
                    reads.retain(|k, _| !path_starts_with_ci(&k.path, &canon_prefix));
                }
                if let Ok(mut greps) = self.inner.grep_results.lock() {
                    greps.retain(|_, v| v.ws_key != key);
                }
            }
            None => {
                self.inner.global_generation.fetch_add(1, Ordering::AcqRel);
                if let Ok(mut gens) = self.inner.ws_generations.write() {
                    gens.clear();
                }
                if let Ok(mut idxs) = self.inner.dir_indexes.lock() {
                    idxs.clear();
                }
                if let Ok(mut files) = self.inner.files.lock() {
                    files.entries.clear();
                    files.lru.clear();
                    files.total_bytes = 0;
                }
                if let Ok(mut reads) = self.inner.session_reads.lock() {
                    reads.clear();
                }
                if let Ok(mut agents) = self.inner.agents_docs.lock() {
                    agents.clear();
                }
                if let Ok(mut greps) = self.inner.grep_results.lock() {
                    greps.clear();
                }
            }
        }
    }

    fn current_generation(&self, ws_path: &str) -> u64 {
        let key = crate::db::normalize_workspace_key(ws_path);
        let ws_gen = self
            .inner
            .ws_generations
            .read()
            .ok()
            .and_then(|g| g.get(&key).copied())
            .unwrap_or(0);
        let global_gen = self.inner.global_generation.load(Ordering::Acquire);
        global_gen.wrapping_mul(1_000_003).wrapping_add(ws_gen)
    }

    pub fn inspect_read_metadata(
        &self,
        workspaces: &[WorkspaceFolder],
        path: &str,
    ) -> anyhow::Result<(PathBuf, String, bool)> {
        let (resolved, ws) = resolve_in_workspaces(workspaces, Some(path), false)?;
        let meta = std::fs::symlink_metadata(&resolved)?;
        if is_windows_reparse_junction_or_symlink(&meta) {
            return Err(anyhow::anyhow!(
                "Leitura bloqueada por symlink/junction no caminho: {}",
                resolved.display()
            ));
        }
        if !meta.is_file() {
            return Err(anyhow::anyhow!(
                "Arquivo nao encontrado: {}",
                resolved.display()
            ));
        }
        let sensitive = is_sensitive_path(&resolved);
        Ok((resolved, ws.path, sensitive))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn read_file_resolved(
        &self,
        resolved: &Path,
        ws_path: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
        max_bytes: Option<usize>,
        dedup_chat_id: Option<i64>,
        force: bool,
    ) -> anyhow::Result<(String, String, bool)> {
        if let (Some(s), Some(e)) = (start_line, end_line) {
            let s_clamped = s.max(1);
            if e < s_clamped {
                return Err(anyhow::anyhow!(
                    "end_line ({e}) menor que start_line ({s_clamped})"
                ));
            }
        }

        let watcher_active = self.ensure_watcher(ws_path, Path::new(ws_path));
        // Stat BEFORE opening to avoid triggering OneDrive RECALL_ON_OPEN on cache hits or cloud-file checks
        let meta = std::fs::symlink_metadata(resolved)?;
        if is_windows_reparse_junction_or_symlink(&meta) {
            return Err(anyhow::anyhow!(
                "Leitura bloqueada por symlink/junction: {}",
                resolved.display()
            ));
        }
        if !meta.is_file() {
            return Err(anyhow::anyhow!(
                "Arquivo nao encontrado: {}",
                resolved.display()
            ));
        }

        let (mtime_ns, ctime_ns, modified_sys) = file_timestamps_ns(&meta);
        let byte_len = meta.len();
        let max_b = max_bytes.unwrap_or(65_536).min(262_144);
        let sensitive = is_sensitive_path(resolved);

        // Large files (> MAX_READABLE_FILE_BYTES or > MAX_CACHED_FILE_BYTES when sliced):
        // stream directly in O(1) RAM!
        if byte_len > MAX_READABLE_FILE_BYTES {
            if is_onedrive_cloud_placeholder(&meta) {
                return Err(anyhow::anyhow!(
                    "Arquivo OneDrive online-only muito grande ({} bytes) — hidrate antes de ler: {}",
                    byte_len,
                    resolved.display()
                ));
            }
            let out = read_large_file_streaming(resolved, start_line, end_line, max_b)?;
            return Ok((out, ws_path.to_string(), sensitive));
        }

        // Defeat coarse NTFS mtime tick races (< 60ms) when writing+reading in tight succession
        let within_ntfs_tick = modified_sys
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age < NTFS_TICK_GUARD_WINDOW);

        let cached_entry = if !within_ntfs_tick && mtime_ns > 0 && byte_len > 0 {
            let mut guard = self.inner.files.lock().map_err(|_| anyhow::anyhow!("cache lock"))?;
            let hit = guard
                .entries
                .get(resolved)
                .filter(|e| {
                    e.mtime_ns == mtime_ns
                        && e.ctime_ns == ctime_ns
                        && e.byte_len == byte_len
                        && (watcher_active || e.cached_at.elapsed() < Duration::from_secs(2))
                })
                .cloned();
            if hit.is_some() {
                guard.touch_lru(resolved);
            }
            hit
        } else {
            None
        };

        let entry = match cached_entry {
            Some(e) => e,
            None => {
                let mut file = open_file_with_retry(resolved)?;
                let mut raw_bytes = Vec::with_capacity(byte_len as usize);
                file.by_ref()
                    .take(MAX_READABLE_FILE_BYTES + 1)
                    .read_to_end(&mut raw_bytes)?;
                if raw_bytes.len() as u64 > MAX_READABLE_FILE_BYTES {
                    let out = read_large_file_streaming(resolved, start_line, end_line, max_b)?;
                    return Ok((out, ws_path.to_string(), sensitive));
                }
                if raw_bytes[..raw_bytes.len().min(512)].contains(&0)
                    && !raw_bytes.starts_with(&[0xFF, 0xFE])
                    && !raw_bytes.starts_with(&[0xFE, 0xFF])
                {
                    return Err(anyhow::anyhow!(
                        "Arquivo binario nao suportado em read_file: {}",
                        resolved.display()
                    ));
                }
                let (text, encoding_label) = decode_text_lossy_with_encoding(&raw_bytes);
                let has_crlf = text.contains("\r\n");
                let base_ptr = text.as_ptr() as usize;
                let spans: Vec<(usize, usize)> = text
                    .lines()
                    .map(|ln| (ln.as_ptr() as usize - base_ptr, ln.len()))
                    .collect();
                let loaded = CachedFileEntry {
                    mtime_ns,
                    ctime_ns,
                    byte_len,
                    cached_at: Instant::now(),
                    has_crlf,
                    encoding_label,
                    text: Arc::new(text),
                    line_spans: Arc::new(spans),
                    sensitive,
                };
                if loaded.text.len() <= MAX_CACHED_FILE_BYTES && mtime_ns > 0 {
                    if let Ok(mut guard) = self.inner.files.lock() {
                        guard.insert(resolved.to_path_buf(), loaded.clone());
                    }
                }
                loaded
            }
        };

        let total = entry.line_spans.len();
        if total == 0 {
            return Ok((
                format!("Arquivo vazio: {}", resolved.display()),
                ws_path.to_string(),
                entry.sensitive,
            ));
        }

        let start = start_line.unwrap_or(1).max(1);
        if start > total {
            return Err(anyhow::anyhow!(
                "start_line ({start}) excede o total de linhas ({total})"
            ));
        }
        let target_end = end_line.unwrap_or(start.saturating_add(399));
        let end = target_end.min(total);

        let eol = if entry.has_crlf { "CRLF" } else { "LF" };
        let mut out = format!(
            "Arquivo: {} (linhas {}-{} de {}) [{}, {}]\n",
            resolved.display(),
            start,
            end,
            total,
            entry.encoding_label,
            eol
        );
        let mut truncated_by_bytes = false;
        let raw_str = entry.text.as_str();
        for idx in (start - 1)..end {
            let (off, len) = entry.line_spans[idx];
            let line = &raw_str[off..off + len];
            let row = format!("{:>5}: {}\n", idx + 1, line);
            if out.len() + row.len() > max_b {
                out.push_str("\n...[limite de bytes atingido; use start_line/end_line]");
                truncated_by_bytes = true;
                break;
            }
            out.push_str(&row);
        }

        if let Some(chat_id) = dedup_chat_id {
            if !truncated_by_bytes && !within_ntfs_tick && mtime_ns > 0 && out.len() >= DEDUP_MIN_BYTES {
                let key = ReadDedupKey {
                    chat_id,
                    path: resolved.to_path_buf(),
                    start_line: start,
                    end_line: end,
                    max_bytes: max_b,
                };
                let mut reads = self
                    .inner
                    .session_reads
                    .lock()
                    .map_err(|_| anyhow::anyhow!("dedup lock"))?;
                if reads.len() > MAX_SESSION_READ_KEYS {
                    reads.clear();
                }

                if force {
                    reads.insert(
                        key,
                        ReadDedupState {
                            mtime_ns,
                            ctime_ns,
                            byte_len,
                            hinted_last_time: false,
                        },
                    );
                    return Ok((out, ws_path.to_string(), entry.sensitive));
                }

                if let Some(prev) = reads.get_mut(&key) {
                    if prev.mtime_ns == mtime_ns
                        && prev.ctime_ns == ctime_ns
                        && prev.byte_len == byte_len
                    {
                        if !prev.hinted_last_time {
                            prev.hinted_last_time = true;
                            return Ok((
                                format!(
                                    "Arquivo inalterado desde a leitura anterior neste chat: {} (linhas {}-{} de {}). Se o contexto anterior tiver sido resumido, chame novamente ou passe force=true.",
                                    resolved.display(),
                                    start,
                                    end,
                                    total
                                ),
                                ws_path.to_string(),
                                entry.sensitive,
                            ));
                        }
                        prev.hinted_last_time = false;
                        return Ok((out, ws_path.to_string(), entry.sensitive));
                    }
                }

                reads.insert(
                    key,
                    ReadDedupState {
                        mtime_ns,
                        ctime_ns,
                        byte_len,
                        hinted_last_time: false,
                    },
                );
            }
        }

        Ok((out, ws_path.to_string(), entry.sensitive))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn read_file_cached(
        &self,
        workspaces: &[WorkspaceFolder],
        path: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
        max_bytes: Option<usize>,
        dedup_chat_id: Option<i64>,
        force: bool,
    ) -> anyhow::Result<(String, String, bool)> {
        let (resolved, ws_path, _) = self.inspect_read_metadata(workspaces, path)?;
        self.read_file_resolved(
            &resolved,
            &ws_path,
            start_line,
            end_line,
            max_bytes,
            dedup_chat_id,
            force,
        )
    }

    fn get_or_build_dir_index(
        &self,
        ws_path: &str,
        ws_root: &Path,
    ) -> anyhow::Result<(Arc<Vec<IndexedEntry>>, bool)> {
        let watcher_active = self.ensure_watcher(ws_path, ws_root);
        let ws_key = crate::db::normalize_workspace_key(ws_path);
        let gen = self.current_generation(ws_path);
        let ttl = if watcher_active {
            Duration::from_secs(300)
        } else {
            DIR_INDEX_TTL
        };
        if let Ok(guard) = self.inner.dir_indexes.lock() {
            if let Some(hit) = guard.get(&ws_key) {
                if hit.generation == gen && hit.built_at.elapsed() < ttl {
                    return Ok((Arc::clone(&hit.entries), hit.truncated));
                }
            }
        }

        let canon_root = clean_canonical_path(ws_root).unwrap_or_else(|_| ws_root.to_path_buf());
        let mut builder = WalkBuilder::new(&canon_root);
        builder
            .hidden(false)
            .git_ignore(true)
            .require_git(false)
            .filter_entry(|e| {
                if e.depth() == 0 {
                    return true;
                }
                let name = e.file_name().to_string_lossy();
                !matches!(
                    name.as_ref(),
                    ".git"
                        | "node_modules"
                        | "target"
                        | ".gpt-code-target"
                        | ".venv"
                        | "venv"
                        | "__pycache__"
                )
            });

        let collected = Mutex::new(Vec::<IndexedEntry>::new());
        let count = std::sync::atomic::AtomicUsize::new(0);
        let truncated_flag = AtomicBool::new(false);

        builder.build_parallel().run(|| {
            let canon_root = &canon_root;
            let collected = &collected;
            let count = &count;
            let truncated_flag = &truncated_flag;
            Box::new(move |item_res| {
                if count.load(Ordering::Relaxed) >= MAX_DIR_INDEX_ENTRIES {
                    truncated_flag.store(true, Ordering::Relaxed);
                    return ignore::WalkState::Quit;
                }
                let Ok(item) = item_res else {
                    return ignore::WalkState::Continue;
                };
                let p = item.path();
                if p == canon_root {
                    return ignore::WalkState::Continue;
                }
                let Some(rel) = relative_forward_slash(p, canon_root) else {
                    return ignore::WalkState::Continue;
                };
                if rel.is_empty() {
                    return ignore::WalkState::Continue;
                }
                let is_dir = item.file_type().is_some_and(|ft| ft.is_dir());
                let depth = item.depth();
                let n = count.fetch_add(1, Ordering::Relaxed);
                if n >= MAX_DIR_INDEX_ENTRIES {
                    truncated_flag.store(true, Ordering::Relaxed);
                    return ignore::WalkState::Quit;
                }
                if let Ok(mut g) = collected.lock() {
                    g.push(IndexedEntry {
                        rel_path: rel,
                        is_dir,
                        depth,
                    });
                }
                ignore::WalkState::Continue
            })
        });

        let mut entries = collected.into_inner().unwrap_or_default();
        entries.sort_by(|a, b| a.depth.cmp(&b.depth).then_with(|| a.rel_path.cmp(&b.rel_path)));
        let truncated = truncated_flag.load(Ordering::Relaxed);
        let arc_entries = Arc::new(entries);

        if let Ok(mut guard) = self.inner.dir_indexes.lock() {
            if guard.len() >= MAX_DIR_INDEX_WORKSPACES && !guard.contains_key(&ws_key) {
                if let Some(oldest_k) = guard
                    .iter()
                    .min_by_key(|(_, v)| v.built_at)
                    .map(|(k, _)| k.clone())
                {
                    guard.remove(&oldest_k);
                }
            }
            guard.insert(
                ws_key,
                CachedDirIndex {
                    generation: gen,
                    built_at: Instant::now(),
                    truncated,
                    entries: Arc::clone(&arc_entries),
                },
            );
        }
        Ok((arc_entries, truncated))
    }

    pub fn list_dir_cached(
        &self,
        workspaces: &[WorkspaceFolder],
        path: Option<&str>,
        depth: Option<usize>,
        limit: Option<usize>,
    ) -> anyhow::Result<(String, String)> {
        self.list_dir_paged(workspaces, path, depth, None, limit)
    }

    pub fn list_dir_paged(
        &self,
        workspaces: &[WorkspaceFolder],
        path: Option<&str>,
        depth: Option<usize>,
        offset: Option<usize>,
        limit: Option<usize>,
    ) -> anyhow::Result<(String, String)> {
        let (resolved, ws) = resolve_in_workspaces(workspaces, path, false)?;
        if !resolved.is_dir() {
            return Err(anyhow::anyhow!(
                "Caminho nao e um diretorio: {}",
                resolved.display()
            ));
        }
        let max_depth = depth.unwrap_or(2).clamp(1, 5);
        let max_items = limit.unwrap_or(200).clamp(1, 500);
        let start_off = offset.unwrap_or(0);

        let ws_root = Path::new(&ws.path);
        let (index, index_truncated) = self.get_or_build_dir_index(&ws.path, ws_root)?;

        let canon_root = clean_canonical_path(ws_root).unwrap_or_else(|_| ws_root.to_path_buf());
        let rel_base = relative_forward_slash(&resolved, &canon_root).unwrap_or_default();
        let base_depth = if rel_base.is_empty() {
            0
        } else {
            rel_base.split('/').count()
        };
        let prefix = if rel_base.is_empty() {
            String::new()
        } else {
            format!("{rel_base}/")
        };

        let mut matched: Vec<String> = Vec::new();
        for item in index.iter() {
            if item.depth > base_depth + max_depth {
                continue;
            }
            let rel = if prefix.is_empty() {
                item.rel_path.as_str()
            } else if let Some(stripped) = item.rel_path.strip_prefix(&prefix) {
                stripped
            } else {
                continue;
            };
            if rel.is_empty() {
                continue;
            }
            if item.is_dir {
                matched.push(format!("{rel}/"));
            } else {
                matched.push(rel.to_string());
            }
        }
        // Depth-fair slice first, then sort alphabetically when offset is 0 and not truncated,
        // or preserve clean sorted paging
        let total_matched = matched.len();
        let mut page: Vec<String> = matched
            .into_iter()
            .skip(start_off)
            .take(max_items)
            .collect();
        page.sort();

        let trunc_note = if start_off + page.len() < total_matched || index_truncated {
            format!(" [total={total_matched}, offset={start_off}, truncated=true]")
        } else {
            String::new()
        };
        let header = format!(
            "Diretorio: {} ({} itens, profundidade max {}){}\n",
            resolved.display(),
            page.len(),
            max_depth,
            trunc_note
        );
        Ok((format!("{header}{}", page.join("\n")), ws.path))
    }

    pub fn find_files_cached(
        &self,
        workspaces: &[WorkspaceFolder],
        pattern: &str,
        path: Option<&str>,
        limit: Option<usize>,
    ) -> anyhow::Result<(String, String)> {
        self.find_files_paged(workspaces, pattern, path, None, limit)
    }

    pub fn find_files_paged(
        &self,
        workspaces: &[WorkspaceFolder],
        pattern: &str,
        path: Option<&str>,
        offset: Option<usize>,
        limit: Option<usize>,
    ) -> anyhow::Result<(String, String)> {
        let (resolved, ws) = resolve_in_workspaces(workspaces, path, false)?;
        let max_items = limit.unwrap_or(150).clamp(1, 500);
        let start_off = offset.unwrap_or(0);
        let matcher = compile_wildcard_matcher(pattern);

        let ws_root = Path::new(&ws.path);
        let (index, _) = self.get_or_build_dir_index(&ws.path, ws_root)?;
        let canon_root = clean_canonical_path(ws_root).unwrap_or_else(|_| ws_root.to_path_buf());
        let rel_base = relative_forward_slash(&resolved, &canon_root).unwrap_or_default();
        let prefix = if rel_base.is_empty() {
            String::new()
        } else {
            format!("{rel_base}/")
        };

        let mut matched = Vec::new();
        for item in index.iter() {
            if item.is_dir {
                continue;
            }
            let rel = if prefix.is_empty() {
                item.rel_path.as_str()
            } else if let Some(stripped) = item.rel_path.strip_prefix(&prefix) {
                stripped
            } else {
                continue;
            };
            if matcher.is_match(rel) {
                matched.push(rel.to_string());
            }
        }
        matched.sort();
        let total = matched.len();
        let page: Vec<String> = matched.into_iter().skip(start_off).take(max_items).collect();

        if page.is_empty() {
            return Ok((
                format!(
                    "Nenhum arquivo encontrado para '{}' em {}",
                    pattern,
                    resolved.display()
                ),
                ws.path,
            ));
        }
        let mut body = page.join("\n");
        if start_off + page.len() < total {
            body.push_str(&format!(
                "\n...[mostrando {}-{} de {total}; use offset={}]",
                start_off + 1,
                start_off + page.len(),
                start_off + page.len()
            ));
        }
        Ok((body, ws.path))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn grep_files_cached<F>(
        &self,
        workspaces: &[WorkspaceFolder],
        pattern: &str,
        path: Option<&str>,
        glob_filter: Option<&str>,
        case_insensitive: bool,
        limit: Option<usize>,
        uncached_runner: F,
    ) -> anyhow::Result<(String, String)>
    where
        F: FnOnce() -> anyhow::Result<(String, String)>,
    {
        let (resolved, ws) = resolve_in_workspaces(workspaces, path, false)?;
        let ws_root = Path::new(&ws.path);
        let watcher_active = self.ensure_watcher(&ws.path, ws_root);
        let canon_root = clean_canonical_path(ws_root).unwrap_or_else(|_| ws_root.to_path_buf());
        let target_rel = relative_forward_slash(&resolved, &canon_root).unwrap_or_default();
        let max_matches = limit.unwrap_or(100).clamp(1, 300);
        let gen = self.current_generation(&ws.path);
        let ws_key = crate::db::normalize_workspace_key(&ws.path);
        let ttl = if watcher_active {
            Duration::from_secs(120)
        } else {
            GREP_CACHE_TTL
        };

        let key = GrepKey {
            ws_path: ws_key.clone(),
            target_rel,
            pattern: pattern.to_string(),
            glob: glob_filter.unwrap_or("").to_string(),
            case_insensitive,
            limit: max_matches,
        };

        if let Ok(guard) = self.inner.grep_results.lock() {
            if let Some(hit) = guard.get(&key) {
                if hit.generation == gen && hit.built_at.elapsed() < ttl {
                    return Ok((hit.output.clone(), ws.path));
                }
            }
        }

        let (text, out_ws) = uncached_runner()?;
        if let Ok(mut guard) = self.inner.grep_results.lock() {
            if guard.len() >= MAX_GREP_ENTRIES {
                guard.clear();
            }
            guard.insert(
                key,
                CachedGrepEntry {
                    ws_key,
                    generation: gen,
                    built_at: Instant::now(),
                    output: text.clone(),
                },
            );
        }
        Ok((text, out_ws))
    }
}

fn relative_forward_slash(path: &Path, base: &Path) -> Option<String> {
    if let Ok(rel) = path.strip_prefix(base) {
        return Some(rel.to_string_lossy().replace('\\', "/"));
    }
    #[cfg(windows)]
    {
        let p_norm = path.to_string_lossy().replace('\\', "/");
        let b_norm = base
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string();
        if p_norm.eq_ignore_ascii_case(&b_norm) {
            return Some(String::new());
        }
        if p_norm.len() > b_norm.len()
            && p_norm[..b_norm.len()].eq_ignore_ascii_case(&b_norm)
            && p_norm.as_bytes().get(b_norm.len()) == Some(&b'/')
        {
            return Some(p_norm[b_norm.len() + 1..].to_string());
        }
    }
    None
}

fn cached_meta_get_or_load<T: Clone, F>(
    slot: &RwLock<Option<(u64, T)>>,
    version: u64,
    loader: F,
) -> anyhow::Result<T>
where
    F: FnOnce() -> anyhow::Result<T>,
{
    if let Ok(g) = slot.read() {
        if let Some((cached_ver, ref cached)) = *g {
            if cached_ver == version {
                return Ok(cached.clone());
            }
        }
    }
    let fresh = loader()?;
    if let Ok(mut g) = slot.write() {
        *g = Some((version, fresh.clone()));
    }
    Ok(fresh)
}

fn floor_char_boundary_utf8(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut i = max_bytes;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod ab_tool_cache_bench {
    use super::*;
    use crate::db::Database;
    use crate::fs_tools::{
        find_files_in_workspace, grep_in_workspace, list_directory, read_file_slice,
    };
    use crate::patch::{execute_prepared_patch, prepare_patch};
    use crate::security::clean_canonical_path;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    struct BenchTmp(PathBuf);
    impl BenchTmp {
        fn new(tag: &str) -> Self {
            let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "gpt_code_ab_{tag}_{}_{}",
                std::process::id(),
                n
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for BenchTmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn real_repo_root() -> PathBuf {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        manifest_dir.parent().unwrap().to_path_buf()
    }

    fn setup_db_for_workspace(tmp_dir: &Path, ws_dir: &Path) -> (Database, Vec<WorkspaceFolder>) {
        let db = Database::open(&tmp_dir.join("bench.db")).unwrap();
        let canon = clean_canonical_path(ws_dir).unwrap();
        let name = canon
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("repo")
            .to_string();
        db.add_workspace(&canon.to_string_lossy(), &name).unwrap();
        let wss = db.list_workspaces().unwrap();
        (db, wss)
    }

    #[test]
    fn ab_1_strike_dedup_and_turn_invalidation() {
        let tmp = BenchTmp::new("dedup");
        let ws = tmp.0.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let mut big = String::new();
        for i in 1..=80 {
            big.push_str(&format!("const line_{i} = 'conteudo suficientemente longo para passar de 1500 bytes';\n"));
        }
        std::fs::write(ws.join("big.ts"), &big).unwrap();
        std::fs::write(ws.join("tiny.ts"), "export const x = 1;\n").unwrap();

        let (_db, wss) = setup_db_for_workspace(&tmp.0, &ws);
        let cache = ToolCache::new();
        // Wait briefly past NTFS tick guard window so cache dedup activates
        std::thread::sleep(Duration::from_millis(80));

        // Small file (< 1500 bytes) never gets deduplicated
        let (t1, _, _) = cache.read_file_cached(&wss, "tiny.ts", Some(1), Some(10), None, Some(1), false).unwrap();
        let (t2, _, _) = cache.read_file_cached(&wss, "tiny.ts", Some(1), Some(10), None, Some(1), false).unwrap();
        assert_eq!(t1, t2);
        assert!(t2.contains("export const x = 1;"));

        // 1-strike dedup on large unchanged file (>= 1500 bytes)
        let (b1, _, _) = cache.read_file_cached(&wss, "big.ts", Some(1), None, None, Some(1), false).unwrap();
        assert!(b1.contains("const line_1 ="));
        let (b2, _, _) = cache.read_file_cached(&wss, "big.ts", Some(1), Some(80), None, Some(1), false).unwrap();
        assert!(b2.contains("Arquivo inalterado desde a leitura anterior"), "got: {b2}");

        // 3rd identical call (insisting without force) automatically recovers full content!
        let (b3, _, _) = cache.read_file_cached(&wss, "big.ts", Some(1), Some(80), None, Some(1), false).unwrap();
        assert_eq!(b3, b1);

        // 4th hits 1-strike again unless force=true is passed
        let (b4, _, _) = cache.read_file_cached(&wss, "big.ts", Some(1), None, None, Some(1), false).unwrap();
        assert!(b4.contains("Arquivo inalterado"));
        let (b5, _, _) = cache.read_file_cached(&wss, "big.ts", Some(1), None, None, Some(1), true).unwrap();
        assert_eq!(b5, b1);

        // External same-size edit within same second MUST NEVER return stale content!
        std::fs::write(ws.join("tiny.ts"), "export const x = 2;\n").unwrap();
        let (t3, _, _) = cache.read_file_cached(&wss, "tiny.ts", Some(1), Some(10), None, Some(1), false).unwrap();
        assert!(t3.contains("export const x = 2;"), "got stale read: {t3}");

        // New file added externally -> watcher invalidates dir index automatically
        cache.find_files_cached(&wss, "*.ts", None, None).unwrap();
        std::fs::write(ws.join("external_added.ts"), "export const fresh = true;\n").unwrap();
        std::thread::sleep(Duration::from_millis(60));
        let (after_ext, _) = cache.find_files_cached(&wss, "*external*", None, None).unwrap();
        assert!(after_ext.contains("external_added.ts"), "watcher did not pick up external file: {after_ext}");
    }

    #[test]
    fn ab_tool_cache_benchmark_real_and_large_repo() {
        let real_root = real_repo_root();
        let tmp_real = BenchTmp::new("real");
        let (db_real, _) = setup_db_for_workspace(&tmp_real.0, &real_root);
        let cache_real = ToolCache::new();

        println!("\n=== A/B BENCHMARK: WORKSPACE REAL ({}) ===", real_root.display());

        let t0 = Instant::now();
        for _ in 0..100 {
            let _ = db_real.list_workspaces().unwrap();
            let _ = db_real.approval_mode().unwrap();
        }
        let a_meta = t0.elapsed();

        let t0 = Instant::now();
        for _ in 0..100 {
            let _ = cache_real
                .list_workspaces_cached(db_real.meta_version(), || db_real.list_workspaces())
                .unwrap();
            let _ = cache_real
                .approval_mode_cached(db_real.meta_version(), || db_real.approval_mode())
                .unwrap();
        }
        let b_meta = t0.elapsed();
        println!(
            "[1] DB meta x100:   A = {:.2} ms | B = {:.3} ms ({:.1}x mais rapido)",
            a_meta.as_secs_f64() * 1000.0,
            b_meta.as_secs_f64() * 1000.0,
            a_meta.as_secs_f64() / b_meta.as_secs_f64().max(1e-9)
        );

        let dirs = [None, Some("src"), Some("src-tauri/src")];
        let mut a_list_outs = Vec::new();
        let t0 = Instant::now();
        for i in 0..30 {
            let wss = db_real.list_workspaces().unwrap();
            let (txt, _) = list_directory(&wss, dirs[i % 3], Some(2), Some(200)).unwrap();
            a_list_outs.push(txt);
        }
        let a_list = t0.elapsed();

        let mut b_list_outs = Vec::new();
        let t0 = Instant::now();
        for i in 0..30 {
            let wss = cache_real
                .list_workspaces_cached(db_real.meta_version(), || db_real.list_workspaces())
                .unwrap();
            let (txt, _) = cache_real.list_dir_cached(&wss, dirs[i % 3], Some(2), Some(200)).unwrap();
            b_list_outs.push(txt);
        }
        let b_list = t0.elapsed();
        for i in 0..30 {
            assert_eq!(a_list_outs[i], b_list_outs[i]);
        }
        println!(
            "[2] list_dir x30:  A = {:.2} ms ({:.2} ms/call) | B = {:.2} ms ({:.2} ms/call)",
            a_list.as_secs_f64() * 1000.0,
            a_list.as_secs_f64() * 1000.0 / 30.0,
            b_list.as_secs_f64() * 1000.0,
            b_list.as_secs_f64() * 1000.0 / 30.0
        );

        let patterns = ["*.tsx", "*.rs", "*.css"];
        let mut a_find_outs = Vec::new();
        let t0 = Instant::now();
        for i in 0..30 {
            let wss = db_real.list_workspaces().unwrap();
            let (txt, _) = find_files_in_workspace(&wss, patterns[i % 3], None, Some(150)).unwrap();
            a_find_outs.push(txt);
        }
        let a_find = t0.elapsed();

        let cache_find = ToolCache::new();
        let mut b_find_outs = Vec::new();
        let t0 = Instant::now();
        for i in 0..30 {
            let wss = cache_find
                .list_workspaces_cached(db_real.meta_version(), || db_real.list_workspaces())
                .unwrap();
            let (txt, _) = cache_find.find_files_cached(&wss, patterns[i % 3], None, Some(150)).unwrap();
            b_find_outs.push(txt);
        }
        let b_find = t0.elapsed();
        for i in 0..30 {
            assert_eq!(a_find_outs[i], b_find_outs[i]);
        }
        println!(
            "[3] find_files x30: A = {:.2} ms ({:.2} ms/call) | B = {:.2} ms ({:.2} ms/call)",
            a_find.as_secs_f64() * 1000.0,
            a_find.as_secs_f64() * 1000.0 / 30.0,
            b_find.as_secs_f64() * 1000.0,
            b_find.as_secs_f64() * 1000.0 / 30.0
        );

        let queries = [
            ("SplashBrandLockup", Some("*.tsx")),
            ("approval_mode", Some("*.rs")),
            ("DeferredAction", Some("*.rs")),
            ("app-splash", Some("*.css")),
            ("useEffect", Some("*.tsx")),
        ];
        let mut a_grep_outs = Vec::new();
        let t0 = Instant::now();
        for i in 0..15 {
            let wss = db_real.list_workspaces().unwrap();
            let (pat, glob) = queries[i % 5];
            let (txt, _) = grep_in_workspace(&wss, pat, None, glob, false, Some(80)).unwrap();
            a_grep_outs.push(txt);
        }
        let a_grep = t0.elapsed();

        let cache_grep = ToolCache::new();
        let mut b_grep_outs = Vec::new();
        let t0 = Instant::now();
        for i in 0..15 {
            let wss = cache_grep
                .list_workspaces_cached(db_real.meta_version(), || db_real.list_workspaces())
                .unwrap();
            let (pat, glob) = queries[i % 5];
            let (txt, _) = cache_grep
                .grep_files_cached(&wss, pat, None, glob, false, Some(80), || {
                    grep_in_workspace(&wss, pat, None, glob, false, Some(80))
                })
                .unwrap();
            b_grep_outs.push(txt);
        }
        let b_grep = t0.elapsed();
        for i in 0..15 {
            assert_eq!(a_grep_outs[i], b_grep_outs[i]);
        }
        println!(
            "[4] grep_files x15: A = {:.2} ms | B = {:.2} ms",
            a_grep.as_secs_f64() * 1000.0,
            b_grep.as_secs_f64() * 1000.0
        );

        let read_calls = [
            ("src/App.tsx", 1, 400),
            ("src/App.tsx", 401, 800),
            ("src/App.tsx", 801, 1200),
            ("src-tauri/src/mcp_server.rs", 1, 400),
            ("src-tauri/src/mcp_server.rs", 401, 800),
            ("src-tauri/src/mcp_server.rs", 801, 1200),
            ("src-tauri/src/mcp_server.rs", 1201, 1600),
            ("src/styles/app.css", 5350, 5600),
            ("src/App.tsx", 1, 400),
            ("src/App.tsx", 401, 800),
            ("src-tauri/src/mcp_server.rs", 401, 800),
            ("src-tauri/src/mcp_server.rs", 801, 1200),
            ("src/styles/app.css", 5350, 5600),
            ("src/App.tsx", 1, 400),
        ];

        let mut a_read_bytes = 0usize;
        let t0 = Instant::now();
        for &(p, s, e) in &read_calls {
            let wss = db_real.list_workspaces().unwrap();
            let res = read_file_slice(&wss, p, Some(s), Some(e), None).unwrap();
            a_read_bytes += res.content.len();
        }
        let a_read = t0.elapsed();

        let cache_b2 = ToolCache::new();
        let mut b2_read_bytes = 0usize;
        let t0 = Instant::now();
        for &(p, s, e) in &read_calls {
            let wss = cache_b2
                .list_workspaces_cached(db_real.meta_version(), || db_real.list_workspaces())
                .unwrap();
            let (txt, _, _) = cache_b2
                .read_file_cached(&wss, p, Some(s), Some(e), None, Some(1), false)
                .unwrap();
            b2_read_bytes += txt.len();
        }
        let b2_read = t0.elapsed();
        println!(
            "[5] read_file x14: A = {:.2} ms ({a_read_bytes} B) | B2 = {:.2} ms ({b2_read_bytes} B)",
            a_read.as_secs_f64() * 1000.0,
            b2_read.as_secs_f64() * 1000.0
        );

        let tmp_large = BenchTmp::new("large");
        let large_ws = tmp_large.0.join("repo_1200");
        for dir_i in 0..40 {
            let sub = large_ws.join(format!("packages/mod_{dir_i:02}/src"));
            std::fs::create_dir_all(&sub).unwrap();
            for file_i in 0..30 {
                let p = sub.join(format!("comp_{file_i:02}.ts"));
                let mut body = String::with_capacity(2048);
                for ln in 0..40 {
                    body.push_str(&format!(
                        "export const val_{dir_i}_{file_i}_{ln} = 'token_needle_{}';\n",
                        (dir_i * 30 + file_i) % 15
                    ));
                }
                std::fs::write(p, body).unwrap();
            }
        }
        let (db_large, _) = setup_db_for_workspace(&tmp_large.0, &large_ws);
        let wss_large = db_large.list_workspaces().unwrap();
        let cache_large = ToolCache::new();

        let patch_txt = "*** Begin Patch\n*** Update File: packages/mod_00/src/comp_00.ts\n@@\n-export const val_0_0_0 = 'token_needle_0';\n+export const val_0_0_0 = 'MUTATED_AFTER_PATCH';\n*** Add File: packages/mod_00/src/brand_new_file.ts\n+export const addedMarker = 'BRAND_NEW_NEEDLE';\n*** End Patch";
        let prepared = prepare_patch(&wss_large, patch_txt).unwrap();
        let primary_ws = prepared.primary_workspace.clone();
        execute_prepared_patch(prepared).unwrap();
        cache_large.bump_workspace(Some(&primary_ws));
        let (r3, _, _) = cache_large.read_file_cached(&wss_large, "packages/mod_00/src/comp_00.ts", Some(1), Some(20), None, Some(99), false).unwrap();
        assert!(r3.contains("MUTATED_AFTER_PATCH"));

        let agents_ws = tmp_large.0.join("agents_bench");
        std::fs::create_dir_all(&agents_ws).unwrap();
        let realistic_agents = "# Bench Rules\nUse cargo check and apply_patch.\n".repeat(250);
        std::fs::write(agents_ws.join("AGENTS.md"), &realistic_agents).unwrap();
        let agents_ws_str = agents_ws.to_string_lossy().to_string();
        let t0 = Instant::now();
        for _ in 0..100 {
            let _ = std::fs::read_to_string(agents_ws.join("AGENTS.md")).unwrap();
        }
        let a_agents = t0.elapsed();
        let t0 = Instant::now();
        for _ in 0..100 {
            let _ = cache_large.load_workspace_agents_md(&agents_ws_str).unwrap();
        }
        let b_agents = t0.elapsed();
        println!(
            "[6] AGENTS.md (~10 KiB) x100: A (disk) = {:.2} ms | B (stat+cache) = {:.2} ms",
            a_agents.as_secs_f64() * 1000.0,
            b_agents.as_secs_f64() * 1000.0
        );
    }

    #[test]
    fn scale_benchmark_100_1k_10k_100k_files_and_edge_cases() {
        let tmp = BenchTmp::new("scale");
        println!("\n=== FS ENGINE SCALE BENCHMARK (100 / 1k / 10k / 100k files in TEMP) ===");
        let mut tiers: Vec<usize> = vec![100, 1_000, 10_000];
        if std::env::var("GPTC_BENCH_100K").is_ok() {
            tiers.push(100_000);
        }
        for n_files in tiers {
            let ws = tmp.0.join(format!("ws_{n_files}"));
            let dirs_count = (n_files / 100).max(1);
            std::fs::create_dir_all(&ws).unwrap();
            let workers = 8usize.min(dirs_count);
            let chunk = dirs_count.div_ceil(workers);
            std::thread::scope(|s| {
                for w in 0..workers {
                    let start_d = w * chunk;
                    let end_d = ((w + 1) * chunk).min(dirs_count);
                    let ws_ref = &ws;
                    s.spawn(move || {
                        for d in start_d..end_d {
                            let sub = ws_ref.join(format!("pkg_{d:04}"));
                            std::fs::create_dir_all(&sub).unwrap();
                            let files_here = if d + 1 == dirs_count {
                                n_files - d * 100
                            } else {
                                100
                            };
                            for f in 0..files_here {
                                let p = sub.join(format!("mod_{f:03}.rs"));
                                std::fs::write(
                                    p,
                                    format!("pub fn item_{d}_{f}() -> usize {{ {} }}\n", d * 100 + f),
                                )
                                .unwrap();
                            }
                        }
                    });
                }
            });
            // Add .gitignore in non-git dir to verify .gitignore is respected without .git!
            std::fs::write(ws.join(".gitignore"), "ignored_secret_dir/\n").unwrap();
            std::fs::create_dir_all(ws.join("ignored_secret_dir")).unwrap();
            std::fs::write(ws.join("ignored_secret_dir/skip.rs"), "SHOULD_NOT_APPEAR\n").unwrap();

            let tier_db_dir = tmp.0.join(format!("db_{n_files}"));
            std::fs::create_dir_all(&tier_db_dir).unwrap();
            let (_db, wss) = setup_db_for_workspace(&tier_db_dir, &ws);
            let cache = ToolCache::new();

            let t_idx = Instant::now();
            let (listed, _) = cache.list_dir_cached(&wss, None, Some(2), Some(100)).unwrap();
            let idx_ms = t_idx.elapsed().as_secs_f64() * 1000.0;
            assert!(!listed.contains("ignored_secret_dir"));

            let t_find = Instant::now();
            let (found, _) = cache.find_files_cached(&wss, "**/mod_000.rs", None, Some(50)).unwrap();
            let find_ms = t_find.elapsed().as_secs_f64() * 1000.0;
            assert!(found.contains("mod_000.rs"));

            let t_find_cached = Instant::now();
            let _ = cache.find_files_cached(&wss, "**/mod_000.rs", None, Some(50)).unwrap();
            let find_cached_ms = t_find_cached.elapsed().as_secs_f64() * 1000.0;

            let t_grep = Instant::now();
            let (grepped, _) = cache
                .grep_files_cached(&wss, "item_0_0|SHOULD_NOT_APPEAR", None, Some("**/*.rs"), false, Some(20), || {
                    grep_in_workspace(&wss, "item_0_0|SHOULD_NOT_APPEAR", None, Some("**/*.rs"), false, Some(20))
                })
                .unwrap();
            let grep_ms = t_grep.elapsed().as_secs_f64() * 1000.0;
            assert!(grepped.contains("item_0_0"));
            assert!(!grepped.contains("SHOULD_NOT_APPEAR"));

            println!(
                "[{n_files:>6} files] cold_index+list={idx_ms:.2} ms | find_cold={find_ms:.2} ms | find_cached={find_cached_ms:.3} ms | grep_parallel={grep_ms:.2} ms"
            );
            // Clean up immediately so 100k files don't consume disk during subsequent tiers
            let _ = std::fs::remove_dir_all(&ws);
        }

        // Large file (> 16 MiB) streaming partial read + Windows GrepKey subdir isolation
        let big_ws = tmp.0.join("big_ws");
        std::fs::create_dir_all(big_ws.join("sub_a")).unwrap();
        std::fs::create_dir_all(big_ws.join("sub_b")).unwrap();
        std::fs::write(big_ws.join("sub_a/target.rs"), "needle_only_in_a\n").unwrap();
        std::fs::write(big_ws.join("sub_b/target.rs"), "needle_only_in_b\n").unwrap();
        let big_file = big_ws.join("huge_18mb.log");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&big_file).unwrap();
            let line = "2026-12-02 INFO streaming log payload padding line 0123456789abcdef\n";
            for _ in 0..270_000 {
                f.write_all(line.as_bytes()).unwrap();
            }
        }
        let (_db2, wss2) = setup_db_for_workspace(&tmp.0, &big_ws);
        let cache2 = ToolCache::new();
        let (sliced, _, _) = cache2
            .read_file_cached(&wss2, "huge_18mb.log", Some(100), Some(110), None, None, false)
            .unwrap();
        assert!(sliced.contains("streaming"));
        assert!(sliced.contains("  100: "));

        // Verify GrepKey does NOT collide across sub_a vs sub_b
        let (ga, _) = cache2
            .grep_files_cached(&wss2, "needle", Some("sub_a"), None, false, Some(20), || {
                grep_in_workspace(&wss2, "needle", Some("sub_a"), None, false, Some(20))
            })
            .unwrap();
        let (gb, _) = cache2
            .grep_files_cached(&wss2, "needle", Some("sub_b"), None, false, Some(20), || {
                grep_in_workspace(&wss2, "needle", Some("sub_b"), None, false, Some(20))
            })
            .unwrap();
        assert!(ga.contains("needle_only_in_a") && !ga.contains("needle_only_in_b"));
        assert!(gb.contains("needle_only_in_b") && !gb.contains("needle_only_in_a"));
    }

    #[test]
    fn agents_md_discovery_override_and_safe_utf8_truncation() {
        let tmp = BenchTmp::new("agents");
        let ws = tmp.0.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_str = ws.to_string_lossy().to_string();
        let cache = ToolCache::new();

        assert!(cache.load_workspace_agents_md(&ws_str).is_none());

        std::fs::write(ws.join("AGENTS.md"), "  Regra base do repo  \n").unwrap();
        assert_eq!(
            cache.load_workspace_agents_md(&ws_str).as_deref(),
            Some("Regra base do repo")
        );

        // AGENTS.override.md takes precedence over AGENTS.md
        std::fs::write(ws.join("AGENTS.override.md"), "Regra override local").unwrap();
        assert_eq!(
            cache.load_workspace_agents_md(&ws_str).as_deref(),
            Some("Regra override local")
        );

        // Multi-byte UTF-8 safe truncation strictly <= 12_288 bytes
        let huge = "Ação rápida com acentuação e validação UTF-8! ".repeat(400);
        assert!(huge.len() > 12_288);
        std::fs::write(ws.join("AGENTS.override.md"), &huge).unwrap();
        let truncated = cache.load_workspace_agents_md(&ws_str).unwrap();
        assert!(truncated.len() <= 12_288, "len={} > 12288", truncated.len());
        assert!(truncated.contains("AGENTS.md truncado"));

        // Removing both clears cache cleanly
        std::fs::remove_file(ws.join("AGENTS.override.md")).unwrap();
        std::fs::remove_file(ws.join("AGENTS.md")).unwrap();
        assert!(cache.load_workspace_agents_md(&ws_str).is_none());

        // Approved prefix cache respects meta_version
        let (db, _) = setup_db_for_workspace(&tmp.0, &ws);
        assert!(cache
            .list_approved_prefixes_cached(db.meta_version(), || db.list_approved_prefixes())
            .unwrap()
            .is_empty());
        db.add_approved_prefix("pnpm test").unwrap();
        assert_eq!(
            cache
                .list_approved_prefixes_cached(db.meta_version(), || db.list_approved_prefixes())
                .unwrap(),
            vec!["pnpm test"]
        );
    }

    #[test]
    fn bump_workspace_none_clears_cache_and_rejects_inverted_line_range() {
        let tmp = BenchTmp::new("bump_none");
        let ws = tmp.0.join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("a.txt"), "l1\nl2\nl3\n").unwrap();
        let (_db, wss) = setup_db_for_workspace(&tmp.0, &ws);
        let cache = ToolCache::new();

        let (first, _, _) = cache
            .read_file_cached(&wss, "a.txt", Some(1), Some(3), None, None, false)
            .unwrap();
        assert!(first.contains("l2"));

        std::fs::write(ws.join("a.txt"), "changed\n").unwrap();
        cache.bump_workspace(None);
        let (second, _, _) = cache
            .read_file_cached(&wss, "a.txt", Some(1), Some(3), None, None, false)
            .unwrap();
        assert!(second.contains("changed"));

        assert!(cache
            .read_file_cached(&wss, "a.txt", Some(3), Some(1), None, None, false)
            .is_err());

        let st = cache.stats();
        assert_eq!(st.cached_files, 1);
        assert!(st.cached_bytes > 0);

        assert_eq!(
            parse_path_with_line_range("src/main.rs:10-40"),
            ("src/main.rs".to_string(), Some(10), Some(40))
        );
        assert_eq!(
            parse_path_with_line_range("C:\\repo\\src\\lib.rs:5-15"),
            ("C:\\repo\\src\\lib.rs".to_string(), Some(5), Some(15))
        );
        assert_eq!(
            parse_path_with_line_range("C:\\repo\\src\\lib.rs"),
            ("C:\\repo\\src\\lib.rs".to_string(), None, None)
        );
        assert_eq!(
            parse_path_with_line_range("src/main.rs:25"),
            ("src/main.rs".to_string(), Some(25), Some(25))
        );
    }
}
