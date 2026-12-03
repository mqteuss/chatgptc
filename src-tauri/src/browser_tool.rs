use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::{SinkExt, StreamExt};
use rmcp::schemars;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

use crate::job_object::WindowsJob;

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrowserAction {
    Click {
        #[serde(default)]
        #[schemars(description = "Seletor CSS ou 'text:Rotulo' do elemento a clicar (opcional se x/y fornecidos).")]
        selector: String,
        #[schemars(description = "Coordenada X opcional em pixels da viewport para clique direto (ex.: canvas).")]
        x: Option<f64>,
        #[schemars(description = "Coordenada Y opcional em pixels da viewport para clique direto (ex.: canvas).")]
        y: Option<f64>,
    },
    Fill {
        #[schemars(description = "Seletor CSS do input/textarea a preencher (substitui valor atual; compativel com React 18/19).")]
        selector: String,
        #[schemars(description = "Texto a inserir no campo.")]
        text: String,
    },
    Type {
        #[schemars(description = "Seletor CSS do campo para digitar sem limpar o valor atual.")]
        selector: String,
        #[schemars(description = "Texto a digitar.")]
        text: String,
    },
    Select {
        #[schemars(description = "Seletor CSS do elemento <select>.")]
        selector: String,
        #[schemars(description = "Valor ou texto da opcao a selecionar.")]
        value: String,
    },
    Press {
        #[schemars(description = "Tecla (Enter, Escape, Tab, Backspace, ArrowDown, ArrowUp, Space ou caractere).")]
        key: String,
    },
    Wait {
        #[schemars(description = "Tempo de espera em milissegundos (50 a 10000).")]
        ms: u64,
    },
    WaitFor {
        #[schemars(description = "Seletor CSS a aguardar ficar visivel no DOM.")]
        selector: String,
        #[schemars(description = "Timeout em ms (padrao 5000, max 15000).")]
        timeout_ms: Option<u64>,
    },
    Scroll {
        #[schemars(description = "Seletor CSS opcional para centralizar na tela.")]
        selector: Option<String>,
        #[schemars(description = "Deslocamento vertical em px (padrao 500) quando selector omitido.")]
        y: Option<i64>,
    },
    Navigate {
        #[schemars(description = "Nova URL http:// ou https:// para navegar na mesma aba.")]
        url: String,
    },
    Eval {
        #[schemars(description = "Expressao JavaScript executada na pagina (suporta Promise; retorno serializavel).")]
        script: String,
    },
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const PREVIEW_MAX_ITEMS: usize = 20;
const PREVIEW_MAX_BYTES: usize = 40 * 1024 * 1024;
const PREVIEW_TTL: Duration = Duration::from_secs(15 * 60);

struct PreviewEntry {
    id: String,
    token: String,
    png_bytes: Vec<u8>,
    created_at: Instant,
}

pub struct PreviewStore {
    counter: AtomicU64,
    entries: Mutex<Vec<PreviewEntry>>,
}

fn generate_preview_secret() -> anyhow::Result<String> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes)
        .map_err(|e| anyhow::anyhow!("CSPRNG indisponivel para token de preview: {e}"))?;
    let mut tok = String::with_capacity(48);
    for b in bytes {
        tok.push_str(&format!("{b:02x}"));
    }
    Ok(tok)
}

fn preview_constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

impl PreviewStore {
    pub fn new() -> Self {
        Self {
            counter: AtomicU64::new(1),
            entries: Mutex::new(Vec::new()),
        }
    }

    fn prune_locked(entries: &mut Vec<PreviewEntry>) {
        entries.retain(|e| e.created_at.elapsed() < PREVIEW_TTL);
        while entries.len() > PREVIEW_MAX_ITEMS {
            entries.remove(0);
        }
        let mut total: usize = entries.iter().map(|e| e.png_bytes.len()).sum();
        while total > PREVIEW_MAX_BYTES && !entries.is_empty() {
            let removed = entries.remove(0);
            total = total.saturating_sub(removed.png_bytes.len());
        }
    }

    pub async fn insert_png(&self, bytes: Vec<u8>) -> anyhow::Result<(String, String)> {
        let token = generate_preview_secret()?;
        let id = format!("shot-{}.png", self.counter.fetch_add(1, Ordering::Relaxed));
        let mut entries = self.entries.lock().await;
        entries.push(PreviewEntry {
            id: id.clone(),
            token: token.clone(),
            png_bytes: bytes,
            created_at: Instant::now(),
        });
        Self::prune_locked(&mut entries);
        Ok((token, id))
    }

    pub async fn has_valid_preview(&self, token: &str, id: &str) -> bool {
        let mut entries = self.entries.lock().await;
        Self::prune_locked(&mut entries);
        entries
            .iter()
            .any(|e| e.id == id && preview_constant_time_eq(e.token.as_bytes(), token.as_bytes()))
    }

    pub async fn get(&self, token: &str, id: &str) -> Option<Vec<u8>> {
        let mut entries = self.entries.lock().await;
        Self::prune_locked(&mut entries);
        entries
            .iter()
            .find(|e| e.id == id && preview_constant_time_eq(e.token.as_bytes(), token.as_bytes()))
            .map(|e| e.png_bytes.clone())
    }

    pub async fn clear(&self) {
        let mut entries = self.entries.lock().await;
        entries.clear();
    }
}

pub fn find_edge_executable() -> Option<PathBuf> {
    let candidates = [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ];
    for c in candidates {
        let p = Path::new(c);
        if p.exists() {
            return Some(p.to_path_buf());
        }
    }
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let p = Path::new(&local_app).join(r"Microsoft\Edge\Application\msedge.exe");
        if p.exists() {
            return Some(p);
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserFailureKind {
    TransportDead,
    TargetClosed,
    Timeout,
    ScriptError,
    SelectorNotFound,
    ProtocolError,
}

#[derive(Debug, Clone)]
pub struct BrowserError {
    pub kind: BrowserFailureKind,
    pub message: String,
}

impl std::fmt::Display for BrowserError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for BrowserError {}

impl BrowserError {
    fn new(kind: BrowserFailureKind, message: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Self {
            kind,
            message: message.into(),
        })
    }

    fn is_recoverable_kind(&self) -> bool {
        matches!(
            self.kind,
            BrowserFailureKind::TransportDead
                | BrowserFailureKind::TargetClosed
                | BrowserFailureKind::Timeout
        )
    }
}

#[derive(Debug, Clone)]
pub struct BrowserInspectOptions {
    pub wait_ms: u64,
    pub width: u32,
    pub height: u32,
    pub include_image: bool,
    pub save_preview: bool,
    pub device_scale_factor: f64,
    pub full_page: bool,
    pub mobile: Option<bool>,
    pub reset_session: bool,
}

impl Default for BrowserInspectOptions {
    fn default() -> Self {
        Self {
            wait_ms: 450,
            width: 1280,
            height: 800,
            include_image: true,
            save_preview: false,
            device_scale_factor: 1.0,
            full_page: false,
            mobile: None,
            reset_session: false,
        }
    }
}

pub struct BrowserInspection {
    pub title: String,
    pub final_url: String,
    pub visible_text: String,
    pub interactive_summary: String,
    pub action_logs: Vec<String>,
    pub console_errors: Vec<String>,
    pub network_errors: Vec<String>,
    pub png_bytes: Vec<u8>,
    pub recovered: bool,
    pub screenshot_captured: bool,
}

static EDGE_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);
const BROWSER_IDLE_TTL_SECS: u64 = 300;
const NAMED_CONTEXT_IDLE_TTL_SECS: u64 = 600;
const BROWSER_INSPECT_TIMEOUT_SECS: u64 = 60;
const BROWSER_JOB_MEMORY_LIMIT_BYTES: usize = 1536 * 1024 * 1024;
const MAX_NAMED_BROWSER_CONTEXTS: usize = 8;

struct TempProfileGuard(PathBuf);

impl Drop for TempProfileGuard {
    fn drop(&mut self) {
        for _ in 0..4 {
            if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }
}

struct NamedContextEntry {
    context_id: String,
    last_used: Instant,
}

struct WarmEdge {
    child: tokio::process::Child,
    job: Option<WindowsJob>,
    _profile: TempProfileGuard,
    ws_url: String,
    last_used: Instant,
    named_contexts: HashMap<String, NamedContextEntry>,
    named_order: VecDeque<String>,
}

impl WarmEdge {
    fn touch_named_context(&mut self, name: &str, ctx_id: String) -> Vec<String> {
        let mut evicted = Vec::new();
        self.named_order.retain(|n| n != name);
        self.named_contexts.insert(
            name.to_string(),
            NamedContextEntry {
                context_id: ctx_id,
                last_used: Instant::now(),
            },
        );
        self.named_order.push_back(name.to_string());
        while self.named_order.len() > MAX_NAMED_BROWSER_CONTEXTS {
            if let Some(old_name) = self.named_order.pop_front() {
                if let Some(old_entry) = self.named_contexts.remove(&old_name) {
                    evicted.push(old_entry.context_id);
                }
            }
        }
        evicted
    }

    fn drain_expired_or_reset(&mut self, reset_name: Option<&str>) -> Vec<String> {
        let mut to_dispose = Vec::new();
        if let Some(target) = reset_name {
            self.named_order.retain(|n| n != target);
            if let Some(removed) = self.named_contexts.remove(target) {
                to_dispose.push(removed.context_id);
            }
        }
        let expired_names: Vec<String> = self
            .named_contexts
            .iter()
            .filter_map(|(name, entry)| {
                if entry.last_used.elapsed().as_secs() >= NAMED_CONTEXT_IDLE_TTL_SECS {
                    Some(name.clone())
                } else {
                    None
                }
            })
            .collect();
        for name in expired_names {
            self.named_order.retain(|n| n != &name);
            if let Some(removed) = self.named_contexts.remove(&name) {
                to_dispose.push(removed.context_id);
            }
        }
        to_dispose
    }

    async fn shutdown(mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
        drop(self.job);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BrowserPoolStatus {
    pub running: bool,
    pub idle_secs: Option<u64>,
    pub active_named_sessions: usize,
    pub total_inspections: u64,
    pub warm_reuses: u64,
    pub recoveries: u64,
}

pub struct BrowserPool {
    inner: Arc<Mutex<Option<WarmEdge>>>,
    reaper_started: std::sync::atomic::AtomicBool,
    total_inspections: AtomicU64,
    warm_reuses: AtomicU64,
    recoveries: AtomicU64,
}

impl BrowserPool {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(None)),
            reaper_started: std::sync::atomic::AtomicBool::new(false),
            total_inspections: AtomicU64::new(0),
            warm_reuses: AtomicU64::new(0),
            recoveries: AtomicU64::new(0),
        }
    }

    fn ensure_idle_reaper(&self) {
        if !self.reaper_started.swap(true, Ordering::AcqRel) {
            let inner = Arc::clone(&self.inner);
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(30));
                loop {
                    tick.tick().await;
                    let (expired_edge, expired_ctx_ws_ids) = {
                        let mut guard = inner.lock().await;
                        match guard.as_mut() {
                            Some(w) if w.last_used.elapsed().as_secs() >= BROWSER_IDLE_TTL_SECS => {
                                (guard.take(), None)
                            }
                            Some(w) => {
                                let stale = w.drain_expired_or_reset(None);
                                if stale.is_empty() {
                                    (None, None)
                                } else {
                                    (None, Some((w.ws_url.clone(), stale)))
                                }
                            }
                            _ => (None, None),
                        }
                    };
                    if let Some(edge) = expired_edge {
                        edge.shutdown().await;
                    } else if let Some((ws_url, ctx_ids)) = expired_ctx_ws_ids {
                        let _ = dispose_contexts_over_cdp(&ws_url, &ctx_ids).await;
                    }
                }
            });
        }
    }

    async fn spawn_warm_edge() -> anyhow::Result<WarmEdge> {
        let edge = find_edge_executable().ok_or_else(|| {
            anyhow::anyhow!("Microsoft Edge nao encontrado no Windows para inspecao visual.")
        })?;

        let seq = EDGE_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut rnd = [0u8; 4];
        let _ = getrandom::fill(&mut rnd);
        let rand_hex = format!("{:02x}{:02x}{:02x}{:02x}", rnd[0], rnd[1], rnd[2], rnd[3]);
        let temp_dir = std::env::temp_dir().join(format!(
            "gpt_code_edge_{}_{}_{}",
            std::process::id(),
            seq,
            rand_hex
        ));
        std::fs::create_dir(&temp_dir)?;
        let profile = TempProfileGuard(temp_dir.clone());

        let mut cmd = Command::new(edge);
        cmd.args([
            "--headless=new",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--disable-background-networking",
            "--disable-sync",
            "--metrics-recording-only",
            "--mute-audio",
            "--remote-debugging-port=0",
            &format!("--user-data-dir={}", temp_dir.display()),
            "--window-size=1280,800",
            "about:blank",
        ])
        .kill_on_drop(true)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd.spawn()?;
        let job = WindowsJob::new().ok();
        if let (Some(j), Some(pid)) = (&job, child.id()) {
            let _ = j.set_memory_limit(BROWSER_JOB_MEMORY_LIMIT_BYTES);
            let _ = j.assign_pid(pid);
        }
        let stderr = child.stderr.take();
        let ws_url = match discover_edge_ws_url(stderr, &temp_dir).await {
            Ok(url) => url,
            Err(err) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                drop(job);
                return Err(err);
            }
        };

        Ok(WarmEdge {
            child,
            job,
            _profile: profile,
            ws_url,
            last_used: Instant::now(),
            named_contexts: HashMap::new(),
            named_order: VecDeque::new(),
        })
    }

    pub async fn status(&self) -> BrowserPoolStatus {
        let guard = self.inner.lock().await;
        let (running, idle_secs, active_named_sessions) = match guard.as_ref() {
            Some(w) => (
                true,
                Some(w.last_used.elapsed().as_secs()),
                w.named_contexts.len(),
            ),
            None => (false, None, 0),
        };
        BrowserPoolStatus {
            running,
            idle_secs,
            active_named_sessions,
            total_inspections: self.total_inspections.load(Ordering::Relaxed),
            warm_reuses: self.warm_reuses.load(Ordering::Relaxed),
            recoveries: self.recoveries.load(Ordering::Relaxed),
        }
    }

    pub async fn shutdown(&self) {
        let taken = self.inner.lock().await.take();
        if let Some(edge) = taken {
            edge.shutdown().await;
        }
    }

    pub async fn inspect(
        &self,
        url: &str,
        wait_ms: u64,
        width: u32,
        height: u32,
        actions: &[BrowserAction],
        session_name: Option<&str>,
    ) -> anyhow::Result<BrowserInspection> {
        let opts = BrowserInspectOptions {
            wait_ms,
            width,
            height,
            ..BrowserInspectOptions::default()
        };
        self.inspect_with_options(url, &opts, actions, session_name)
            .await
    }

    pub async fn inspect_with_options(
        &self,
        url: &str,
        opts: &BrowserInspectOptions,
        actions: &[BrowserAction],
        session_name: Option<&str>,
    ) -> anyhow::Result<BrowserInspection> {
        crate::security::is_valid_http_url(url).map_err(anyhow::Error::msg)?;
        for act in actions {
            if let BrowserAction::Navigate { url: nav_url } = act {
                crate::security::is_valid_http_url(nav_url).map_err(anyhow::Error::msg)?;
            }
        }

        self.ensure_idle_reaper();
        self.total_inspections.fetch_add(1, Ordering::Relaxed);

        let mut guard = self.inner.lock().await;
        let mut last_err: Option<anyhow::Error> = None;
        let mut did_recover = false;

        for attempt in 0..2 {
            let mut need_spawn = false;
            if let Some(w) = guard.as_mut() {
                match w.child.try_wait() {
                    Ok(Some(_)) | Err(_) => {
                        need_spawn = true;
                        if attempt == 0 {
                            self.recoveries.fetch_add(1, Ordering::Relaxed);
                            did_recover = true;
                        }
                    }
                    Ok(None) => {
                        if attempt == 0 {
                            self.warm_reuses.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            } else {
                need_spawn = true;
            }

            if need_spawn {
                if let Some(old) = guard.take() {
                    old.shutdown().await;
                }
                *guard = Some(Self::spawn_warm_edge().await?);
            }

            let edge = guard.as_mut().expect("warm edge present");
            edge.last_used = Instant::now();
            let contexts_to_dispose =
                edge.drain_expired_or_reset(if opts.reset_session { session_name } else { None });
            let ws_url = edge.ws_url.clone();
            let existing_ctx = if opts.reset_session {
                None
            } else {
                session_name.and_then(|name| edge.named_contexts.get(name).map(|e| e.context_id.clone()))
            };

            let run_future = run_cdp_inspection_in_pool(
                &ws_url,
                url,
                opts,
                actions,
                session_name.is_some(),
                existing_ctx.as_deref(),
                &contexts_to_dispose,
            );
            let run_res = tokio::time::timeout(
                Duration::from_secs(BROWSER_INSPECT_TIMEOUT_SECS),
                run_future,
            )
            .await
            .unwrap_or_else(|_| {
                Err(BrowserError::new(
                    BrowserFailureKind::Timeout,
                    format!("Timeout de {BROWSER_INSPECT_TIMEOUT_SECS}s na inspecao do navegador."),
                ))
            });

            match run_res {
                Ok((mut insp, maybe_new_ctx)) => {
                    edge.last_used = Instant::now();
                    insp.recovered = did_recover;
                    let mut extra_dispose = Vec::new();
                    if let Some(name) = session_name {
                        if let Some(ctx_id) = maybe_new_ctx {
                            extra_dispose = edge.touch_named_context(name, ctx_id);
                        } else if let Some(ctx_id) = existing_ctx {
                            extra_dispose = edge.touch_named_context(name, ctx_id);
                        }
                    }
                    if !extra_dispose.is_empty() {
                        let _ = dispose_contexts_over_cdp(&ws_url, &extra_dispose).await;
                    }
                    return Ok(insp);
                }
                Err(err) => {
                    let is_recoverable = err
                        .downcast_ref::<BrowserError>()
                        .is_some_and(BrowserError::is_recoverable_kind);
                    if !is_recoverable || attempt == 1 {
                        return Err(err);
                    }
                    self.recoveries.fetch_add(1, Ordering::Relaxed);
                    did_recover = true;
                    last_err = Some(err);
                    if let Some(broken) = guard.take() {
                        broken.shutdown().await;
                    }
                }
            }
        }

        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("Falha ao inspecionar pagina via Edge.")))
    }
}

pub fn global_browser_pool() -> &'static BrowserPool {
    static POOL: std::sync::OnceLock<BrowserPool> = std::sync::OnceLock::new();
    POOL.get_or_init(BrowserPool::new)
}

pub async fn inspect_url_with_edge(
    url: &str,
    wait_ms: u64,
    width: u32,
    height: u32,
    actions: &[BrowserAction],
) -> anyhow::Result<BrowserInspection> {
    global_browser_pool()
        .inspect(url, wait_ms, width, height, actions, None)
        .await
}

pub fn redact_sensitive_browser_text(input: &str) -> String {
    static PATTERNS: std::sync::OnceLock<Vec<regex::Regex>> = std::sync::OnceLock::new();
    let regexes = PATTERNS.get_or_init(|| {
        [
            r"(?i)Bearer\s+[A-Za-z0-9._\-]{16,}",
            r"/mcp/[A-Za-z0-9_\-]{20,}",
            r"/preview/[0-9a-fA-F]{24,}/",
            r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b",
            r"\bsk-[A-Za-z0-9_\-]{20,}\b",
            r"\bAIza[0-9A-Za-z_\-]{28,}\b",
        ]
        .iter()
        .filter_map(|p| regex::Regex::new(p).ok())
        .collect()
    });
    let mut out = input.to_string();
    for re in regexes {
        out = re.replace_all(&out, "[REDACTED]").to_string();
    }
    crate::security::redact_secrets_in_text(&out, &[])
}

fn parse_ws_url_from_text(line: &str) -> Option<String> {
    if !line.contains("DevTools listening on ") {
        return None;
    }
    let pos = line.find("ws://").or_else(|| line.find("wss://"))?;
    let tail = line[pos..].trim();
    let token = tail.split_whitespace().next().unwrap_or(tail);
    let parsed = url::Url::parse(token).ok()?;
    let is_loopback = matches!(
        parsed.host(),
        Some(url::Host::Ipv4(ip)) if ip.is_loopback()
    ) || matches!(parsed.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback());
    if matches!(parsed.scheme(), "ws" | "wss")
        && is_loopback
        && parsed.path().starts_with("/devtools/browser/")
    {
        Some(token.to_string())
    } else {
        None
    }
}

fn parse_devtools_active_port(content: &str) -> Option<(u16, Option<String>)> {
    let mut lines = content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let port: u16 = lines.next()?.parse().ok()?;
    let path = lines.next().map(|raw| {
        if raw.starts_with('/') {
            raw.to_string()
        } else {
            format!("/{raw}")
        }
    });
    Some((port, path))
}

async fn fetch_devtools_ws_from_http(port: u16) -> Option<String> {
    let addr = format!("127.0.0.1:{port}");
    let mut stream = tokio::time::timeout(Duration::from_millis(600), TcpStream::connect(&addr))
        .await
        .ok()?
        .ok()?;
    let req = format!(
        "GET /json/version HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.ok()?;
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_millis(600), stream.read_to_end(&mut buf))
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&buf);
    let body = text
        .split_once("\r\n\r\n")
        .or_else(|| text.split_once("\n\n"))
        .map(|(_, b)| b)?;
    let parsed: Value = serde_json::from_str(body.trim()).ok()?;
    parsed
        .get("webSocketDebuggerUrl")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| s.starts_with("ws://") || s.starts_with("wss://"))
        .map(ToString::to_string)
}

async fn discover_edge_ws_url(
    stderr: Option<tokio::process::ChildStderr>,
    temp_dir: &Path,
) -> anyhow::Result<String> {
    let stderr_log = Arc::new(Mutex::new(Vec::<String>::new()));
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(4);

    if let Some(err_stream) = stderr {
        let log_clone = stderr_log.clone();
        let tx_clone = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(err_stream).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(ws) = parse_ws_url_from_text(&line) {
                    let _ = tx_clone.send(ws).await;
                    break;
                }
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    let mut guard = log_clone.lock().await;
                    if guard.len() < 12 {
                        guard.push(trimmed.to_string());
                    }
                }
            }
        });
    }
    drop(tx);

    let active_port_file = temp_dir.join("DevToolsActivePort");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let mut stderr_closed = false;

    loop {
        if !stderr_closed {
            if let Ok(ws) = rx.try_recv() {
                return Ok(ws);
            }
        }

        if let Ok(content) = tokio::fs::read_to_string(&active_port_file).await {
            if let Some((port, maybe_path)) = parse_devtools_active_port(&content) {
                if let Some(path) = maybe_path {
                    return Ok(format!("ws://127.0.0.1:{port}{path}"));
                }
                if let Some(ws) = fetch_devtools_ws_from_http(port).await {
                    return Ok(ws);
                }
            }
        }

        if tokio::time::Instant::now() >= deadline {
            break;
        }

        if !stderr_closed {
            tokio::select! {
                maybe_ws = rx.recv() => {
                    match maybe_ws {
                        Some(ws) => return Ok(ws),
                        None => {
                            // stderr closed (EOF) is common on Windows Edge handoffs; keep polling DevToolsActivePort.
                            stderr_closed = true;
                            tokio::time::sleep(Duration::from_millis(15)).await;
                        }
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(15)) => {}
            }
        } else {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }

    let captured = stderr_log.lock().await;
    if captured.is_empty() {
        Err(anyhow::anyhow!(
            "Edge nao reportou porta DevTools nem criou DevToolsActivePort em 12s."
        ))
    } else {
        Err(anyhow::anyhow!(
            "Edge nao reportou porta DevTools em 12s (stderr: {}).",
            captured.join(" | ")
        ))
    }
}

struct CdpClient {
    tx: futures::stream::SplitSink<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        Message,
    >,
    rx: futures::stream::SplitStream<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    >,
    next_id: u64,
    active_session_id: Option<String>,
    request_urls: Arc<Mutex<HashMap<String, String>>>,
    console_errors: Arc<Mutex<Vec<String>>>,
    network_errors: Arc<Mutex<Vec<String>>>,
}

impl CdpClient {
    async fn connect(ws_url: &str) -> anyhow::Result<Self> {
        let (ws_stream, _) = tokio::time::timeout(Duration::from_secs(8), connect_async(ws_url))
            .await
            .map_err(|_| {
                BrowserError::new(
                    BrowserFailureKind::Timeout,
                    "Timeout ao conectar no WebSocket CDP do Edge.",
                )
            })?
            .map_err(|e| {
                BrowserError::new(
                    BrowserFailureKind::TransportDead,
                    format!("Falha WebSocket CDP ao conectar: {e}"),
                )
            })?;
        let (tx, rx) = ws_stream.split();
        Ok(Self {
            tx,
            rx,
            next_id: 1,
            active_session_id: None,
            request_urls: Arc::new(Mutex::new(HashMap::new())),
            console_errors: Arc::new(Mutex::new(Vec::new())),
            network_errors: Arc::new(Mutex::new(Vec::new())),
        })
    }

    async fn call(
        &mut self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
    ) -> anyhow::Result<Value> {
        let id = self.next_id;
        self.next_id += 1;

        let mut payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            payload["sessionId"] = json!(sid);
        }

        tokio::time::timeout(
            Duration::from_secs(10),
            self.tx.send(Message::Text(payload.to_string().into())),
        )
        .await
        .map_err(|_| {
            BrowserError::new(
                BrowserFailureKind::Timeout,
                format!("Timeout ao enviar comando CDP {method}"),
            )
        })?
        .map_err(|e| {
            BrowserError::new(
                BrowserFailureKind::TransportDead,
                format!("Erro WebSocket ao enviar CDP {method}: {e}"),
            )
        })?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now())
            else {
                return Err(BrowserError::new(
                    BrowserFailureKind::Timeout,
                    format!("Timeout CDP em {method}"),
                ));
            };
            if remaining.is_zero() {
                return Err(BrowserError::new(
                    BrowserFailureKind::Timeout,
                    format!("Timeout CDP em {method}"),
                ));
            }
            let msg = tokio::time::timeout(remaining, self.rx.next())
                .await
                .map_err(|_| {
                    BrowserError::new(
                        BrowserFailureKind::Timeout,
                        format!("Timeout aguardando resposta CDP em {method}"),
                    )
                })?
                .ok_or_else(|| {
                    BrowserError::new(
                        BrowserFailureKind::TransportDead,
                        format!("WebSocket CDP encerrado durante {method}"),
                    )
                })?
                .map_err(|e| {
                    BrowserError::new(
                        BrowserFailureKind::TransportDead,
                        format!("Erro WebSocket CDP durante {method}: {e}"),
                    )
                })?;

            match msg {
                Message::Text(txt) => {
                    let v: Value = serde_json::from_str(&txt)?;
                    if v.get("id").and_then(|x| x.as_u64()) == Some(id) {
                        if let Some(err) = v.get("error") {
                            let err_str = err.to_string();
                            let kind = if err_str.contains("Target closed")
                                || err_str.contains("crashed")
                                || err_str.contains("Session with given id not found")
                            {
                                BrowserFailureKind::TargetClosed
                            } else {
                                BrowserFailureKind::ProtocolError
                            };
                            return Err(BrowserError::new(
                                kind,
                                format!("Erro CDP {method}: {err_str}"),
                            ));
                        }
                        return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                    }
                    self.capture_event(&v).await;
                }
                Message::Ping(data) => {
                    let _ = self.tx.send(Message::Pong(data)).await;
                }
                Message::Close(_) => {
                    return Err(BrowserError::new(
                        BrowserFailureKind::TransportDead,
                        format!("WebSocket CDP fechado durante {method}"),
                    ));
                }
                _ => {}
            }
        }
    }

    async fn capture_event(&self, v: &Value) {
        if let Some(expected_sid) = self.active_session_id.as_deref() {
            if let Some(ev_sid) = v.get("sessionId").and_then(|s| s.as_str()) {
                if ev_sid != expected_sid {
                    return;
                }
            }
        }
        let Some(method) = v.get("method").and_then(|m| m.as_str()) else {
            return;
        };
        if method == "Runtime.consoleAPICalled" {
            let level = v
                .pointer("/params/type")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            if level == "error" || level == "warning" {
                let args: Vec<String> = v
                    .pointer("/params/args")
                    .and_then(|a| a.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|item| {
                                item.get("value")
                                    .map(|val| {
                                        val.as_str()
                                            .map(ToString::to_string)
                                            .unwrap_or_else(|| val.to_string())
                                    })
                                    .or_else(|| {
                                        item.get("description")
                                            .and_then(|d| d.as_str().map(ToString::to_string))
                                    })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if !args.is_empty() {
                    let mut errs = self.console_errors.lock().await;
                    if errs.len() < 30 {
                        errs.push(redact_sensitive_browser_text(&format!(
                            "[console.{level}] {}",
                            args.join(" ")
                        )));
                    }
                }
            }
        } else if method == "Runtime.exceptionThrown" {
            let msg = v
                .pointer("/params/exceptionDetails/exception/description")
                .or_else(|| v.pointer("/params/exceptionDetails/text"))
                .and_then(|x| x.as_str())
                .unwrap_or("Excecao JS nao tratada");
            let mut errs = self.console_errors.lock().await;
            if errs.len() < 30 {
                errs.push(redact_sensitive_browser_text(&format!("[exception] {msg}")));
            }
        } else if method == "Log.entryAdded" {
            let level = v
                .pointer("/params/entry/level")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            if level == "error" || level == "warning" {
                let text = v
                    .pointer("/params/entry/text")
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                let src_url = v
                    .pointer("/params/entry/url")
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                if !text.is_empty() {
                    let mut errs = self.console_errors.lock().await;
                    if errs.len() < 30 {
                        let line = if src_url.is_empty() {
                            format!("[browser.{level}] {text}")
                        } else {
                            format!("[browser.{level}] {text} ({src_url})")
                        };
                        errs.push(redact_sensitive_browser_text(&line));
                    }
                }
            }
        } else if method == "Network.requestWillBeSent" {
            if let (Some(req_id), Some(req_url)) = (
                v.pointer("/params/requestId").and_then(|x| x.as_str()),
                v.pointer("/params/request/url").and_then(|x| x.as_str()),
            ) {
                let mut map = self.request_urls.lock().await;
                if map.len() > 512 {
                    map.clear();
                }
                map.insert(req_id.to_string(), req_url.to_string());
            }
        } else if method == "Network.responseReceived" {
            if let Some(status) = v.pointer("/params/response/status").and_then(|s| s.as_i64()) {
                if status >= 400 {
                    let url = v
                        .pointer("/params/response/url")
                        .and_then(|u| u.as_str())
                        .unwrap_or("(url)");
                    let mut net_errs = self.network_errors.lock().await;
                    if net_errs.len() < 20 {
                        net_errs.push(redact_sensitive_browser_text(&format!(
                            "[HTTP {status}] {url}"
                        )));
                    }
                }
            }
        } else if method == "Network.loadingFailed" {
            if v.pointer("/params/canceled").and_then(|c| c.as_bool()) == Some(true) {
                return;
            }
            let req_id = v.pointer("/params/requestId").and_then(|x| x.as_str());
            let req_url = if let Some(id) = req_id {
                self.request_urls.lock().await.get(id).cloned()
            } else {
                None
            };
            let err_text = v
                .pointer("/params/errorText")
                .and_then(|e| e.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Falha de rede");
            let mut net_errs = self.network_errors.lock().await;
            if net_errs.len() < 20 {
                let formatted = match req_url {
                    Some(u) => format!("[Rede falhou] {err_text} ({u})"),
                    None => format!("[Rede falhou] {err_text}"),
                };
                net_errs.push(redact_sensitive_browser_text(&formatted));
            }
        }
    }
}

async fn dispose_contexts_over_cdp(ws_url: &str, ctx_ids: &[String]) -> anyhow::Result<()> {
    if ctx_ids.is_empty() {
        return Ok(());
    }
    let mut cdp = CdpClient::connect(ws_url).await?;
    for ctx in ctx_ids {
        let _ = cdp
            .call(
                None,
                "Target.disposeBrowserContext",
                json!({ "browserContextId": ctx }),
            )
            .await;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_cdp_inspection_in_pool(
    ws_url: &str,
    url: &str,
    opts: &BrowserInspectOptions,
    actions: &[BrowserAction],
    keep_context: bool,
    existing_context_id: Option<&str>,
    contexts_to_dispose: &[String],
) -> anyhow::Result<(BrowserInspection, Option<String>)> {
    let mut cdp = CdpClient::connect(ws_url).await?;
    for stale_ctx in contexts_to_dispose {
        let _ = cdp
            .call(
                None,
                "Target.disposeBrowserContext",
                json!({ "browserContextId": stale_ctx }),
            )
            .await;
    }

    let (context_id, created_new_context) = if let Some(ctx) = existing_context_id {
        (Some(ctx.to_string()), false)
    } else {
        match cdp
            .call(None, "Target.createBrowserContext", json!({ "disposeOnDetach": false }))
            .await
        {
            Ok(val) => (
                val.get("browserContextId")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string),
                true,
            ),
            Err(_) => (None, false),
        }
    };

    let mut target_params = json!({ "url": "about:blank" });
    if let Some(ctx) = &context_id {
        target_params["browserContextId"] = json!(ctx);
    }
    let created = cdp.call(None, "Target.createTarget", target_params).await?;
    let target_id = created
        .get("targetId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BrowserError::new(BrowserFailureKind::TargetClosed, "targetId ausente"))?
        .to_string();

    let run_result: anyhow::Result<BrowserInspection> = async {
    let attached = cdp
        .call(
            None,
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
        )
        .await?;
    let sid = attached
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BrowserError::new(BrowserFailureKind::TargetClosed, "sessionId ausente"))?
        .to_string();
    cdp.active_session_id = Some(sid.clone());

    let clamped_w = opts.width.clamp(320, 3840);
    let clamped_h = opts.height.clamp(240, 2400);
    let effective_mobile = opts.mobile.unwrap_or(clamped_w < 640);
    let effective_dsf = if opts.device_scale_factor.is_finite() {
        opts.device_scale_factor.clamp(1.0, 3.0)
    } else {
        1.0
    };

    cdp.call(
        Some(&sid),
        "Emulation.setDeviceMetricsOverride",
        json!({
            "width": clamped_w,
            "height": clamped_h,
            "deviceScaleFactor": effective_dsf,
            "mobile": effective_mobile
        }),
    )
    .await?;
    cdp.call(Some(&sid), "Page.enable", json!({})).await?;
    cdp.call(Some(&sid), "Runtime.enable", json!({})).await?;
    cdp.call(Some(&sid), "Network.enable", json!({})).await?;
    let _ = cdp.call(Some(&sid), "Log.enable", json!({})).await;
    let nav_res = cdp
        .call(Some(&sid), "Page.navigate", json!({ "url": url }))
        .await?;
    if let Some(err_text) = nav_res
        .get("errorText")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Err(BrowserError::new(
            BrowserFailureKind::ProtocolError,
            format!("Falha ao navegar para {url}: {err_text}"),
        ));
    }

    wait_document_ready(&mut cdp, &sid, opts.wait_ms.max(5_000).clamp(1_500, 15_000)).await;

    let first_is_wait_for = matches!(actions.first(), Some(BrowserAction::WaitFor { .. }));
    if !first_is_wait_for {
        tokio::time::sleep(Duration::from_millis(opts.wait_ms.clamp(20, 10_000))).await;
    }

    let mut action_logs = Vec::new();
    for (idx, action) in actions.iter().take(25).enumerate() {
        let log_line = execute_browser_action(&mut cdp, &sid, action).await?;
        action_logs.push(redact_sensitive_browser_text(&format!("{}. {log_line}", idx + 1)));
    }

    if !actions.is_empty() {
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    let eval_script = r#"
        (() => {
            const escAttr = (s) => s.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
            const cssHint = (el) => {
                if (el.id) return `#${CSS.escape(el.id)}`;
                const tid = el.getAttribute('data-testid');
                if (tid) return `[data-testid="${escAttr(tid)}"]`;
                const aria = el.getAttribute('aria-label');
                if (aria) return `${el.tagName.toLowerCase()}[aria-label="${escAttr(aria)}"]`;
                const name = el.getAttribute('name');
                if (name) return `${el.tagName.toLowerCase()}[name="${escAttr(name)}"]`;
                const href = el.tagName === 'A' ? el.getAttribute('href') : null;
                if (href && href.length < 60) return `a[href="${escAttr(href)}"]`;
                return el.tagName.toLowerCase();
            };
            const title = document.title || '';
            const href = location.href || '';
            const bodyText = (document.body?.innerText || '').trim().slice(0, 5000);
            const items = Array.from(document.querySelectorAll('h1,h2,h3,button,a,input,select,textarea,[role="button"]'))
                .slice(0, 60)
                .map(el => {
                    const tag = el.tagName.toLowerCase();
                    const sel = cssHint(el);
                    const isPassword = tag === 'input' && (el.type || '').toLowerCase() === 'password';
                    const safeVal = isPassword ? '' : (el.value || '');
                    const label = (el.innerText || el.getAttribute('aria-label') || el.getAttribute('placeholder') || safeVal).trim().replace(/\s+/g, ' ').slice(0, 80);
                    return `${sel}${label ? ` -> "${label}"` : (tag !== sel ? ` (${tag})` : '')}`;
                });
            return { title, href, bodyText, items };
        })()
    "#;

    let eval_res = cdp
        .call(
            Some(&sid),
            "Runtime.evaluate",
            json!({
                "expression": eval_script,
                "returnByValue": true
            }),
        )
        .await?;

    let val = eval_res
        .pointer("/result/value")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let (png_bytes, screenshot_captured) = if opts.include_image || opts.save_preview {
        let mut shot_params = json!({ "format": "png" });
        if opts.full_page {
            shot_params["captureBeyondViewport"] = json!(true);
        }
        let shot_res = cdp
            .call(Some(&sid), "Page.captureScreenshot", shot_params)
            .await?;

        let b64 = shot_res
            .get("data")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Screenshot vazio do Edge"))?;
        (STANDARD.decode(b64)?, true)
    } else {
        (Vec::new(), false)
    };

    let console_errors = cdp.console_errors.lock().await.clone();
    let network_errors = cdp.network_errors.lock().await.clone();
    let title = redact_sensitive_browser_text(
        val.get("title").and_then(|v| v.as_str()).unwrap_or(""),
    );
    let final_url = redact_sensitive_browser_text(
        val.get("href").and_then(|v| v.as_str()).unwrap_or(url),
    );
    let visible_text = redact_sensitive_browser_text(
        val.get("bodyText").and_then(|v| v.as_str()).unwrap_or(""),
    );
    let interactive_summary = redact_sensitive_browser_text(
        &val.get("items")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default(),
    );

    Ok(BrowserInspection {
        title,
        final_url,
        visible_text,
        interactive_summary,
        action_logs,
        console_errors,
        network_errors,
        png_bytes,
        recovered: false,
        screenshot_captured,
    })
    }
    .await;

    let _ = cdp
        .call(None, "Target.closeTarget", json!({ "targetId": target_id }))
        .await;
    if !keep_context {
        if let Some(ctx) = &context_id {
            let _ = cdp
                .call(
                    None,
                    "Target.disposeBrowserContext",
                    json!({ "browserContextId": ctx }),
                )
                .await;
        }
    }

    let returned_ctx = if keep_context && created_new_context {
        context_id
    } else {
        None
    };
    run_result.map(|insp| (insp, returned_ctx))
}

async fn wait_document_ready(cdp: &mut CdpClient, sid: &str, max_wait_ms: u64) {
    let load_deadline = tokio::time::Instant::now() + Duration::from_millis(max_wait_ms);
    while tokio::time::Instant::now() < load_deadline {
        if let Ok(ready) = cdp
            .call(
                Some(sid),
                "Runtime.evaluate",
                json!({
                    "expression": "document.readyState === 'complete' && location.href !== 'about:blank'",
                    "returnByValue": true
                }),
            )
            .await
        {
            if ready.pointer("/result/value").and_then(|v| v.as_bool()) == Some(true) {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(35)).await;
    }
}

const JS_RESOLVE_EL_FN: &str = r#"const __resolveEl = (raw) => {
    if (!raw) return null;
    if (raw.startsWith('text:')) {
        const needle = raw.slice(5).trim().toLowerCase();
        const cands = Array.from(document.querySelectorAll('button,a,[role="button"],input,select,textarea,label,summary,[role="menuitem"],[role="option"],[role="tab"]'));
        return cands.find(e => (e.innerText || e.value || e.getAttribute('aria-label') || e.getAttribute('placeholder') || '').trim().toLowerCase() === needle)
          || cands.find(e => (e.innerText || e.value || e.getAttribute('aria-label') || e.getAttribute('placeholder') || '').trim().toLowerCase().includes(needle))
          || null;
    }
    return document.querySelector(raw);
};"#;

async fn execute_browser_action(
    cdp: &mut CdpClient,
    sid: &str,
    action: &BrowserAction,
) -> anyhow::Result<String> {
    match action {
        BrowserAction::Click { selector, x, y } => {
            if let (Some(cx), Some(cy)) = (*x, *y) {
                for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
                    let mut p = json!({ "type": kind, "x": cx, "y": cy });
                    if kind != "mouseMoved" {
                        p["button"] = json!("left");
                        p["clickCount"] = json!(1);
                    }
                    cdp.call(Some(sid), "Input.dispatchMouseEvent", p).await?;
                }
                tokio::time::sleep(Duration::from_millis(80)).await;
                return Ok(format!("click({cx:.0},{cy:.0})"));
            }
            if selector.trim().is_empty() {
                return Err(BrowserError::new(
                    BrowserFailureKind::SelectorNotFound,
                    "Click exige 'selector' ou coordenadas (x, y).",
                ));
            }
            let sel_json = serde_json::to_string(selector)?;
            let script = format!(
                r#"(() => {{
                    {JS_RESOLVE_EL_FN}
                    const el = __resolveEl({sel_json});
                    if (!el) return {{ found: false }};
                    const disabled = !!(el.disabled || el.getAttribute('aria-disabled') === 'true');
                    el.scrollIntoView({{ block: 'center', inline: 'center' }});
                    const r = el.getBoundingClientRect();
                    return {{ found: true, disabled, x: r.left + r.width / 2, y: r.top + r.height / 2, w: r.width, h: r.height }};
                }})()"#
            );
            let res = cdp
                .call(
                    Some(sid),
                    "Runtime.evaluate",
                    json!({ "expression": script, "returnByValue": true }),
                )
                .await?;
            let val = res.pointer("/result/value").cloned().unwrap_or_else(|| json!({}));
            if !val.get("found").and_then(|b| b.as_bool()).unwrap_or(false) {
                return Err(BrowserError::new(
                    BrowserFailureKind::SelectorNotFound,
                    format!("Seletor nao encontrado para click: {selector}"),
                ));
            }
            if val.get("disabled").and_then(|b| b.as_bool()).unwrap_or(false) {
                return Err(BrowserError::new(
                    BrowserFailureKind::SelectorNotFound,
                    format!("Elemento '{selector}' esta desabilitado (disabled/aria-disabled)."),
                ));
            }
            let w = val.get("w").and_then(|n| n.as_f64()).unwrap_or(0.0);
            let h = val.get("h").and_then(|n| n.as_f64()).unwrap_or(0.0);
            if w > 0.5 && h > 0.5 {
                let cx = val.get("x").and_then(|n| n.as_f64()).unwrap_or(0.0);
                let cy = val.get("y").and_then(|n| n.as_f64()).unwrap_or(0.0);
                for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
                    let mut p = json!({ "type": kind, "x": cx, "y": cy });
                    if kind != "mouseMoved" {
                        p["button"] = json!("left");
                        p["clickCount"] = json!(1);
                    }
                    cdp.call(Some(sid), "Input.dispatchMouseEvent", p).await?;
                }
            } else {
                let click_js = format!(
                    "(() => {{ {JS_RESOLVE_EL_FN} const el = __resolveEl({sel_json}); if (el) el.click(); }})()"
                );
                cdp.call(Some(sid), "Runtime.evaluate", json!({ "expression": click_js }))
                    .await?;
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
            Ok(format!("click({selector})"))
        }
        BrowserAction::Fill { selector, text } => {
            fill_or_type(cdp, sid, selector, text, true).await?;
            Ok(format!("fill({selector})"))
        }
        BrowserAction::Type { selector, text } => {
            fill_or_type(cdp, sid, selector, text, false).await?;
            Ok(format!("type({selector})"))
        }
        BrowserAction::Select { selector, value } => {
            let sel_json = serde_json::to_string(selector)?;
            let val_json = serde_json::to_string(value)?;
            let script = format!(
                r#"(() => {{
                    {JS_RESOLVE_EL_FN}
                    const el = __resolveEl({sel_json});
                    if (!el || el.tagName !== 'SELECT') return {{ ok: false, reason: 'not_select' }};
                    if (el.disabled || el.getAttribute('aria-disabled') === 'true') return {{ ok: false, reason: 'disabled' }};
                    const wanted = {val_json};
                    let matched = Array.from(el.options).find(o => o.value === wanted || o.text.trim() === wanted);
                    if (!matched) return {{ ok: false, reason: 'option_not_found' }};
                    const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value')?.set;
                    const prev = el.value;
                    if (setter) setter.call(el, matched.value); else el.value = matched.value;
                    if (el._valueTracker) el._valueTracker.setValue(prev);
                    el.dispatchEvent(new Event('input', {{ bubbles: true }}));
                    el.dispatchEvent(new Event('change', {{ bubbles: true }}));
                    return {{ ok: true, selected: matched.value }};
                }})()"#
            );
            let res = cdp
                .call(Some(sid), "Runtime.evaluate", json!({ "expression": script, "returnByValue": true }))
                .await?;
            let v = res.pointer("/result/value").cloned().unwrap_or_else(|| json!({}));
            if !v.get("ok").and_then(|b| b.as_bool()).unwrap_or(false) {
                let reason = v.get("reason").and_then(|s| s.as_str()).unwrap_or("erro");
                return Err(BrowserError::new(
                    BrowserFailureKind::SelectorNotFound,
                    format!("Falha em select({selector}, {value}): {reason}"),
                ));
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
            Ok(format!("select({selector}={value})"))
        }
        BrowserAction::Press { key } => {
            let (modifiers, base_key) = parse_press_combo(key);
            let (code, vk, text_opt) = map_key_spec(base_key);
            let dom_key = if base_key == "Space" { " " } else { base_key };
            let mut down = json!({
                "type": "rawKeyDown",
                "key": dom_key,
                "code": code,
                "windowsVirtualKeyCode": vk,
                "nativeVirtualKeyCode": vk,
                "modifiers": modifiers,
            });
            if modifiers == 0 {
                if let Some(t) = text_opt {
                    down["text"] = json!(t);
                    down["unmodifiedText"] = json!(t);
                }
            }
            cdp.call(Some(sid), "Input.dispatchKeyEvent", down).await?;
            if modifiers == 0 {
                if let Some(t) = text_opt {
                    cdp.call(
                        Some(sid),
                        "Input.dispatchKeyEvent",
                        json!({ "type": "char", "text": t, "modifiers": modifiers }),
                    )
                    .await?;
                }
            }
            cdp.call(
                Some(sid),
                "Input.dispatchKeyEvent",
                json!({
                    "type": "keyUp",
                    "key": dom_key,
                    "code": code,
                    "windowsVirtualKeyCode": vk,
                    "nativeVirtualKeyCode": vk,
                    "modifiers": modifiers,
                }),
            )
            .await?;
            tokio::time::sleep(Duration::from_millis(80)).await;
            Ok(format!("press({key})"))
        }
        BrowserAction::Wait { ms } => {
            let bounded = (*ms).clamp(50, 10_000);
            tokio::time::sleep(Duration::from_millis(bounded)).await;
            Ok(format!("wait({bounded}ms)"))
        }
        BrowserAction::WaitFor {
            selector,
            timeout_ms,
        } => {
            let sel_json = serde_json::to_string(selector)?;
            let timeout = timeout_ms.unwrap_or(5_000).clamp(200, 15_000);
            let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout);
            loop {
                let res = cdp
                    .call(
                        Some(sid),
                        "Runtime.evaluate",
                        json!({
                            "expression": format!("(() => {{ {JS_RESOLVE_EL_FN} const el = __resolveEl({sel_json}); if (!el) return false; const st = getComputedStyle(el); return st.display !== 'none' && st.visibility !== 'hidden'; }})()"),
                            "returnByValue": true
                        }),
                    )
                    .await?;
                if let Some(exc) = res
                    .pointer("/exceptionDetails/exception/description")
                    .or_else(|| res.pointer("/exceptionDetails/text"))
                    .and_then(|v| v.as_str())
                {
                    return Err(BrowserError::new(
                        BrowserFailureKind::ScriptError,
                        format!("Seletor invalido em wait_for ({selector}): {exc}"),
                    ));
                }
                if res
                    .pointer("/result/value")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                {
                    return Ok(format!("wait_for({selector})"));
                }
                if tokio::time::Instant::now() >= deadline {
                    return Err(BrowserError::new(
                        BrowserFailureKind::Timeout,
                        format!("Timeout aguardando seletor '{selector}' ({timeout}ms)"),
                    ));
                }
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
        }
        BrowserAction::Scroll { selector, y } => {
            if let Some(sel) = selector {
                let sel_json = serde_json::to_string(sel)?;
                let found = cdp
                    .call(
                        Some(sid),
                        "Runtime.evaluate",
                        json!({
                            "expression": format!("(() => {{ {JS_RESOLVE_EL_FN} const el = __resolveEl({sel_json}); if (!el) return false; el.scrollIntoView({{ block: 'center' }}); return true; }})()"),
                            "returnByValue": true
                        }),
                    )
                    .await?;
                if !found
                    .pointer("/result/value")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                {
                    return Err(BrowserError::new(
                        BrowserFailureKind::SelectorNotFound,
                        format!("Seletor nao encontrado para scroll: {sel}"),
                    ));
                }
                Ok(format!("scroll({sel})"))
            } else {
                let dy = y.unwrap_or(500).clamp(-10_000, 10_000);
                cdp.call(
                    Some(sid),
                    "Runtime.evaluate",
                    json!({ "expression": format!("window.scrollBy(0, {dy})") }),
                )
                .await?;
                Ok(format!("scroll(y={dy})"))
            }
        }
        BrowserAction::Navigate { url } => {
            crate::security::is_valid_http_url(url).map_err(anyhow::Error::msg)?;
            let nav_res = cdp
                .call(Some(sid), "Page.navigate", json!({ "url": url }))
                .await?;
            if let Some(err_text) = nav_res
                .get("errorText")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Err(BrowserError::new(
                    BrowserFailureKind::ProtocolError,
                    format!("Falha ao navegar para {url}: {err_text}"),
                ));
            }
            wait_document_ready(cdp, sid, 8_000).await;
            Ok(format!("navigate({url})"))
        }
        BrowserAction::Eval { script } => {
            let res = cdp
                .call(
                    Some(sid),
                    "Runtime.evaluate",
                    json!({
                        "expression": script,
                        "awaitPromise": true,
                        "returnByValue": true
                    }),
                )
                .await?;
            if let Some(exc) = res
                .pointer("/exceptionDetails/exception/description")
                .or_else(|| res.pointer("/exceptionDetails/text"))
                .and_then(|v| v.as_str())
            {
                return Err(BrowserError::new(
                    BrowserFailureKind::ScriptError,
                    format!("Erro JS em eval: {exc}"),
                ));
            }
            let out = res
                .pointer("/result/value")
                .map(|v| serde_json::to_string(v).unwrap_or_default())
                .unwrap_or_else(|| "undefined".to_string());
            let clipped = if out.len() > 400 {
                let mut cut = 400;
                while cut > 0 && !out.is_char_boundary(cut) {
                    cut -= 1;
                }
                format!("{}...", &out[..cut])
            } else {
                out
            };
            Ok(format!("eval => {clipped}"))
        }
    }
}

async fn fill_or_type(
    cdp: &mut CdpClient,
    sid: &str,
    selector: &str,
    text: &str,
    clear_first: bool,
) -> anyhow::Result<()> {
    let sel_json = serde_json::to_string(selector)?;
    let prep = format!(
        r#"(() => {{
            {JS_RESOLVE_EL_FN}
            const el = __resolveEl({sel_json});
            if (!el) return {{ ok: false, reason: 'not_found' }};
            if (el.disabled || el.readOnly || el.getAttribute('aria-disabled') === 'true') {{
                return {{ ok: false, reason: 'disabled' }};
            }}
            el.scrollIntoView({{ block: 'center' }});
            el.focus();
            if ({clear_flag}) {{
                const prev = 'value' in el ? el.value : '';
                if (el.isContentEditable) {{
                    el.textContent = '';
                }} else {{
                    const proto = el.tagName === 'TEXTAREA'
                        ? HTMLTextAreaElement.prototype
                        : HTMLInputElement.prototype;
                    const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
                    if (setter && (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement)) setter.call(el, '');
                    else if ('value' in el) el.value = '';
                }}
                if (el._valueTracker) el._valueTracker.setValue(prev);
                el.dispatchEvent(new Event('input', {{ bubbles: true }}));
            }}
            return {{ ok: true }};
        }})()"#,
        clear_flag = if clear_first { "true" } else { "false" }
    );
    let res = cdp
        .call(
            Some(sid),
            "Runtime.evaluate",
            json!({ "expression": prep, "returnByValue": true }),
        )
        .await?;
    let v = res.pointer("/result/value").cloned().unwrap_or_else(|| json!({}));
    if !v.get("ok").and_then(|b| b.as_bool()).unwrap_or(false) {
        let reason = v.get("reason").and_then(|s| s.as_str()).unwrap_or("not_found");
        let msg = if reason == "disabled" {
            format!("Elemento '{selector}' esta desabilitado ou readonly.")
        } else {
            format!("Seletor nao encontrado para preencher: {selector}")
        };
        return Err(BrowserError::new(BrowserFailureKind::SelectorNotFound, msg));
    }

    if !text.is_empty() {
        cdp.call(Some(sid), "Input.insertText", json!({ "text": text }))
            .await?;
    }
    let post = format!(
        r#"(() => {{ {JS_RESOLVE_EL_FN} const el = __resolveEl({sel_json}); if (el) el.dispatchEvent(new Event('change', {{ bubbles: true }})); }})()"#
    );
    let _ = cdp
        .call(Some(sid), "Runtime.evaluate", json!({ "expression": post }))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    Ok(())
}

fn parse_press_combo(spec: &str) -> (u8, &str) {
    if !spec.contains('+') {
        return (0, spec.trim());
    }
    let mut modifiers = 0u8;
    let mut base = spec.trim();
    let parts: Vec<&str> = spec.split('+').map(str::trim).filter(|p| !p.is_empty()).collect();
    if parts.len() > 1 {
        base = parts[parts.len() - 1];
        for m in &parts[..parts.len() - 1] {
            match m.to_ascii_lowercase().as_str() {
                "alt" => modifiers |= 1,
                "ctrl" | "control" => modifiers |= 2,
                "meta" | "win" | "cmd" | "command" | "super" => modifiers |= 4,
                "shift" => modifiers |= 8,
                _ => {}
            }
        }
    }
    (modifiers, base)
}

fn map_key_spec(key: &str) -> (&str, i32, Option<&str>) {
    match key {
        "Enter" => ("Enter", 13, Some("\r")),
        "Tab" => ("Tab", 9, None),
        "Escape" | "Esc" => ("Escape", 27, None),
        "Backspace" => ("Backspace", 8, None),
        "Delete" => ("Delete", 46, None),
        "Insert" => ("Insert", 45, None),
        "Home" => ("Home", 36, None),
        "End" => ("End", 35, None),
        "PageUp" => ("PageUp", 33, None),
        "PageDown" => ("PageDown", 34, None),
        "ArrowDown" => ("ArrowDown", 40, None),
        "ArrowUp" => ("ArrowUp", 38, None),
        "ArrowLeft" => ("ArrowLeft", 37, None),
        "ArrowRight" => ("ArrowRight", 39, None),
        "F1" => ("F1", 112, None),
        "F2" => ("F2", 113, None),
        "F3" => ("F3", 114, None),
        "F4" => ("F4", 115, None),
        "F5" => ("F5", 116, None),
        "F6" => ("F6", 117, None),
        "F7" => ("F7", 118, None),
        "F8" => ("F8", 119, None),
        "F9" => ("F9", 120, None),
        "F10" => ("F10", 121, None),
        "F11" => ("F11", 122, None),
        "F12" => ("F12", 123, None),
        "Space" | " " => ("Space", 32, Some(" ")),
        other if other.chars().count() == 1 => {
            let b = other.as_bytes()[0];
            let vk = if b.is_ascii_alphabetic() {
                b.to_ascii_uppercase() as i32
            } else if b.is_ascii_digit() {
                b as i32
            } else {
                0
            };
            (other, vk, Some(other))
        }
        other => (other, 0, None),
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_devtools_active_port, parse_ws_url_from_text};

    #[test]
    fn parses_ws_url_from_stderr_line() {
        let line = "DevTools listening on ws://127.0.0.1:59432/devtools/browser/abc-123";
        assert_eq!(
            parse_ws_url_from_text(line).as_deref(),
            Some("ws://127.0.0.1:59432/devtools/browser/abc-123")
        );
    }

    #[test]
    fn parses_devtools_active_port_file() {
        let content = "61234\n/devtools/browser/def-456\n";
        let (port, path) = parse_devtools_active_port(content).expect("port should parse");
        assert_eq!(port, 61234);
        assert_eq!(path.as_deref(), Some("/devtools/browser/def-456"));
    }

    #[tokio::test]
    async fn edge_headless_discovers_devtools_and_inspects_local_page() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server_task = tokio::spawn(async move {
            let body = "<!doctype html><html><head><title>GPT Code Probe</title></head><body><h1>Edge CDP OK</h1><button id='go'>Botao Teste</button></body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            for _ in 0..8 {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut req_buf = [0u8; 2048];
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_millis(500),
                        sock.read(&mut req_buf),
                    )
                    .await;
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                }
            }
        });

        let url = format!("http://127.0.0.1:{port}/");
        let insp = super::inspect_url_with_edge(&url, 300, 960, 640, &[])
            .await
            .expect("Edge DevTools inspection should succeed cleanly");
        assert_eq!(insp.title, "GPT Code Probe");
        assert!(insp.visible_text.contains("Edge CDP OK"), "visible: {}", insp.visible_text);
        assert!(insp.png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        server_task.abort();
    }

    #[tokio::test]
    async fn edge_headless_captures_http_error_responses() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server_task = tokio::spawn(async move {
            let page_body = "<!doctype html><html><head><title>Net Err</title></head><body><h1 id=\"h\">Net Test</h1><script>fetch('/api/boom').catch(()=>{}).finally(()=>{document.body.setAttribute('data-done','1');});</script></body></html>";
            let ok_resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                page_body.len(),
                page_body
            );
            let err_body = "Internal Error";
            let err_resp = format!(
                "HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                err_body.len(),
                err_body
            );
            for _ in 0..8 {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut req_buf = [0u8; 2048];
                    let n = tokio::time::timeout(
                        std::time::Duration::from_millis(500),
                        sock.read(&mut req_buf),
                    )
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or(0);
                    let req = String::from_utf8_lossy(&req_buf[..n]);
                    let resp = if req.contains("GET /api/boom") {
                        &err_resp
                    } else {
                        &ok_resp
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                }
            }
        });

        let url = format!("http://127.0.0.1:{port}/");
        let actions = [super::BrowserAction::WaitFor {
            selector: "body[data-done='1']".to_string(),
            timeout_ms: Some(4000),
        }];
        let insp = super::inspect_url_with_edge(&url, 350, 960, 640, &actions)
            .await
            .expect("Edge DevTools network inspection should succeed");
        assert!(
            insp.network_errors
                .iter()
                .any(|e| e.contains("[HTTP 500]") && e.contains("/api/boom")),
            "expected [HTTP 500] in {:?}",
            insp.network_errors
        );
        server_task.abort();
    }

    #[tokio::test]
    async fn preview_store_uses_distinct_per_shot_tokens_and_url_validator_rejects_bad_urls() {
        let store = super::PreviewStore::new();
        let (t1, id1) = store.insert_png(vec![1, 2, 3]).await.unwrap();
        let (t2, id2) = store.insert_png(vec![4, 5, 6]).await.unwrap();
        assert_ne!(t1, t2);
        assert!(store.get(&t1, &id1).await.is_some());
        assert!(store.get(&t1, &id2).await.is_none());
        assert!(store.get(&t2, &id1).await.is_none());
        store.clear().await;
        assert!(store.get(&t1, &id1).await.is_none());
        assert!(crate::security::is_valid_http_url("http://127.0.0.1:8080/a").is_ok());
        assert!(crate::security::is_valid_http_url("https://user:pass@example.com").is_err());
        assert!(crate::security::is_valid_http_url("file:///C:/Windows/win.ini").is_err());
    }

    #[test]
    fn redacts_sensitive_tokens_from_browser_output() {
        let raw = "Token Bearer abcdefghijklmnopqrstuvwxyz1234 and /mcp/EPKPcll55UI_MtVS83l1thxDgJPeJXGPGHBhSuQa6rU";
        let clean = super::redact_sensitive_browser_text(raw);
        assert!(!clean.contains("abcdefghijklmnopqrstuvwxyz"));
        assert!(!clean.contains("EPKPcll55UI"));
        assert!(clean.contains("[REDACTED]"));
    }

    #[tokio::test]
    async fn warm_browser_pool_reuses_edge_and_supports_select_and_text_click() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server_task = tokio::spawn(async move {
            let body = r#"<!doctype html><html><head><title>Warm Pool Test</title></head><body>
                <select id="mode"><option value="a">Alpha</option><option value="b">Beta</option></select>
                <button onclick="document.getElementById('out').textContent='SEL:'+document.getElementById('mode').value">Aplicar</button>
                <div id="out">NONE</div>
            </body></html>"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            for _ in 0..16 {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = [0u8; 2048];
                    let _ = tokio::time::timeout(std::time::Duration::from_millis(400), sock.read(&mut buf)).await;
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                }
            }
        });

        let pool = super::BrowserPool::new();
        let url = format!("http://127.0.0.1:{port}/");
        let actions = vec![
            super::BrowserAction::Select { selector: "#mode".into(), value: "b".into() },
            super::BrowserAction::Click { selector: "text:Aplicar".into(), x: None, y: None },
        ];
        let r1 = pool.inspect(&url, 80, 800, 600, &actions, None).await.unwrap();
        assert!(r1.visible_text.contains("SEL:b"), "got: {}", r1.visible_text);
        let r2 = pool.inspect(&url, 80, 800, 600, &actions, None).await.unwrap();
        assert!(r2.visible_text.contains("SEL:b"));
        let st = pool.status().await;
        assert!(st.running);
        assert_eq!(st.total_inspections, 2);
        assert_eq!(st.warm_reuses, 1);
        pool.shutdown().await;
        server_task.abort();
    }

    #[tokio::test]
    async fn include_image_false_skips_screenshot_capture_and_recovers_after_edge_crash() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server_task = tokio::spawn(async move {
            let body = r#"<!doctype html><html><head><title>Fast DOM</title></head><body>
                <input aria-label="Email" value="" />
                <button id="dis" disabled>Bloqueado</button>
                <div id="out">OK</div>
                <script>
                    console.error("err Bearer abcdefghijklmnopqrstuvwxyz");
                    window.__dpr = window.devicePixelRatio;
                </script>
            </body></html>"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            loop {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = [0u8; 2048];
                    let _ = tokio::time::timeout(std::time::Duration::from_millis(400), sock.read(&mut buf)).await;
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                }
            }
        });

        let pool = super::BrowserPool::new();
        let url = format!("http://127.0.0.1:{port}/");

        // 1. include_image: false must skip screenshot capture cleanly + redact console errors + support HiDPI & text: fill
        let opts_no_img = super::BrowserInspectOptions {
            wait_ms: 80,
            width: 390,
            height: 844,
            include_image: false,
            save_preview: false,
            device_scale_factor: 2.0,
            full_page: false,
            mobile: Some(true),
            reset_session: false,
        };
        let actions = vec![
            super::BrowserAction::Fill { selector: "text:Email".into(), text: "hi@example.com".into() },
            super::BrowserAction::Eval { script: "window.__dpr".into() },
        ];
        let r1 = pool
            .inspect_with_options(&url, &opts_no_img, &actions, Some("sess-a"))
            .await
            .unwrap();
        assert!(!r1.screenshot_captured);
        assert!(r1.png_bytes.is_empty(), "png_bytes must be empty when include_image=false");
        assert!(r1.action_logs.iter().any(|l| l.contains("eval => 2")), "{:?}", r1.action_logs);
        assert!(r1.console_errors.iter().any(|e| e.contains("[REDACTED]")), "{:?}", r1.console_errors);

        // 2. Disabled element returns explicit SelectorNotFound error instead of succeeding silently
        let dis_err = pool
            .inspect_with_options(
                &url,
                &opts_no_img,
                &[super::BrowserAction::Click { selector: "#dis".into(), x: None, y: None }],
                Some("sess-a"),
            )
            .await
            .err()
            .expect("clicking disabled button must error");
        assert!(dis_err.to_string().contains("desabilitado"), "{dis_err}");

        // 3. Kill warm Edge child unexpectedly to verify automatic crash recovery on next inspect!
        {
            let mut guard = pool.inner.lock().await;
            if let Some(edge) = guard.as_mut() {
                let _ = edge.child.kill().await;
                let _ = edge.child.wait().await;
            }
        }
        let r_rec = pool
            .inspect_with_options(&url, &opts_no_img, &[], Some("sess-a"))
            .await
            .unwrap();
        assert!(r_rec.recovered, "pool should report recovered=true after unexpected Edge exit");
        assert_eq!(pool.status().await.recoveries, 1);

        // 4. Named LRU eviction cleanly caps at MAX_NAMED_BROWSER_CONTEXTS (8)
        for i in 0..10 {
            let sname = format!("lru-{i}");
            let _ = pool.inspect_with_options(&url, &opts_no_img, &[], Some(&sname)).await.unwrap();
        }
        assert_eq!(pool.status().await.active_named_sessions, super::MAX_NAMED_BROWSER_CONTEXTS);

        pool.shutdown().await;
        server_task.abort();
    }
}
