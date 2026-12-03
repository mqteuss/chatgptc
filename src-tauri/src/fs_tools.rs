use std::io::{BufRead, BufReader};
use std::path::Path;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ignore::WalkBuilder;
use regex::RegexBuilder;
use tokio::process::Command;

use crate::models::{DiffFileEntry, WorkspaceDiffSnapshot, WorkspaceFolder};
use crate::security::{
    active_workspace, clean_canonical_path, is_sensitive_path,
    is_windows_reparse_junction_or_symlink, resolve_in_workspaces,
};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn is_onedrive_cloud_placeholder(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
        const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
        const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
        const FILE_ATTRIBUTE_PINNED: u32 = 0x0008_0000;
        const FILE_ATTRIBUTE_UNPINNED: u32 = 0x0010_0000;
        let attrs = meta.file_attributes();
        if (attrs & FILE_ATTRIBUTE_PINNED) != 0 {
            return false;
        }
        (attrs
            & (FILE_ATTRIBUTE_OFFLINE
                | FILE_ATTRIBUTE_RECALL_ON_OPEN
                | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
                | FILE_ATTRIBUTE_UNPINNED))
            != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

pub fn open_file_with_retry(path: &Path) -> std::io::Result<std::fs::File> {
    let delays_ms = [0u64, 25, 60, 120];
    let mut last_err = None;
    for delay in delays_ms {
        if delay > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay));
        }
        match std::fs::File::open(path) {
            Ok(f) => return Ok(f),
            Err(e) => {
                let code = e.raw_os_error();
                let transient = matches!(code, Some(32) | Some(33))
                    || e.kind() == std::io::ErrorKind::PermissionDenied;
                last_err = Some(e);
                if !transient {
                    break;
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("falha ao abrir arquivo")))
}

pub fn decode_text_lossy_with_encoding(raw: &[u8]) -> (String, &'static str) {
    if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        if let Ok(s) = std::str::from_utf8(&raw[3..]) {
            return (s.to_string(), "UTF-8 BOM");
        }
    }
    if raw.starts_with(&[0xFF, 0xFE]) && raw.len() >= 2 {
        let units: Vec<u16> = raw[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return (String::from_utf16_lossy(&units), "UTF-16 LE");
    }
    if raw.starts_with(&[0xFE, 0xFF]) && raw.len() >= 2 {
        let units: Vec<u16> = raw[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return (String::from_utf16_lossy(&units), "UTF-16 BE");
    }
    match std::str::from_utf8(raw) {
        Ok(s) => (s.to_string(), "UTF-8"),
        Err(_) => (String::from_utf8_lossy(raw).into_owned(), "UTF-8 lossy"),
    }
}

pub fn read_large_file_streaming(
    resolved: &Path,
    start_line: Option<usize>,
    end_line: Option<usize>,
    max_bytes: usize,
) -> anyhow::Result<String> {
    let file = open_file_with_retry(resolved)?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);

    let start = start_line.unwrap_or(1).max(1);
    let target_end = end_line.unwrap_or(start.saturating_add(399));
    if target_end < start {
        return Err(anyhow::anyhow!(
            "end_line ({target_end}) menor que start_line ({start})"
        ));
    }

    let mut line_no = 0usize;
    let mut total_lines = 0usize;
    let mut uses_crlf = false;
    let mut collected: Vec<(usize, String)> = Vec::new();
    let mut collected_bytes = 0usize;
    let mut truncated_by_bytes = false;
    let mut buf = Vec::with_capacity(1024);

    loop {
        buf.clear();
        let n = reader.read_until(b'\n', &mut buf)?;
        if n == 0 {
            break;
        }
        line_no += 1;
        total_lines = line_no;
        if line_no == 1 && buf.starts_with(&[0xEF, 0xBB, 0xBF]) {
            buf.drain(..3);
        }
        if buf.ends_with(b"\r\n") {
            uses_crlf = true;
            buf.truncate(buf.len() - 2);
        } else if buf.ends_with(b"\n") {
            buf.pop();
            if buf.ends_with(b"\r") {
                uses_crlf = true;
                buf.pop();
            }
        }
        if buf[..buf.len().min(512)].contains(&0) {
            return Err(anyhow::anyhow!(
                "Arquivo binario nao suportado em read_file: {}",
                resolved.display()
            ));
        }

        if line_no >= start && line_no <= target_end {
            let line_str = String::from_utf8_lossy(&buf).into_owned();
            let row = format!("{:>5}: {}\n", line_no, line_str);
            if collected_bytes + row.len() + 256 > max_bytes {
                truncated_by_bytes = true;
                // Stop scanning further lines on multi-GB files once byte budget is reached if end_line wasn't requested
                if end_line.is_some() && line_no >= target_end {
                    break;
                }
                break;
            }
            collected_bytes += row.len();
            collected.push((line_no, line_str));
        } else if line_no > target_end && total_lines > target_end + 1000 {
            // Avoid counting millions of lines after the requested window
            break;
        }
    }

    if total_lines == 0 {
        return Ok(format!("Arquivo vazio: {}", resolved.display()));
    }
    if start > total_lines {
        return Err(anyhow::anyhow!(
            "start_line ({start}) excede o total de linhas ({total_lines})"
        ));
    }

    let actual_end = collected.last().map(|(l, _)| *l).unwrap_or(start);
    let eol = if uses_crlf { "CRLF" } else { "LF" };
    let mut out = format!(
        "Arquivo: {} (linhas {}-{} de {}+) [UTF-8, {}, streaming]\n",
        resolved.display(),
        start,
        actual_end,
        total_lines,
        eol
    );
    for (ln, txt) in collected {
        out.push_str(&format!("{:>5}: {}\n", ln, txt));
    }
    if truncated_by_bytes {
        out.push_str("\n...[limite de bytes atingido; use start_line/end_line]");
    }
    Ok(out)
}

#[cfg(test)]
pub struct ReadResult {
    pub content: String,
    pub workspace_path: String,
    pub sensitive: bool,
}

pub struct ImageReadResult {
    pub base64_data: String,
    pub mime_type: &'static str,
    pub bytes_len: usize,
    pub resolved_display: String,
    pub workspace_path: String,
    #[allow(dead_code)]
    pub sensitive: bool,
}

#[cfg(test)]
pub fn read_file_slice(
    workspaces: &[WorkspaceFolder],
    path: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
    max_bytes: Option<usize>,
) -> anyhow::Result<ReadResult> {
    let (resolved, ws) = resolve_in_workspaces(workspaces, Some(path), false)?;
    let sensitive = is_sensitive_path(&resolved);
    let max_b = max_bytes.unwrap_or(65_536).min(262_144);

    let raw_bytes = std::fs::read(&resolved)?;
    let text = String::from_utf8(raw_bytes)
        .map_err(|_| anyhow::anyhow!("Arquivo binario nao suportado em read_file: {}", resolved.display()))?;

    let start = start_line.unwrap_or(1).max(1);
    let target_end = end_line.unwrap_or(start + 399);

    let mut total = 0usize;
    let mut selected: Vec<(usize, &str)> = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        total = line_no;
        if line_no >= start && line_no <= target_end {
            selected.push((line_no, line));
        }
    }

    if total == 0 {
        return Ok(ReadResult {
            content: format!("Arquivo vazio: {}", resolved.display()),
            workspace_path: ws.path,
            sensitive,
        });
    }

    if start > total {
        return Err(anyhow::anyhow!(
            "start_line ({start}) excede o total de linhas ({total})"
        ));
    }

    let end = target_end.min(total);
    let mut out = format!(
        "Arquivo: {} (linhas {}-{} de {})\n",
        resolved.display(),
        start,
        end,
        total
    );

    for (line_no, line) in selected {
        let entry = format!("{:>5}: {}\n", line_no, line);
        if out.len() + entry.len() > max_b {
            out.push_str("\n...[limite de bytes atingido; use start_line/end_line]");
            break;
        }
        out.push_str(&entry);
    }

    Ok(ReadResult {
        content: out,
        workspace_path: ws.path,
        sensitive,
    })
}

#[cfg(test)]
pub fn list_directory(
    workspaces: &[WorkspaceFolder],
    path: Option<&str>,
    depth: Option<usize>,
    limit: Option<usize>,
) -> anyhow::Result<(String, String)> {
    let (resolved, ws) = resolve_in_workspaces(workspaces, path, false)?;
    let max_depth = depth.unwrap_or(2).clamp(1, 5);
    let max_items = limit.unwrap_or(200).clamp(1, 500);

    let mut builder = WalkBuilder::new(&resolved);
    builder
        .max_depth(Some(max_depth))
        .hidden(false)
        .git_ignore(true)
        .require_git(false)
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            name != ".git" && name != "node_modules" && name != "target" && name != ".gpt-code-target"
        });

    let mut entries = Vec::new();
    for item in builder.build().flatten() {
        let p = item.path();
        if p == resolved {
            continue;
        }
        let rel = p.strip_prefix(&resolved).unwrap_or(p);
        let suffix = if item.file_type().is_some_and(|ft| ft.is_dir()) {
            "/"
        } else {
            ""
        };
        entries.push(format!("{}{}", rel.to_string_lossy().replace('\\', "/"), suffix));
        if entries.len() >= max_items {
            break;
        }
    }
    entries.sort();

    let header = format!(
        "Diretorio: {} ({} itens, profundidade max {})\n",
        resolved.display(),
        entries.len(),
        max_depth
    );
    Ok((format!("{header}{}", entries.join("\n")), ws.path))
}

fn is_likely_binary_ext(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some(
            "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "gif"
                | "ico"
                | "bmp"
                | "exe"
                | "dll"
                | "pdb"
                | "lib"
                | "obj"
                | "rlib"
                | "so"
                | "dylib"
                | "wasm"
                | "woff"
                | "woff2"
                | "ttf"
                | "zip"
                | "gz"
                | "7z"
                | "tar"
                | "rar"
                | "jar"
                | "class"
                | "pyc"
                | "parquet"
                | "mp4"
                | "mp3"
                | "pdf"
                | "xlsx"
                | "docx"
                | "sqlite"
                | "db"
        )
    )
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut i = max_bytes;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

pub(crate) enum CompiledPattern {
    MatchAll,
    Substring(String),
    Regex { re: regex::Regex, base_only: bool },
    Invalid,
}

pub(crate) fn compile_wildcard_matcher(pattern: &str) -> CompiledPattern {
    let needle = pattern.trim().replace('\\', "/").to_lowercase();
    if needle.is_empty() {
        return CompiledPattern::MatchAll;
    }
    if !needle.contains('*') && !needle.contains('?') {
        return CompiledPattern::Substring(needle);
    }
    let base_only = !needle.contains('/');
    let escaped = regex::escape(&needle)
        .replace(r"\*\*/", "(?:.*/)?")
        .replace(r"\*\*", ".*")
        .replace(r"\*", "[^/]*")
        .replace(r"\?", ".");
    match RegexBuilder::new(&format!("^{escaped}$"))
        .case_insensitive(true)
        .build()
    {
        Ok(re) => CompiledPattern::Regex { re, base_only },
        Err(_) => CompiledPattern::Invalid,
    }
}

impl CompiledPattern {
    pub(crate) fn is_match(&self, rel_path: &str) -> bool {
        match self {
            Self::MatchAll => true,
            Self::Substring(sub) => rel_path.to_lowercase().contains(sub),
            Self::Regex { re, base_only } => {
                let target = if *base_only {
                    rel_path.rsplit('/').next().unwrap_or(rel_path)
                } else {
                    rel_path
                };
                re.is_match(target)
            }
            Self::Invalid => false,
        }
    }
}

pub fn grep_in_workspace(
    workspaces: &[WorkspaceFolder],
    pattern: &str,
    path: Option<&str>,
    glob_filter: Option<&str>,
    case_insensitive: bool,
    limit: Option<usize>,
) -> anyhow::Result<(String, String)> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (resolved, ws) = resolve_in_workspaces(workspaces, path, false)?;
    let max_matches = limit.unwrap_or(100).clamp(1, 300);

    let regex = RegexBuilder::new(pattern)
        .case_insensitive(case_insensitive)
        .build()
        .map_err(|e| anyhow::anyhow!("Regex invalida: {e}"))?;

    let mut builder = WalkBuilder::new(&resolved);
    builder
        .hidden(false)
        .git_ignore(true)
        .require_git(false)
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            name != ".git"
                && name != "node_modules"
                && name != "target"
                && name != ".gpt-code-target"
                && name != ".next"
                && name != "dist"
                && name != "build"
                && name != "package-lock.json"
                && name != "pnpm-lock.yaml"
                && name != "yarn.lock"
                && name != "Cargo.lock"
                && name != "bun.lock"
                && name != "bun.lockb"
        });

    let glob_matcher = glob_filter
        .filter(|s| !s.trim().is_empty())
        .map(compile_wildcard_matcher);
    let single_file = resolved.is_file();

    let total_found = AtomicUsize::new(0);
    let skipped_cloud = AtomicUsize::new(0);
    let skipped_large = AtomicUsize::new(0);
    let collected = Mutex::new(Vec::<(String, usize, String)>::new());

    builder.build_parallel().run(|| {
        let regex = &regex;
        let resolved = &resolved;
        let glob_matcher = &glob_matcher;
        let total_found = &total_found;
        let skipped_cloud = &skipped_cloud;
        let skipped_large = &skipped_large;
        let collected = &collected;
        Box::new(move |entry_res| {
            if total_found.load(Ordering::Relaxed) >= max_matches {
                return ignore::WalkState::Quit;
            }
            let Ok(entry) = entry_res else {
                return ignore::WalkState::Continue;
            };
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                return ignore::WalkState::Continue;
            }
            let file_path = entry.path();
            if is_likely_binary_ext(file_path) || is_sensitive_path(file_path) {
                return ignore::WalkState::Continue;
            }
            let rel = if single_file {
                file_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default()
            } else {
                file_path
                    .strip_prefix(resolved)
                    .unwrap_or(file_path)
                    .to_string_lossy()
                    .replace('\\', "/")
            };
            if let Some(m) = glob_matcher {
                if !m.is_match(&rel) {
                    return ignore::WalkState::Continue;
                }
            }
            let Ok(meta) = std::fs::symlink_metadata(file_path) else {
                return ignore::WalkState::Continue;
            };
            if is_windows_reparse_junction_or_symlink(&meta) {
                return ignore::WalkState::Continue;
            }
            if is_onedrive_cloud_placeholder(&meta) {
                skipped_cloud.fetch_add(1, Ordering::Relaxed);
                return ignore::WalkState::Continue;
            }
            if meta.len() > 2 * 1024 * 1024 {
                skipped_large.fetch_add(1, Ordering::Relaxed);
                return ignore::WalkState::Continue;
            }
            let Ok(bytes) = std::fs::read(file_path) else {
                return ignore::WalkState::Continue;
            };
            if bytes[..bytes.len().min(512)].contains(&0) {
                return ignore::WalkState::Continue;
            }
            let (content_owned, _) = decode_text_lossy_with_encoding(&bytes);
            let content = content_owned.as_str();

            let mut local = Vec::new();
            for (idx, line) in content.lines().enumerate() {
                if regex.is_match(line) {
                    let cut = floor_char_boundary(line, 220);
                    let clipped = if cut < line.len() {
                        format!("{}...", &line[..cut])
                    } else {
                        line.to_string()
                    };
                    local.push((rel.clone(), idx + 1, clipped));
                    if total_found.fetch_add(1, Ordering::Relaxed) + 1 >= max_matches {
                        break;
                    }
                }
            }
            if !local.is_empty() {
                if let Ok(mut guard) = collected.lock() {
                    guard.extend(local);
                }
            }
            ignore::WalkState::Continue
        })
    });

    let mut rows = collected.into_inner().unwrap_or_default();
    let cloud_cnt = skipped_cloud.load(Ordering::Relaxed);
    let large_cnt = skipped_large.load(Ordering::Relaxed);
    let mut note = String::new();
    if cloud_cnt > 0 || large_cnt > 0 {
        note = format!(
            "\n[nota: {cloud_cnt} placeholder(s) OneDrive online-only e {large_cnt} arquivo(s) >2 MiB ignorados]"
        );
    }
    if rows.is_empty() {
        return Ok((
            format!(
                "Nenhuma ocorrencia para '{}' em {}{}",
                pattern,
                resolved.display(),
                note
            ),
            ws.path,
        ));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    rows.truncate(max_matches);
    let formatted: Vec<String> = rows
        .into_iter()
        .map(|(rel, ln, txt)| format!("{rel}:{ln}: {txt}"))
        .collect();
    Ok((format!("{}{}", formatted.join("\n"), note), ws.path))
}

#[cfg(test)]
pub fn find_files_in_workspace(
    workspaces: &[WorkspaceFolder],
    pattern: &str,
    path: Option<&str>,
    limit: Option<usize>,
) -> anyhow::Result<(String, String)> {
    let (resolved, ws) = resolve_in_workspaces(workspaces, path, false)?;
    let max_items = limit.unwrap_or(150).clamp(1, 500);
    let matcher = compile_wildcard_matcher(pattern);

    let mut builder = WalkBuilder::new(&resolved);
    builder
        .hidden(false)
        .git_ignore(true)
        .require_git(false)
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            name != ".git" && name != "node_modules" && name != "target" && name != ".gpt-code-target"
        });

    let mut found = Vec::new();
    for entry in builder.build().flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(&resolved)
            .unwrap_or(entry.path())
            .to_string_lossy()
            .replace('\\', "/");
        if matcher.is_match(&rel) {
            found.push(rel);
            if found.len() >= max_items {
                break;
            }
        }
    }
    found.sort();

    if found.is_empty() {
        return Ok((
            format!("Nenhum arquivo encontrado para '{}' em {}", pattern, resolved.display()),
            ws.path,
        ));
    }
    Ok((found.join("\n"), ws.path))
}

pub fn canonical_folder_display(path: &Path) -> anyhow::Result<String> {
    let canon = clean_canonical_path(path)?;
    Ok(canon.to_string_lossy().to_string())
}

pub fn read_image_asset(
    workspaces: &[WorkspaceFolder],
    path: &str,
    max_bytes: Option<usize>,
) -> anyhow::Result<ImageReadResult> {
    let (resolved, ws) = resolve_in_workspaces(workspaces, Some(path), false)?;
    if !resolved.is_file() {
        return Err(anyhow::anyhow!(
            "Arquivo de imagem nao encontrado: {}",
            resolved.display()
        ));
    }

    let sensitive = is_sensitive_path(&resolved);
    let limit = max_bytes.unwrap_or(5 * 1024 * 1024).clamp(1024, 10 * 1024 * 1024);
    let meta = std::fs::metadata(&resolved)?;
    if meta.len() as usize > limit {
        return Err(anyhow::anyhow!(
            "Imagem excede o limite de {} bytes (atual: {} bytes).",
            limit,
            meta.len()
        ));
    }

    let bytes = std::fs::read(&resolved)?;
    let mime_type = detect_image_mime(&resolved, &bytes).ok_or_else(|| {
        anyhow::anyhow!(
            "Formato de imagem nao suportado (use PNG, JPG, WebP ou GIF): {}",
            resolved.display()
        )
    })?;

    Ok(ImageReadResult {
        base64_data: STANDARD.encode(&bytes),
        mime_type,
        bytes_len: bytes.len(),
        resolved_display: resolved.display().to_string(),
        workspace_path: ws.path,
        sensitive,
    })
}

fn detect_image_mime(path: &Path, bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => Some("image/png"),
        Some("jpg") | Some("jpeg") => Some("image/jpeg"),
        Some("webp") => Some("image/webp"),
        Some("gif") => Some("image/gif"),
        _ => None,
    }
}

fn run_git_cmd_builder(cwd: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(cwd).args(args);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

async fn run_git_capture(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = run_git_cmd_builder(cwd, args).output().await.ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).to_string())
}

pub fn count_diff_stats(diff_text: &str) -> (usize, usize) {
    let mut adds = 0usize;
    let mut dels = 0usize;
    for line in diff_text.lines() {
        if line.starts_with('+') && !line.starts_with("+++") {
            adds += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            dels += 1;
        }
    }
    (adds, dels)
}

pub fn parse_porcelain_entry(line: &str) -> Option<(String, String)> {
    if line.len() < 4 || !line.is_char_boundary(2) || !line.is_char_boundary(3) {
        return None;
    }
    if line.as_bytes()[2] != b' ' {
        return None;
    }
    let code = &line[..2];
    let raw_path = line[3..].trim();
    let is_rename_or_copy = code.contains('R') || code.contains('C');
    let path = if is_rename_or_copy {
        if let Some((_, new_part)) = raw_path.split_once(" -> ") {
            new_part.trim_matches('"').to_string()
        } else {
            raw_path.trim_matches('"').to_string()
        }
    } else {
        raw_path.trim_matches('"').to_string()
    };
    if path.is_empty() {
        return None;
    }
    let status = if code == "??" {
        "untracked"
    } else if code.contains('D') {
        "deleted"
    } else if code.contains('R') {
        "renamed"
    } else if code.contains('A') {
        "added"
    } else {
        "modified"
    };
    Some((status.to_string(), path))
}

pub async fn collect_workspace_diff(
    workspaces: &[WorkspaceFolder],
) -> anyhow::Result<WorkspaceDiffSnapshot> {
    let Some(ws) = active_workspace(workspaces) else {
        return Ok(WorkspaceDiffSnapshot {
            workspace_name: String::new(),
            workspace_path: String::new(),
            is_git_repo: false,
            total_additions: 0,
            total_deletions: 0,
            files: Vec::new(),
        });
    };

    let ws_path = Path::new(&ws.path);
    let in_repo = run_git_capture(ws_path, &["rev-parse", "--is-inside-work-tree"])
        .await
        .map(|s| s.trim() == "true")
        .unwrap_or(false);

    if !in_repo {
        return Ok(WorkspaceDiffSnapshot {
            workspace_name: ws.name.clone(),
            workspace_path: ws.path.clone(),
            is_git_repo: false,
            total_additions: 0,
            total_deletions: 0,
            files: Vec::new(),
        });
    }

    let has_head = run_git_capture(ws_path, &["rev-parse", "--verify", "HEAD"])
        .await
        .is_some();

    let (status_res, numstat_res, batch_diff_res) = if has_head {
        let s = run_git_capture(
            ws_path,
            &["-c", "core.quotepath=false", "status", "--porcelain=v1", "-uall"],
        );
        let n = collect_git_numstat_map(ws_path, true);
        let d = run_git_capture(
            ws_path,
            &["-c", "core.quotepath=false", "diff", "--unified=3", "--no-color", "HEAD"],
        );
        tokio::join!(s, n, d)
    } else {
        let s = run_git_capture(
            ws_path,
            &["-c", "core.quotepath=false", "status", "--porcelain=v1", "-uall"],
        );
        let n = collect_git_numstat_map(ws_path, false);
        let d = async { None };
        tokio::join!(s, n, d)
    };

    let status_out = status_res.unwrap_or_default();
    let numstat_map = numstat_res;
    let batch_map = batch_diff_res
        .as_deref()
        .map(split_unified_diff_by_file)
        .unwrap_or_default();

    let mut files = Vec::new();
    let mut total_additions = 0usize;
    let mut total_deletions = 0usize;

    for line in status_out.lines().take(250) {
        let Some((status, rel_path)) = parse_porcelain_entry(line) else {
            continue;
        };

        let (diff_text, exact_counts) = if status == "untracked" {
            build_untracked_diff(&ws_path.join(&rel_path), &rel_path)
        } else if has_head {
            let norm_key = rel_path.replace('\\', "/");
            let text = match batch_map.get(&norm_key) {
                Some(cached) => cached.clone(),
                None => run_git_capture(
                    ws_path,
                    &["-c", "core.quotepath=false", "diff", "--unified=3", "--no-color", "HEAD", "--", &rel_path],
                )
                .await
                .unwrap_or_default(),
            };
            (text, numstat_map.get(&norm_key).copied())
        } else {
            let staged = run_git_capture(
                ws_path,
                &["-c", "core.quotepath=false", "diff", "--unified=3", "--no-color", "--cached", "--", &rel_path],
            )
            .await
            .unwrap_or_default();
            let text = if staged.is_empty() {
                run_git_capture(
                    ws_path,
                    &["-c", "core.quotepath=false", "diff", "--unified=3", "--no-color", "--", &rel_path],
                )
                .await
                .unwrap_or_default()
            } else {
                staged
            };
            (text, numstat_map.get(&rel_path).copied())
        };

        let (adds, dels) = exact_counts.unwrap_or_else(|| count_diff_stats(&diff_text));
        total_additions += adds;
        total_deletions += dels;

        files.push(DiffFileEntry {
            path: rel_path,
            status,
            additions: adds,
            deletions: dels,
            diff_text,
            source: "git".to_string(),
        });
    }

    Ok(WorkspaceDiffSnapshot {
        workspace_name: ws.name.clone(),
        workspace_path: ws.path.clone(),
        is_git_repo: true,
        total_additions,
        total_deletions,
        files,
    })
}

fn build_untracked_diff(full: &Path, rel_path: &str) -> (String, Option<(usize, usize)>) {
    match std::fs::symlink_metadata(full) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_file() && meta.len() <= 1024 * 1024 => {
            match std::fs::read_to_string(full) {
                Ok(txt) => {
                    let total_lines = if txt.is_empty() {
                        0
                    } else {
                        txt.lines().count().max(1)
                    };
                    let mut body = txt
                        .lines()
                        .take(800)
                        .map(|l| format!("+{l}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    if total_lines > 800 {
                        body.push_str(&format!("\n... (+{} linhas ocultadas no preview)", total_lines - 800));
                    }
                    let text = format!(
                        "--- /dev/null\n+++ b/{rel_path}\n@@ -0,0 +1,{total_lines} @@\n{body}"
                    );
                    (text, Some((total_lines, 0)))
                }
                Err(_) => (
                    format!("--- /dev/null\n+++ b/{rel_path}\n(arquivo binario)"),
                    Some((0, 0)),
                ),
            }
        }
        _ => (
            format!("--- /dev/null\n+++ b/{rel_path}\n(novo arquivo > 1 MB)"),
            Some((0, 0)),
        ),
    }
}

fn split_unified_diff_by_file(raw: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let mut current_key: Option<String> = None;
    let mut buf = String::new();

    for line in raw.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(prev) = current_key.take() {
                map.insert(prev, std::mem::take(&mut buf));
            }
            let trimmed = rest.trim_end_matches(&['\r', '\n'][..]);
            let key = if let Some((_, b_part)) = trimmed.rsplit_once(" b/") {
                b_part.trim_matches('"').replace('\\', "/")
            } else {
                String::new()
            };
            if !key.is_empty() {
                current_key = Some(key);
            }
        }
        if current_key.is_some() {
            buf.push_str(line);
        }
    }
    if let Some(prev) = current_key.take() {
        map.insert(prev, buf);
    }
    map
}

fn parse_git_numstat_z(raw: &str) -> std::collections::HashMap<String, (usize, usize)> {
    let mut map = std::collections::HashMap::new();
    let tokens: Vec<&str> = raw.split('\0').collect();
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        i += 1;
        if tok.is_empty() {
            continue;
        }
        let mut parts = tok.splitn(3, '\t');
        let (Some(adds_s), Some(dels_s), Some(path_part)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let adds = adds_s.parse::<usize>().unwrap_or(0);
        let dels = dels_s.parse::<usize>().unwrap_or(0);
        let path = if path_part.is_empty() {
            // Rename/copy entry encodes two extra NUL-terminated tokens: old_path then new_path.
            let _old_path = tokens.get(i).copied().unwrap_or_default();
            let new_path = tokens.get(i + 1).copied().unwrap_or_default();
            i += 2;
            new_path
        } else {
            path_part
        };
        if !path.is_empty() {
            map.insert(path.replace('\\', "/"), (adds, dels));
        }
    }
    map
}

async fn collect_git_numstat_map(
    ws_path: &Path,
    has_head: bool,
) -> std::collections::HashMap<String, (usize, usize)> {
    if has_head {
        let raw = run_git_capture(
            ws_path,
            &["-c", "core.quotepath=false", "diff", "-z", "--numstat", "HEAD"],
        )
        .await
        .unwrap_or_default();
        return parse_git_numstat_z(&raw);
    }

    let mut combined = run_git_capture(
        ws_path,
        &["-c", "core.quotepath=false", "diff", "-z", "--numstat"],
    )
    .await
    .map(|s| parse_git_numstat_z(&s))
    .unwrap_or_default();
    if let Some(staged_raw) = run_git_capture(
        ws_path,
        &["-c", "core.quotepath=false", "diff", "-z", "--numstat", "--cached"],
    )
    .await
    {
        for (path, (adds, dels)) in parse_git_numstat_z(&staged_raw) {
            combined
                .entry(path)
                .and_modify(|e| {
                    e.0 += adds;
                    e.1 += dels;
                })
                .or_insert((adds, dels));
        }
    }
    combined
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_git_porcelain_lines() {
        assert_eq!(
            parse_porcelain_entry(" M src/App.tsx"),
            Some(("modified".into(), "src/App.tsx".into()))
        );
        assert_eq!(
            parse_porcelain_entry("?? src/new.ts"),
            Some(("untracked".into(), "src/new.ts".into()))
        );
        assert_eq!(
            parse_porcelain_entry("R  old.ts -> src/new.ts"),
            Some(("renamed".into(), "src/new.ts".into()))
        );
    }

    #[test]
    fn counts_unified_diff_additions_and_deletions() {
        let diff = "--- a/a.ts\n+++ b/a.ts\n@@ -1,2 +1,3 @@\n keep\n-old\n+new1\n+new2\n";
        assert_eq!(count_diff_stats(diff), (2, 1));
    }

    #[test]
    fn counts_all_lines_for_large_untracked_files_and_numstat() {
        let dir = std::env::temp_dir().join(format!("gpt_code_diff_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("big.ts");
        let content = (1..=420).map(|i| format!("export const x{i} = {i};")).collect::<Vec<_>>().join("\n");
        std::fs::write(&file, &content).unwrap();

        let (text, counts) = build_untracked_diff(&file, "big.ts");
        assert_eq!(counts, Some((420, 0)));
        assert!(text.contains("@@ -0,0 +1,420 @@"));
        let _ = std::fs::remove_dir_all(&dir);

        let numstat = parse_git_numstat_z("120\t35\tsrc/App.tsx\x0010\t2\t\x00old.ts\x00new.ts\x00");
        assert_eq!(numstat.get("src/App.tsx"), Some(&(120, 35)));
        assert_eq!(numstat.get("new.ts"), Some(&(10, 2)));
    }

    #[test]
    fn grep_clips_utf8_safely_at_byte_220_boundary() {
        let dir = std::env::temp_dir().join(format!("gpt_code_utf8_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 5 ASCII bytes + 120 2-byte chars ('ç') places byte 220 inside a multi-byte scalar.
        let tricky = format!("// a {}\n", "ç".repeat(120));
        std::fs::write(dir.join("ptbr.ts"), &tricky).unwrap();
        let ws = vec![WorkspaceFolder {
            id: 1,
            path: clean_canonical_path(&dir).unwrap().to_string_lossy().to_string(),
            name: "utf8".into(),
            enabled: true,
            is_active: true,
            created_at: "2026-01-01T00:00:00Z".into(),
        }];
        let (out, _) = grep_in_workspace(&ws, "ç+", None, None, false, None).unwrap();
        assert!(out.contains("ptbr.ts:1:"));
        assert!(out.ends_with("..."));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn splits_batch_unified_diff_per_file() {
        let batch = "\
diff --git a/src/a.ts b/src/a.ts
--- a/src/a.ts
+++ b/src/a.ts
@@ -1 +1 @@
-a
+A
diff --git a/src/sub/b file.ts b/src/sub/b file.ts
--- a/src/sub/b file.ts
+++ b/src/sub/b file.ts
@@ -1 +1 @@
-b
+B
";
        let map = split_unified_diff_by_file(batch);
        assert_eq!(map.len(), 2);
        assert!(map["src/a.ts"].contains("+A"));
        assert!(map["src/sub/b file.ts"].contains("+B"));
    }
}
