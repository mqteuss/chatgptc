use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, watch};

use crate::db::Database;
use crate::models::{ApprovalMode, PendingApproval, WorkspaceFolder};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiskLevel {
    Low,
    Medium,
    High,
}

impl RiskLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    RequireApproval,
}

pub enum ApprovalWaitResult {
    Approved(i64),
    Denied,
    TimedOutWaiting(PendingApproval),
}

pub struct ApprovalHub {
    waiters: Mutex<HashMap<i64, watch::Sender<Option<bool>>>>,
}

impl ApprovalHub {
    pub fn new() -> Self {
        Self {
            waiters: Mutex::new(HashMap::new()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_and_wait(
        &self,
        db: &Arc<Database>,
        tool_name: &str,
        summary: &str,
        detail_json: &str,
        risk_level: RiskLevel,
        wait_secs: u64,
        on_created: impl FnOnce(&PendingApproval),
    ) -> anyhow::Result<ApprovalWaitResult> {
        let approval = db.create_approval(tool_name, summary, detail_json, risk_level.as_str())?;
        let (tx, mut rx) = watch::channel(None);
        {
            let mut map = self.waiters.lock().await;
            map.insert(approval.id, tx);
        }
        on_created(&approval);

        // Catch resolutions that landed between DB insert and waiter registration.
        if let Some(current) = db.get_approval(approval.id)? {
            match current.status.as_str() {
                "approved" => {
                    let mut map = self.waiters.lock().await;
                    map.remove(&approval.id);
                    return Ok(ApprovalWaitResult::Approved(approval.id));
                }
                "denied" | "expired" | "executed" => {
                    let mut map = self.waiters.lock().await;
                    map.remove(&approval.id);
                    return Ok(ApprovalWaitResult::Denied);
                }
                _ => {}
            }
        }

        let wait_result = tokio::time::timeout(Duration::from_secs(wait_secs), async {
            loop {
                if let Some(decision) = *rx.borrow_and_update() {
                    return decision;
                }
                if rx.changed().await.is_err() {
                    return rx.borrow().unwrap_or(false);
                }
            }
        })
        .await;

        match wait_result {
            Ok(true) => {
                let mut map = self.waiters.lock().await;
                map.remove(&approval.id);
                Ok(ApprovalWaitResult::Approved(approval.id))
            }
            Ok(false) => {
                let mut map = self.waiters.lock().await;
                map.remove(&approval.id);
                Ok(ApprovalWaitResult::Denied)
            }
            Err(_) => Ok(ApprovalWaitResult::TimedOutWaiting(approval)),
        }
    }

    pub async fn notify_resolution(&self, approval_id: i64, approved: bool) {
        let tx_opt = {
            let mut map = self.waiters.lock().await;
            map.remove(&approval_id)
        };
        if let Some(tx) = tx_opt {
            let _ = tx.send(Some(approved));
        }
    }

    pub async fn wait_existing(
        &self,
        db: &Arc<Database>,
        approval_id: i64,
        wait_secs: u64,
    ) -> anyhow::Result<ApprovalWaitResult> {
        if let Some(row) = db.get_approval(approval_id)? {
            match row.status.as_str() {
                "approved" => return Ok(ApprovalWaitResult::Approved(approval_id)),
                "denied" | "expired" | "executed" => return Ok(ApprovalWaitResult::Denied),
                _ => {}
            }
        } else {
            return Err(anyhow::anyhow!("Aprovacao #{approval_id} nao encontrada"));
        }

        let rx_opt = {
            let map = self.waiters.lock().await;
            map.get(&approval_id).map(|tx| tx.subscribe())
        };

        if let Some(mut rx) = rx_opt {
            let res = tokio::time::timeout(Duration::from_secs(wait_secs), async {
                loop {
                    if let Some(decision) = *rx.borrow_and_update() {
                        return decision;
                    }
                    if rx.changed().await.is_err() {
                        return rx.borrow().unwrap_or(false);
                    }
                }
            })
            .await;

            match res {
                Ok(true) => return Ok(ApprovalWaitResult::Approved(approval_id)),
                Ok(false) => return Ok(ApprovalWaitResult::Denied),
                Err(_) => {}
            }
        }

        let current = db
            .get_approval(approval_id)?
            .ok_or_else(|| anyhow::anyhow!("Aprovacao #{approval_id} nao encontrada"))?;
        match current.status.as_str() {
            "approved" => Ok(ApprovalWaitResult::Approved(approval_id)),
            "denied" | "expired" | "executed" => Ok(ApprovalWaitResult::Denied),
            _ => Ok(ApprovalWaitResult::TimedOutWaiting(current)),
        }
    }
}

pub fn clean_canonical_path(path: &Path) -> anyhow::Result<PathBuf> {
    let canon = std::fs::canonicalize(path)?;
    Ok(strip_verbatim_prefix(&canon))
}

pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

fn path_starts_with(child: &Path, parent: &Path) -> bool {
    #[cfg(windows)]
    {
        let c_parts: Vec<String> = child
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect();
        let p_parts: Vec<String> = parent
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect();
        c_parts.len() >= p_parts.len() && c_parts[..p_parts.len()] == p_parts[..]
    }
    #[cfg(not(windows))]
    {
        child.starts_with(parent)
    }
}

pub fn active_workspace(workspaces: &[WorkspaceFolder]) -> Option<&WorkspaceFolder> {
    workspaces
        .iter()
        .find(|w| w.enabled && w.is_active)
        .or_else(|| workspaces.iter().find(|w| w.enabled))
}

pub fn resolve_in_workspaces(
    workspaces: &[WorkspaceFolder],
    raw: Option<&str>,
    allow_new_leaf: bool,
) -> anyhow::Result<(PathBuf, WorkspaceFolder)> {
    let enabled: Vec<&WorkspaceFolder> = workspaces.iter().filter(|w| w.enabled).collect();
    if enabled.is_empty() {
        return Err(anyhow::anyhow!(
            "Nenhuma pasta autorizada no ChatGPT Code. Adicione e ative uma pasta no aplicativo."
        ));
    }

    let default_ws = active_workspace(workspaces)
        .ok_or_else(|| anyhow::anyhow!("Nenhuma pasta ativa disponivel."))?;

    let candidate = match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => PathBuf::from(&default_ws.path),
        Some(p) => {
            let pb = PathBuf::from(p);
            if pb.is_absolute() {
                pb
            } else {
                PathBuf::from(&default_ws.path).join(pb)
            }
        }
    };

    let resolved = if candidate.exists() {
        clean_canonical_path(&candidate)?
    } else if std::fs::symlink_metadata(&candidate).is_ok() {
        return Err(anyhow::anyhow!(
            "Symlink/junction quebrado nao permitido: {}",
            candidate.display()
        ));
    } else if allow_new_leaf {
        resolve_nonexistent_leaf(&candidate)?
    } else {
        return Err(anyhow::anyhow!(
            "Caminho nao encontrado: {}",
            candidate.display()
        ));
    };

    for ws in enabled {
        let Ok(ws_canon) = clean_canonical_path(Path::new(&ws.path)) else {
            continue;
        };
        if path_starts_with(&resolved, &ws_canon) {
            return Ok((resolved, (*ws).clone()));
        }
    }

    Err(anyhow::anyhow!(
        "Acesso bloqueado: '{}' esta fora das pastas autorizadas.",
        resolved.display()
    ))
}

#[cfg(windows)]
pub fn validate_windows_new_component(part: &std::ffi::OsStr) -> anyhow::Result<()> {
    let s = part.to_string_lossy();
    if s.contains(':') {
        return Err(anyhow::anyhow!(
            "Caminho com ':' (Alternate Data Stream) nao permitido: {s}"
        ));
    }
    if s.ends_with('.') || s.ends_with(' ') {
        return Err(anyhow::anyhow!(
            "Nome terminado em '.' ou espaco nao permitido no Windows: {s}"
        ));
    }
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        return Err(anyhow::anyhow!(
            "Nome reservado do Windows nao permitido: {s}"
        ));
    }
    Ok(())
}

fn resolve_nonexistent_leaf(target: &Path) -> anyhow::Result<PathBuf> {
    // Reject explicit parent-dir components anywhere before canonicalizing.
    for comp in target.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(anyhow::anyhow!(
                "Navegacao relativa '..' nao permitida em caminhos novos."
            ));
        }
    }

    let mut existing = target.to_path_buf();
    let mut tail_parts: Vec<std::ffi::OsString> = Vec::new();

    while !existing.exists() {
        if std::fs::symlink_metadata(&existing).is_ok() {
            return Err(anyhow::anyhow!(
                "Symlink/junction quebrado nao permitido no caminho: {}",
                existing.display()
            ));
        }
        let name = existing
            .file_name()
            .ok_or_else(|| anyhow::anyhow!("Caminho invalido: {}", target.display()))?
            .to_os_string();
        if name == ".." || name == "." {
            return Err(anyhow::anyhow!(
                "Navegacao relativa '..' nao permitida em caminho inexistente."
            ));
        }
        #[cfg(windows)]
        validate_windows_new_component(&name)?;
        tail_parts.push(name);
        existing = existing
            .parent()
            .ok_or_else(|| anyhow::anyhow!("Raiz invalida para {}", target.display()))?
            .to_path_buf();
    }

    let mut out = clean_canonical_path(&existing)?;
    for part in tail_parts.into_iter().rev() {
        out.push(part);
    }
    Ok(out)
}

pub fn is_windows_reparse_junction_or_symlink(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
        const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
        const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
        let attrs = meta.file_attributes();
        if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            // Allow benign OneDrive Files On-Demand cloud placeholders on regular non-dir files.
            let is_cloud_file = !meta.is_dir()
                && (attrs
                    & (FILE_ATTRIBUTE_OFFLINE
                        | FILE_ATTRIBUTE_RECALL_ON_OPEN
                        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS))
                    != 0;
            return !is_cloud_file;
        }
    }
    false
}

pub fn mask_token(token: &str) -> String {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let char_count = trimmed.chars().count();
    if char_count <= 8 {
        "••••••••".to_string()
    } else {
        let tail: String = trimmed
            .chars()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("••••••••{tail}")
    }
}

pub fn mask_mcp_url(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(idx) = trimmed.find("/mcp/") {
        let prefix = &trimmed[..idx + 5];
        let rest = &trimmed[idx + 5..];
        let tail = rest.find(['/', '?', '#']).map(|i| &rest[i..]).unwrap_or("");
        format!("{prefix}••••••••{tail}")
    } else {
        trimmed.to_string()
    }
}

pub fn redact_secrets_in_text(text: &str, extra_secrets: &[&str]) -> String {
    let mut out = text.to_string();
    for secret in extra_secrets {
        let s = secret.trim();
        if s.len() >= 8 && out.contains(s) {
            out = out.replace(s, "[REDACTED_TOKEN]");
        }
    }
    static MCP_URL_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static PREVIEW_URL_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static BEARER_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();

    let mcp_re = MCP_URL_RE
        .get_or_init(|| regex::Regex::new(r"(/mcp/)[A-Za-z0-9_-]{12,}").expect("mcp regex"));
    let prev_re = PREVIEW_URL_RE
        .get_or_init(|| regex::Regex::new(r"(/preview/)[A-Za-z0-9_-]{12,}/").expect("preview regex"));
    let bearer_re = BEARER_RE
        .get_or_init(|| regex::Regex::new(r"(?i)(Bearer\s+)[A-Za-z0-9._-]{12,}").expect("bearer regex"));

    out = mcp_re.replace_all(&out, "${1}••••••••").to_string();
    out = prev_re.replace_all(&out, "${1}••••••••/").to_string();
    out = bearer_re.replace_all(&out, "${1}[REDACTED_TOKEN]").to_string();
    out
}

fn normalize_sensitive_component(raw: &str) -> String {
    let base = raw.split(':').next().unwrap_or(raw);
    base.trim_end_matches(['.', ' ']).to_lowercase()
}

pub fn is_sensitive_path(path: &Path) -> bool {
    let mut normalized_parts = Vec::new();
    let mut last_normal = String::new();
    for comp in path.components() {
        if let Component::Normal(os) = comp {
            let part = normalize_sensitive_component(&os.to_string_lossy());
            if !part.is_empty() {
                last_normal = part.clone();
                normalized_parts.push(part);
            }
        }
    }
    let normalized = normalized_parts.join("/");

    if last_normal == ".env" || last_normal.starts_with(".env.") || last_normal == ".envrc" {
        return true;
    }
    if normalized.contains(".git/hooks")
        || normalized.ends_with(".git/config")
        || normalized.ends_with(".git/config.worktree")
        || (normalized.contains(".git/modules/") && normalized.ends_with("/config"))
    {
        return true;
    }
    if normalized.contains(".ssh/")
        || normalized.ends_with(".aws/credentials")
        || normalized.ends_with(".aws/config")
        || normalized.ends_with(".kube/config")
        || normalized.ends_with(".docker/config.json")
        || last_normal == "id_rsa"
        || last_normal == "id_ed25519"
        || last_normal == "id_dsa"
        || last_normal == "id_ecdsa"
        || last_normal == ".npmrc"
        || last_normal == ".pypirc"
        || last_normal == ".netrc"
        || last_normal == "_netrc"
        || last_normal == ".git-credentials"
        || last_normal == "gpt_code.db"
        || last_normal.ends_with(".pem")
        || last_normal.ends_with(".key")
        || last_normal.ends_with(".pfx")
        || last_normal.ends_with(".p12")
        || last_normal.ends_with(".jks")
        || last_normal.ends_with(".kdbx")
    {
        return true;
    }
    false
}

const HIGH_RISK_COMMAND_PATTERNS: &[&str] = &[
    "rm -rf",
    "rm -fr",
    "rmdir /s",
    "del /s",
    "del /f",
    "remove-item",
    "format ",
    "diskpart",
    "bcdedit",
    "reg add",
    "reg delete",
    "shutdown",
    "restart-computer",
    "stop-computer",
    "takeown",
    "icacls",
    "net user",
    "net localgroup",
    "git push --force",
    "git push -f",
    "git reset --hard",
    "git clean -fd",
    "git clean -xfd",
    "invoke-webrequest",
    "invoke-restmethod",
    "iwr ",
    "irm ",
    "iex ",
    "| iex",
    "|iex",
    "iex(",
    "powershell -enc",
    "powershell -e ",
    "powershell -en ",
    "powershell -ec ",
    "pwsh -enc",
    "pwsh -e ",
    "pwsh -en ",
    "pwsh -ec ",
    "-encodedcommand",
    "npm publish",
    "cargo publish",
];

const BUILTIN_SAFE_PREFIXES: &[&str] = &[
    "git status",
    "git diff",
    "git log",
    "git branch",
    "git show",
    "git rev-parse",
    "dir",
    "ls",
    "get-childitem",
    "pwd",
    "get-location",
    "where ",
    "which ",
    "rg ",
    "findstr ",
    "cargo check",
    "cargo test",
    "cargo clippy",
    "cargo --version",
    "rustc --version",
    "node --version",
    "npm --version",
    "npm test",
    "npm run test",
    "npm run lint",
    "npm run typecheck",
    "npm run build",
    "npx tsc --noemit",
    "pytest",
    "python -m pytest",
    "python --version",
];

fn shell_is_cmd(shell: Option<&str>) -> bool {
    shell
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|s| {
            let name = Path::new(s)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(s)
                .to_ascii_lowercase();
            name == "cmd" || name == "cmd.exe"
        })
}

fn has_dangerous_shell_metachars(cmd: &str, is_cmd: bool) -> bool {
    if [
        "|", ">", ">>", "<", "(", ")", "{", "}", "`", "$(", "@(", "\n", "\r",
        "\u{201C}", "\u{201D}", "\u{2018}", "\u{2019}",
    ]
        .iter()
        .any(|op| cmd.contains(op))
    {
        return true;
    }
    if is_cmd && (cmd.contains('^') || cmd.contains('%') || cmd.contains('!')) {
        return true;
    }
    if !is_cmd && cmd.to_ascii_lowercase().contains("$env:") {
        return true;
    }

    // Reject standalone '&' outside quotes (e.g. `cmd1 & cmd2`), while allowing `&&`.
    let bytes = cmd.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' if !is_cmd && !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'&' if !in_single && !in_double => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'&' {
                    i += 2;
                    continue;
                }
                return true;
            }
            _ => {}
        }
        i += 1;
    }
    false
}

fn split_compound_outside_quotes(cmd: &str, is_cmd: bool) -> Option<Vec<&str>> {
    let mut segments = Vec::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut start = 0usize;
    let bytes = cmd.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'\'' if !is_cmd && !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b';' if !in_single && !in_double => {
                let seg = cmd[start..i].trim();
                if seg.is_empty() {
                    return None;
                }
                segments.push(seg);
                start = i + 1;
            }
            b'&' if !in_single && !in_double && i + 1 < bytes.len() && bytes[i + 1] == b'&' => {
                let seg = cmd[start..i].trim();
                if seg.is_empty() {
                    return None;
                }
                segments.push(seg);
                start = i + 2;
                i += 2;
                continue;
            }
            _ => {}
        }
        i += 1;
    }

    if in_single || in_double {
        return None;
    }

    let tail = cmd[start..].trim();
    if tail.is_empty() {
        return None;
    }
    segments.push(tail);
    Some(segments)
}

fn tokenize_segment(seg: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut has_token = false;

    for ch in seg.chars() {
        match ch {
            '\'' if !in_double => {
                in_single = !in_single;
                has_token = true;
            }
            '"' if !in_single => {
                in_double = !in_double;
                has_token = true;
            }
            c if c.is_whitespace() && !in_single && !in_double => {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        tokens.push(current);
    }
    tokens
}

fn is_safe_cd_segment(seg: &str) -> bool {
    if ["(", ")", "{", "}", "$", "`", ";", "&", "|", "<", ">", "^", "%"]
        .iter()
        .any(|m| seg.contains(m))
    {
        return false;
    }
    let tokens = tokenize_segment(seg);
    let Some(first) = tokens.first() else {
        return false;
    };
    let head = first.to_ascii_lowercase();
    if head != "cd" && head != "set-location" {
        return false;
    }
    match tokens.len() {
        1 => true,
        2 => true,
        3 => {
            let arg1 = tokens[1].to_ascii_lowercase();
            (head == "cd" && arg1 == "/d")
                || (head == "set-location" && (arg1 == "-path" || arg1 == "-literalpath"))
        }
        _ => false,
    }
}

fn normalize_ws_lower(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn segment_matches_prefix(seg_norm: &str, prefix: &str) -> bool {
    let p = normalize_ws_lower(prefix);
    !p.is_empty() && (seg_norm == p || seg_norm.starts_with(&format!("{p} ")))
}

fn has_unsafe_builtin_flags(seg: &str) -> bool {
    let tokens: Vec<String> = tokenize_segment(seg)
        .into_iter()
        .map(|t| t.to_ascii_lowercase())
        .collect();
    if tokens.is_empty() {
        return false;
    }
    if tokens[0] == "rg"
        && tokens
            .iter()
            .any(|t| t == "--pre" || t.starts_with("--pre=") || t == "--pre-glob" || t.starts_with("--pre-glob="))
    {
        return true;
    }
    if tokens[0] == "cargo"
        && tokens
            .iter()
            .any(|t| t == "--config" || t.starts_with("--config="))
    {
        return true;
    }
    if tokens[0] == "git" && tokens.len() >= 2 {
        let sub = tokens[1].as_str();
        if matches!(sub, "diff" | "log" | "show")
            && tokens
                .iter()
                .any(|t| t == "--output" || t.starts_with("--output=") || t == "--ext-diff")
        {
            return true;
        }
        if sub == "branch"
            && tokens[2..].iter().any(|t| {
                matches!(
                    t.as_str(),
                    "-d" | "-m" | "-c" | "-f" | "-u" | "--delete" | "--move" | "--copy" | "--force" | "--set-upstream-to" | "--unset-upstream"
                ) || t.starts_with("--set-upstream-to=")
            })
        {
            return true;
        }
    }
    false
}

fn matches_high_risk_command(cmd: &str, is_cmd: bool) -> bool {
    let normalized = if is_cmd {
        normalize_ws_lower(&cmd.replace('^', ""))
    } else {
        normalize_ws_lower(cmd)
    };
    if HIGH_RISK_COMMAND_PATTERNS.iter().any(|p| normalized.contains(p)) {
        return true;
    }
    let seg_iter = normalized
        .split([';', '&', '|', '\n', '\r'])
        .map(str::trim)
        .filter(|s| !s.is_empty());
    for seg in seg_iter {
        let toks: Vec<&str> = seg.split_whitespace().collect();
        if toks.is_empty() {
            continue;
        }
        if toks[0] == "git" && toks.len() >= 2 {
            match toks[1] {
                "push"
                    if toks[2..].iter().any(|t| {
                        *t == "-f" || *t == "--force" || t.starts_with("--force-with-lease")
                    }) =>
                {
                    return true;
                }
                "reset" if toks[2..].contains(&"--hard") => return true,
                "clean"
                    if toks[2..].iter().any(|t| {
                        t.starts_with('-') && t.contains('f') && !t.starts_with("--")
                            || *t == "--force"
                    }) =>
                {
                    return true;
                }
                _ => {}
            }
        }
        if matches!(toks[0], "rm" | "ri" | "del" | "rmdir")
            && toks[1..].iter().any(|t| {
                matches!(
                    *t,
                    "-rf" | "-fr" | "-r" | "-f" | "-recurse" | "-force" | "/s" | "/f" | "/q"
                )
            })
        {
            return true;
        }
    }
    false
}

/// Extracts a normalized 1-2 token command prefix (skipping leading `cd`/`Set-Location`).
pub fn extract_command_prefix(cmd: &str) -> Option<String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() || has_dangerous_shell_metachars(trimmed, false) {
        return None;
    }
    if matches_high_risk_command(trimmed, false) {
        return None;
    }
    let segments = split_compound_outside_quotes(trimmed, false)?;
    let non_cd: Vec<&str> = segments
        .into_iter()
        .filter(|seg| !is_safe_cd_segment(seg))
        .collect();
    if non_cd.len() != 1 {
        return None;
    }
    let tokens = tokenize_segment(non_cd[0]);
    let raw_t1 = tokens.first()?.trim().to_ascii_lowercase();
    let t1_base = Path::new(&raw_t1)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&raw_t1)
        .to_ascii_lowercase();
    if t1_base.is_empty()
        || matches!(
            t1_base.as_str(),
            "cmd"
                | "cmd.exe"
                | "powershell"
                | "powershell.exe"
                | "pwsh"
                | "pwsh.exe"
                | "bash"
                | "bash.exe"
                | "sh"
                | "wsl"
                | "wsl.exe"
                | "python"
                | "python.exe"
                | "python3"
                | "py"
                | "node"
                | "node.exe"
                | "deno"
                | "bun"
                | "perl"
                | "ruby"
                | "php"
                | "mshta"
                | "mshta.exe"
                | "rundll32"
                | "rundll32.exe"
                | "regsvr32"
                | "wscript"
                | "cscript"
                | "certutil"
                | "bitsadmin"
                | "curl"
                | "curl.exe"
                | "wget"
                | "npx"
                | "npx.cmd"
        )
    {
        return None;
    }
    if let Some(raw_t2) = tokens.get(1) {
        let t2 = raw_t2.trim().to_ascii_lowercase();
        if t1_base == "git" && t2 == "config" {
            return None;
        }
        if (t1_base == "npm" || t1_base == "pnpm" || t1_base == "bun") && t2 == "run" {
            if let Some(raw_t3) = tokens.get(2) {
                let t3 = raw_t3.trim().to_ascii_lowercase();
                if !t3.is_empty() && !t3.starts_with('-') && !t3.contains('/') && !t3.contains('\\') {
                    return Some(format!("{t1_base} {t2} {t3}"));
                }
            }
            return None;
        }
        if !t2.is_empty()
            && !t2.starts_with('-')
            && !t2.starts_with('/')
            && !t2.contains('\\')
            && !t2.contains('/')
        {
            return Some(format!("{t1_base} {t2}"));
        }
    }
    if matches!(
        t1_base.as_str(),
        "git" | "npm" | "pnpm" | "yarn" | "cargo" | "pip" | "uv" | "docker"
    ) {
        return None;
    }
    Some(t1_base)
}

/// Classifies command risk considering shell dialect, persistent approved prefixes, and safe `&&`/`;` segments.
pub fn classify_command_for_shell(
    cmd: &str,
    shell: Option<&str>,
    approved_prefixes: &[String],
) -> RiskLevel {
    let trimmed = cmd.trim();
    let lower = trimmed.to_lowercase();
    let is_cmd = shell_is_cmd(shell);

    if matches_high_risk_command(trimmed, is_cmd) {
        return RiskLevel::High;
    }

    let medium_high_install = [
        "npm install",
        "npm i ",
        "pnpm add",
        "pnpm install",
        "yarn add",
        "pip install",
        "uv pip install",
        "cargo install",
        "cargo add",
        "winget ",
        "choco ",
        "scoop ",
        "git push",
        "curl ",
        "wget ",
    ];
    if medium_high_install.iter().any(|p| lower.contains(p)) {
        return RiskLevel::Medium;
    }

    if !trimmed.is_empty() && !has_dangerous_shell_metachars(trimmed, is_cmd) {
        if let Some(segments) = split_compound_outside_quotes(trimmed, is_cmd) {
            let all_safe = !segments.is_empty()
                && segments.into_iter().all(|seg| {
                    if is_safe_cd_segment(seg) {
                        return true;
                    }
                    if has_unsafe_builtin_flags(seg) {
                        return false;
                    }
                    let seg_norm = normalize_ws_lower(seg);
                    BUILTIN_SAFE_PREFIXES
                        .iter()
                        .any(|p| segment_matches_prefix(&seg_norm, p))
                        || approved_prefixes
                            .iter()
                            .any(|p| segment_matches_prefix(&seg_norm, p))
                });
            if all_safe {
                return RiskLevel::Low;
            }
        }
    }

    RiskLevel::Medium
}

/// Classifies command risk considering persistent approved prefixes and safe compound `&&`/`;` segments.
pub fn classify_command_with_rules(cmd: &str, approved_prefixes: &[String]) -> RiskLevel {
    classify_command_for_shell(cmd, None, approved_prefixes)
}

pub fn classify_command(cmd: &str) -> RiskLevel {
    classify_command_with_rules(cmd, &[])
}

pub fn decide_command_policy(mode: ApprovalMode, risk: RiskLevel) -> PolicyDecision {
    match mode {
        ApprovalMode::RequestReview => PolicyDecision::RequireApproval,
        ApprovalMode::Default => match risk {
            RiskLevel::Low => PolicyDecision::Allow,
            RiskLevel::Medium | RiskLevel::High => PolicyDecision::RequireApproval,
        },
        ApprovalMode::Auto => match risk {
            RiskLevel::Low | RiskLevel::Medium => PolicyDecision::Allow,
            RiskLevel::High => PolicyDecision::RequireApproval,
        },
        ApprovalMode::Turbo => PolicyDecision::Allow,
    }
}

pub fn decide_patch_policy(
    mode: ApprovalMode,
    has_deletions: bool,
    touches_sensitive: bool,
) -> (RiskLevel, PolicyDecision) {
    let risk = if touches_sensitive {
        RiskLevel::High
    } else if has_deletions {
        RiskLevel::Medium
    } else {
        RiskLevel::Low
    };

    let decision = match mode {
        ApprovalMode::RequestReview if touches_sensitive => PolicyDecision::RequireApproval,
        _ => PolicyDecision::Allow,
    };
    (risk, decision)
}

pub fn decide_read_policy(mode: ApprovalMode, touches_sensitive: bool) -> (RiskLevel, PolicyDecision) {
    if !touches_sensitive {
        return (RiskLevel::Low, PolicyDecision::Allow);
    }
    let decision = match mode {
        ApprovalMode::Turbo => PolicyDecision::Allow,
        _ => PolicyDecision::RequireApproval,
    };
    (RiskLevel::High, decision)
}

pub fn is_valid_http_url(raw: &str) -> Result<url::Url, String> {
    let trimmed = raw.trim();
    let parsed = url::Url::parse(trimmed)
        .map_err(|_| "URL invalida: informe uma URL http:// ou https:// bem-formada.".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("URL invalida: use apenas http:// ou https:// com host valido.".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(
            "URL invalida: credenciais embutidas (user:pass@) nao sao permitidas.".to_string(),
        );
    }
    Ok(parsed)
}

pub fn decide_browser_policy_with_mcp_port(
    mode: ApprovalMode,
    url: &str,
    mcp_port: Option<u16>,
) -> (RiskLevel, PolicyDecision) {
    let Ok(parsed) = is_valid_http_url(url) else {
        let decision = match mode {
            ApprovalMode::Turbo => PolicyDecision::Allow,
            _ => PolicyDecision::RequireApproval,
        };
        return (RiskLevel::High, decision);
    };
    let is_local = match parsed.host() {
        Some(url::Host::Domain(dom)) => dom.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    let is_own_mcp_port = is_local
        && mcp_port.is_some()
        && parsed.port_or_known_default() == mcp_port;
    let is_cloud_metadata = match parsed.host() {
        Some(url::Host::Ipv4(ip)) => ip.octets() == [169, 254, 169, 254] || ip.is_link_local(),
        Some(url::Host::Domain(dom)) => {
            dom.eq_ignore_ascii_case("metadata.google.internal")
                || dom.eq_ignore_ascii_case("metadata.goog")
        }
        _ => false,
    };

    if is_own_mcp_port || is_cloud_metadata {
        let decision = match mode {
            ApprovalMode::Turbo => PolicyDecision::Allow,
            _ => PolicyDecision::RequireApproval,
        };
        return (RiskLevel::High, decision);
    }

    let risk = if is_local {
        RiskLevel::Low
    } else {
        RiskLevel::Medium
    };

    let decision = match mode {
        ApprovalMode::RequestReview => PolicyDecision::RequireApproval,
        ApprovalMode::Default => {
            if is_local {
                PolicyDecision::Allow
            } else {
                PolicyDecision::RequireApproval
            }
        }
        ApprovalMode::Auto | ApprovalMode::Turbo => PolicyDecision::Allow,
    };
    (risk, decision)
}

pub fn decide_browser_policy(mode: ApprovalMode, url: &str) -> (RiskLevel, PolicyDecision) {
    decide_browser_policy_with_mcp_port(mode, url, None)
}

pub fn decide_computer_use_policy(mode: ApprovalMode, action: &str) -> (RiskLevel, PolicyDecision) {
    let normalized = action.trim().to_ascii_lowercase();
    let is_read_only = matches!(
        normalized.as_str(),
        "screenshot" | "capture" | "capture_window" | "list_windows" | "windows" | "wait"
    );

    if is_read_only {
        let decision = match mode {
            ApprovalMode::RequestReview => PolicyDecision::RequireApproval,
            ApprovalMode::Default | ApprovalMode::Auto | ApprovalMode::Turbo => {
                PolicyDecision::Allow
            }
        };
        return (RiskLevel::Low, decision);
    }

    let decision = match mode {
        ApprovalMode::RequestReview | ApprovalMode::Default => PolicyDecision::RequireApproval,
        ApprovalMode::Auto | ApprovalMode::Turbo => PolicyDecision::Allow,
    };
    (RiskLevel::Medium, decision)
}

pub fn decide_roblox_policy(mode: ApprovalMode, tool_name: &str) -> (RiskLevel, PolicyDecision) {
    let normalized = tool_name.trim().to_ascii_lowercase();
    let risk = match normalized.as_str() {
        "list_roblox_studios"
        | "get_studio_state"
        | "search_game_tree"
        | "inspect_instance"
        | "script_read"
        | "script_search"
        | "script_grep"
        | "get_console_output"
        | "search_asset"
        | "list_roblox_skills"
        | "get_roblox_skill"
        | "screen_capture"
        | "wait_job_finished" => RiskLevel::Low,
        "open_cloud_invoke" | "http_get" | "subagent" | "submit_feedback" => RiskLevel::High,
        _ => RiskLevel::Medium,
    };

    let decision = match mode {
        ApprovalMode::RequestReview => PolicyDecision::RequireApproval,
        ApprovalMode::Default => match risk {
            RiskLevel::Low => PolicyDecision::Allow,
            RiskLevel::Medium | RiskLevel::High => PolicyDecision::RequireApproval,
        },
        ApprovalMode::Auto => match risk {
            RiskLevel::Low | RiskLevel::Medium => PolicyDecision::Allow,
            RiskLevel::High => PolicyDecision::RequireApproval,
        },
        ApprovalMode::Turbo => PolicyDecision::Allow,
    };
    (risk, decision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let n = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "gpt_code_sec_{label}_{}_{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn ws(path: &Path, enabled: bool, is_active: bool) -> WorkspaceFolder {
        WorkspaceFolder {
            id: 1,
            path: clean_canonical_path(path).unwrap().to_string_lossy().to_string(),
            name: "test".into(),
            enabled,
            is_active,
            created_at: "2026-01-01T00:00:00Z".into(),
        }
    }

    #[test]
    fn resolves_inside_workspace_and_blocks_traversal() {
        let root = TempDirGuard::new("confinement");
        let allowed_dir = root.0.join("allowed");
        let outside_dir = root.0.join("outside");
        std::fs::create_dir_all(allowed_dir.join("src")).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();
        std::fs::write(allowed_dir.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(outside_dir.join("secret.txt"), "nope").unwrap();

        let workspaces = vec![ws(&allowed_dir, true, true)];

        let (resolved, _) = resolve_in_workspaces(&workspaces, Some("src/main.rs"), false).unwrap();
        assert!(resolved.ends_with("main.rs"));

        let (new_file, _) =
            resolve_in_workspaces(&workspaces, Some("src/nested/new.rs"), true).unwrap();
        assert!(new_file.ends_with("new.rs"));

        assert!(resolve_in_workspaces(&workspaces, Some("../outside/secret.txt"), false).is_err());
        assert!(
            resolve_in_workspaces(&workspaces, Some("missing/../outside/new.txt"), true).is_err()
        );

        let disabled = vec![ws(&allowed_dir, false, true)];
        assert!(resolve_in_workspaces(&disabled, Some("src/main.rs"), false).is_err());
    }

    #[test]
    fn classifies_commands_and_enforces_four_approval_modes() {
        assert_eq!(classify_command("git status"), RiskLevel::Low);
        assert_eq!(classify_command("cargo test"), RiskLevel::Low);
        assert_eq!(classify_command("dir && echo ok"), RiskLevel::Medium);
        assert_eq!(classify_command("npm install lucide-react"), RiskLevel::Medium);
        assert_eq!(classify_command("git reset --hard"), RiskLevel::High);
        assert_eq!(classify_command("Remove-Item -Recurse -Force dist"), RiskLevel::High);

        assert_eq!(
            decide_command_policy(ApprovalMode::RequestReview, RiskLevel::Low),
            PolicyDecision::RequireApproval
        );
        assert_eq!(
            decide_command_policy(ApprovalMode::Default, RiskLevel::Low),
            PolicyDecision::Allow
        );
        assert_eq!(
            decide_command_policy(ApprovalMode::Default, RiskLevel::Medium),
            PolicyDecision::RequireApproval
        );
        assert_eq!(
            decide_command_policy(ApprovalMode::Auto, RiskLevel::Medium),
            PolicyDecision::Allow
        );
        assert_eq!(
            decide_command_policy(ApprovalMode::Auto, RiskLevel::High),
            PolicyDecision::RequireApproval
        );
        assert_eq!(
            decide_command_policy(ApprovalMode::Turbo, RiskLevel::High),
            PolicyDecision::Allow
        );

        let (risk, dec) = decide_patch_policy(ApprovalMode::Default, false, false);
        assert_eq!(risk, RiskLevel::Low);
        assert_eq!(dec, PolicyDecision::Allow);

        let (del_risk, del_dec) = decide_patch_policy(ApprovalMode::Default, true, false);
        assert_eq!(del_risk, RiskLevel::Medium);
        assert_eq!(del_dec, PolicyDecision::Allow);

        let (sens_risk, sens_dec) = decide_patch_policy(ApprovalMode::Default, false, true);
        assert_eq!(sens_risk, RiskLevel::High);
        assert_eq!(sens_dec, PolicyDecision::Allow);

        let (rev_safe_risk, rev_safe_dec) = decide_patch_policy(ApprovalMode::RequestReview, false, false);
        assert_eq!(rev_safe_risk, RiskLevel::Low);
        assert_eq!(rev_safe_dec, PolicyDecision::Allow);

        let (rev_sens_risk, rev_sens_dec) = decide_patch_policy(ApprovalMode::RequestReview, false, true);
        assert_eq!(rev_sens_risk, RiskLevel::High);
        assert_eq!(rev_sens_dec, PolicyDecision::RequireApproval);

        let (_, local_dec) = decide_browser_policy(ApprovalMode::Default, "http://127.0.0.1:1420");
        let (_, remote_dec) = decide_browser_policy(ApprovalMode::Default, "https://example.com");
        assert_eq!(local_dec, PolicyDecision::Allow);
        assert_eq!(remote_dec, PolicyDecision::RequireApproval);

        let (shot_risk, shot_dec) = decide_computer_use_policy(ApprovalMode::Default, "screenshot");
        let (click_risk, click_dec_default) = decide_computer_use_policy(ApprovalMode::Default, "click");
        let (_, click_dec_auto) = decide_computer_use_policy(ApprovalMode::Auto, "click");
        let (_, shot_dec_review) = decide_computer_use_policy(ApprovalMode::RequestReview, "screenshot");
        assert_eq!(shot_risk, RiskLevel::Low);
        assert_eq!(shot_dec, PolicyDecision::Allow);
        assert_eq!(click_risk, RiskLevel::Medium);
        assert_eq!(click_dec_default, PolicyDecision::RequireApproval);
        assert_eq!(click_dec_auto, PolicyDecision::Allow);
        assert_eq!(shot_dec_review, PolicyDecision::RequireApproval);
    }

    #[test]
    fn extracts_prefixes_and_classifies_compound_commands_with_rules() {
        assert_eq!(
            extract_command_prefix("pnpm test --filter web").as_deref(),
            Some("pnpm test")
        );
        assert_eq!(
            extract_command_prefix("cd src-tauri && Cargo Check --release").as_deref(),
            Some("cargo check")
        );
        assert_eq!(
            extract_command_prefix("Set-Location -LiteralPath 'C:\\My Repo'; npm run build").as_deref(),
            Some("npm run build")
        );
        assert_eq!(extract_command_prefix("npx create-vite"), None);
        assert_eq!(extract_command_prefix("git config user.name foo"), None);
        assert_eq!(extract_command_prefix("pytest -q").as_deref(), Some("pytest"));
        assert_eq!(extract_command_prefix("cd src-tauri"), None);
        assert_eq!(extract_command_prefix("cargo test | Out-Null"), None);
        assert_eq!(extract_command_prefix("rm -rf dist"), None);

        // Compound built-in safe commands with cd / Set-Location
        assert_eq!(
            classify_command_with_rules("cd src-tauri && cargo check --tests", &[]),
            RiskLevel::Low
        );
        assert_eq!(
            classify_command_with_rules("Set-Location 'C:\\App'; git status", &[]),
            RiskLevel::Low
        );

        // Custom approved prefixes
        let rules = vec!["pnpm test".to_string(), "npm run lint".to_string()];
        assert_eq!(
            classify_command_with_rules("pnpm test --watch", &[]),
            RiskLevel::Medium
        );
        assert_eq!(
            classify_command_with_rules("pnpm test --watch", &rules),
            RiskLevel::Low
        );
        assert_eq!(
            classify_command_with_rules("cd web && pnpm test && npm run lint", &rules),
            RiskLevel::Low
        );

        // Dangerous metachars or high-risk segments never downgrade to Low
        assert_eq!(
            classify_command_with_rules("pnpm test | findstr fail", &rules),
            RiskLevel::Medium
        );
        assert_eq!(
            classify_command_with_rules("pnpm test > out.txt", &rules),
            RiskLevel::Medium
        );
        assert_eq!(
            classify_command_with_rules("pnpm test && rm -rf dist", &rules),
            RiskLevel::High
        );
        assert_eq!(
            classify_command_with_rules("cd web & pnpm test", &rules),
            RiskLevel::Medium
        );
        assert_eq!(
            classify_command_with_rules("pnpm test && pnpm install", &rules),
            RiskLevel::Medium
        );
    }

    #[test]
    fn hardening_regressions_cover_urls_paths_and_shell_bypasses() {
        assert_eq!(
            super::decide_browser_policy(
                super::ApprovalMode::Auto,
                "https://user:pass@localhost:3000"
            ),
            (super::RiskLevel::High, super::PolicyDecision::RequireApproval)
        );
        assert_eq!(
            super::decide_browser_policy(
                super::ApprovalMode::Default,
                "http://127.0.0.1:8080/app"
            ),
            (super::RiskLevel::Low, super::PolicyDecision::Allow)
        );
        assert_eq!(
            super::decide_browser_policy(super::ApprovalMode::Auto, "file:///C:/Windows/win.ini"),
            (super::RiskLevel::High, super::PolicyDecision::RequireApproval)
        );

        assert!(super::is_sensitive_path(std::path::Path::new("C:\\Repo\\.env. ")));
        assert!(super::is_sensitive_path(std::path::Path::new("C:\\Repo\\.env:stream")));

        assert_ne!(
            super::classify_command_for_shell("dir ' & del x '", Some("cmd"), &[]),
            super::RiskLevel::Low
        );
        assert_ne!(
            super::classify_command_for_shell("ls (calc)", Some("powershell"), &[]),
            super::RiskLevel::Low
        );
        assert_ne!(
            super::classify_command_for_shell("rg --pre evil foo", None, &[]),
            super::RiskLevel::Low
        );
        assert_ne!(
            super::classify_command_for_shell("git branch -D main", None, &[]),
            super::RiskLevel::Low
        );
        assert_eq!(
            super::extract_command_prefix(
                "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe -NoProfile"
            ),
            None
        );
        assert_eq!(super::extract_command_prefix("python -c print(1)"), None);

        let root = std::env::temp_dir().join(format!(
            "gpt_code_sec_ws_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let real_ws = root.join("real");
        std::fs::create_dir_all(&real_ws).unwrap();
        std::fs::write(real_ws.join("ok.txt"), "ok").unwrap();
        let workspaces = vec![
            crate::models::WorkspaceFolder {
                id: 1,
                path: root.join("missing").to_string_lossy().to_string(),
                name: "missing".into(),
                enabled: true,
                is_active: false,
                created_at: "2026-01-01T00:00:00Z".into(),
            },
            crate::models::WorkspaceFolder {
                id: 2,
                path: real_ws.to_string_lossy().to_string(),
                name: "real".into(),
                enabled: true,
                is_active: true,
                created_at: "2026-01-01T00:00:00Z".into(),
            },
        ];
        assert!(super::resolve_in_workspaces(&workspaces, Some("ok.txt"), false).is_ok());
        let _ = std::fs::remove_dir_all(&root);

        // Token masking & secret redaction checks
        assert_eq!(super::mask_token("abcdef1234567890"), "••••••••7890");
        assert_eq!(
            super::mask_mcp_url("https://demo.trycloudflare.com/mcp/secret_token_123456"),
            "https://demo.trycloudflare.com/mcp/••••••••"
        );
        let scrubbed = super::redact_secrets_in_text(
            "url=https://a.trycloudflare.com/mcp/mySecretToken999999 preview=/preview/prevTok123456789/shot-1.png",
            &["mySecretToken999999"],
        );
        assert!(!scrubbed.contains("mySecretToken999999"));
        assert!(!scrubbed.contains("prevTok123456789"));

        // SSRF own MCP port + cloud metadata + capture_window read-only + cargo --config
        assert_eq!(
            super::decide_browser_policy_with_mcp_port(
                super::ApprovalMode::Auto,
                "http://127.0.0.1:47921/mcp/tok",
                Some(47921)
            ).0,
            super::RiskLevel::High
        );
        assert_eq!(
            super::decide_browser_policy(super::ApprovalMode::Auto, "http://169.254.169.254/latest/meta-data").0,
            super::RiskLevel::High
        );
        assert_eq!(
            super::decide_computer_use_policy(super::ApprovalMode::Default, "capture_window"),
            (super::RiskLevel::Low, super::PolicyDecision::Allow)
        );
        assert_ne!(
            super::classify_command("cargo check --config build.rustc-wrapper=calc"),
            super::RiskLevel::Low
        );
        assert_ne!(
            super::classify_command("git diff --ext-diff"),
            super::RiskLevel::Low
        );
        assert!(super::is_sensitive_path(std::path::Path::new("/home/user/.aws/credentials")));
        assert!(super::is_sensitive_path(std::path::Path::new("C:\\app\\gpt_code.db")));
    }
}
