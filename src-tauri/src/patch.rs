use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use similar::TextDiff;

use crate::models::WorkspaceFolder;
use crate::security::{clean_canonical_path, is_sensitive_path, resolve_in_workspaces};

#[derive(Debug, Clone)]
pub enum PatchOp {
    AddFile {
        path: String,
        content: String,
    },
    DeleteFile {
        path: String,
    },
    UpdateFile {
        path: String,
        move_to: Option<String>,
        hunks: Vec<PatchHunk>,
    },
}

#[derive(Debug, Clone)]
pub struct PatchHunk {
    pub context_header: Option<String>,
    pub lines: Vec<HunkLine>,
}

#[derive(Debug, Clone)]
pub enum HunkLine {
    Context(String),
    Remove(String),
    Add(String),
}

pub struct PreparedPatch {
    pub ops: Vec<ResolvedPatchOp>,
    pub unified_preview: String,
    pub has_deletions: bool,
    pub touches_sensitive: bool,
    pub primary_workspace: String,
    pub expected_before_hashes: Vec<(PathBuf, Option<String>)>,
}

pub enum ResolvedPatchOp {
    Write {
        target: PathBuf,
        new_content: String,
        kind: &'static str,
    },
    MoveAndWrite {
        from: PathBuf,
        to: PathBuf,
        new_content: String,
    },
    Delete {
        target: PathBuf,
    },
}

fn is_patch_op_header(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with("*** Add File:")
        || trimmed.starts_with("*** Delete File:")
        || trimmed.starts_with("*** Update File:")
        || trimmed.starts_with("*** Move to:")
}

pub fn parse_apply_patch(input: &str) -> anyhow::Result<Vec<PatchOp>> {
    let normalized = input.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let start_idx = lines
        .iter()
        .position(|l| l.trim() == "*** Begin Patch")
        .ok_or_else(|| anyhow::anyhow!("Patch invalido: falta '*** Begin Patch'"))?;
    let end_idx = lines
        .iter()
        .rposition(|l| l.trim() == "*** End Patch")
        .ok_or_else(|| anyhow::anyhow!("Patch invalido: falta '*** End Patch'"))?;
    if end_idx <= start_idx {
        return Err(anyhow::anyhow!("Patch invalido: marcadores fora de ordem"));
    }

    let body = &lines[start_idx + 1..end_idx];
    let mut ops = Vec::new();
    let mut i = 0;

    while i < body.len() {
        let line = body[i];
        if line.trim().is_empty() {
            i += 1;
            continue;
        }

        if let Some(path) = line.strip_prefix("*** Add File:") {
            let path = path.trim().to_string();
            if path.is_empty() {
                return Err(anyhow::anyhow!("Caminho vazio em '*** Add File:'"));
            }
            i += 1;
            let mut added = Vec::new();
            while i < body.len() && !is_patch_op_header(body[i]) {
                if let Some(rest) = body[i].strip_prefix('+') {
                    added.push(rest);
                } else if body[i].trim().is_empty()
                    && (i + 1 >= body.len() || is_patch_op_header(body[i + 1]))
                {
                    i += 1;
                    break;
                } else {
                    return Err(anyhow::anyhow!(
                        "Linha invalida em Add File ({path}): esperado prefixo '+'"
                    ));
                }
                i += 1;
            }
            let mut content = added.join("\n");
            if !added.is_empty() {
                content.push('\n');
            }
            ops.push(PatchOp::AddFile { path, content });
        } else if let Some(path) = line.strip_prefix("*** Delete File:") {
            let path = path.trim().to_string();
            if path.is_empty() {
                return Err(anyhow::anyhow!("Caminho vazio em '*** Delete File:'"));
            }
            ops.push(PatchOp::DeleteFile { path });
            i += 1;
        } else if let Some(path) = line.strip_prefix("*** Update File:") {
            let path = path.trim().to_string();
            if path.is_empty() {
                return Err(anyhow::anyhow!("Caminho vazio em '*** Update File:'"));
            }
            i += 1;
            let mut move_to = None;
            if i < body.len() {
                if let Some(dest) = body[i].strip_prefix("*** Move to:") {
                    let trimmed_dest = dest.trim().to_string();
                    if trimmed_dest.is_empty() {
                        return Err(anyhow::anyhow!("Caminho vazio em '*** Move to:'"));
                    }
                    move_to = Some(trimmed_dest);
                    i += 1;
                }
            }
            let mut hunks = Vec::new();
            while i < body.len() && !is_patch_op_header(body[i]) {
                if body[i].trim().is_empty() {
                    i += 1;
                    continue;
                }
                if body[i].starts_with("@@") {
                    let header = body[i].trim_start_matches('@').trim();
                    let context_header = if header.is_empty() {
                        None
                    } else {
                        Some(header.to_string())
                    };
                    i += 1;
                    let mut hunk_lines = Vec::new();
                    while i < body.len()
                        && !body[i].starts_with("@@")
                        && !is_patch_op_header(body[i])
                    {
                        let l = body[i];
                        if l.trim() == "*** End of File" {
                            i += 1;
                            continue;
                        }
                        if let Some(rest) = l.strip_prefix(' ') {
                            hunk_lines.push(HunkLine::Context(rest.to_string()));
                        } else if let Some(rest) = l.strip_prefix('-') {
                            hunk_lines.push(HunkLine::Remove(rest.to_string()));
                        } else if let Some(rest) = l.strip_prefix('+') {
                            hunk_lines.push(HunkLine::Add(rest.to_string()));
                        } else if l.is_empty() {
                            if i + 1 >= body.len()
                                || body[i + 1].starts_with("@@")
                                || is_patch_op_header(body[i + 1])
                            {
                                i += 1;
                                break;
                            }
                            hunk_lines.push(HunkLine::Context(String::new()));
                        } else {
                            return Err(anyhow::anyhow!(
                                "Linha de hunk invalida em Update File ({path}): '{l}'"
                            ));
                        }
                        i += 1;
                    }
                    hunks.push(PatchHunk {
                        context_header,
                        lines: hunk_lines,
                    });
                } else {
                    // Single implicit hunk without @@ header
                    let mut hunk_lines = Vec::new();
                    while i < body.len()
                        && !body[i].starts_with("@@")
                        && !is_patch_op_header(body[i])
                    {
                        let l = body[i];
                        if l.trim() == "*** End of File" {
                            i += 1;
                            continue;
                        }
                        if let Some(rest) = l.strip_prefix(' ') {
                            hunk_lines.push(HunkLine::Context(rest.to_string()));
                        } else if let Some(rest) = l.strip_prefix('-') {
                            hunk_lines.push(HunkLine::Remove(rest.to_string()));
                        } else if let Some(rest) = l.strip_prefix('+') {
                            hunk_lines.push(HunkLine::Add(rest.to_string()));
                        } else if l.is_empty() {
                            if i + 1 >= body.len()
                                || body[i + 1].starts_with("@@")
                                || is_patch_op_header(body[i + 1])
                            {
                                i += 1;
                                break;
                            }
                            hunk_lines.push(HunkLine::Context(String::new()));
                        } else {
                            return Err(anyhow::anyhow!(
                                "Linha invalida em Update File ({path}): '{l}'"
                            ));
                        }
                        i += 1;
                    }
                    if !hunk_lines.is_empty() {
                        hunks.push(PatchHunk {
                            context_header: None,
                            lines: hunk_lines,
                        });
                    }
                }
            }
            ops.push(PatchOp::UpdateFile {
                path,
                move_to,
                hunks,
            });
        } else {
            return Err(anyhow::anyhow!(
                "Operacao desconhecida no patch: '{}'",
                line
            ));
        }
    }

    if ops.is_empty() {
        return Err(anyhow::anyhow!("Patch vazio: nenhuma operacao informada."));
    }
    Ok(ops)
}

fn patch_path_key(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    {
        s.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        s
    }
}

pub fn prepare_patch(workspaces: &[WorkspaceFolder], input: &str) -> anyhow::Result<PreparedPatch> {
    let parsed = parse_apply_patch(input)?;
    let mut resolved_ops = Vec::with_capacity(parsed.len());
    let mut diff_chunks = Vec::new();
    let mut has_deletions = false;
    let mut touches_sensitive = false;
    let mut primary_workspace = String::new();
    let mut virtual_fs: HashMap<String, Option<String>> = HashMap::new();

    for op in parsed {
        match op {
            PatchOp::AddFile { path, content } => {
                let (target, ws) = resolve_in_workspaces(workspaces, Some(&path), true)?;
                if primary_workspace.is_empty() {
                    primary_workspace = ws.path.clone();
                }
                if is_sensitive_path(&target) {
                    touches_sensitive = true;
                }
                let key = patch_path_key(&target);
                let old = match virtual_fs.get(&key) {
                    Some(Some(prev)) => {
                        has_deletions = true;
                        prev.clone()
                    }
                    Some(None) => String::new(),
                    None => {
                        if let Ok(meta) = std::fs::symlink_metadata(&target) {
                            if meta.is_dir() {
                                return Err(anyhow::anyhow!(
                                    "Add File bloqueado: '{}' e um diretorio.",
                                    target.display()
                                ));
                            }
                            has_deletions = true;
                            std::fs::read_to_string(&target)?
                        } else {
                            String::new()
                        }
                    }
                };
                virtual_fs.insert(key, Some(content.clone()));
                let label = relative_patch_label(&target, &ws.path);
                diff_chunks.push(format_diff(&label, &old, &content));
                resolved_ops.push(ResolvedPatchOp::Write {
                    target,
                    new_content: content,
                    kind: "A",
                });
            }
            PatchOp::DeleteFile { path } => {
                let (parent_raw, file_name) = match Path::new(path.trim()).parent() {
                    Some(par) => (
                        par,
                        Path::new(path.trim())
                            .file_name()
                            .ok_or_else(|| anyhow::anyhow!("Caminho invalido em Delete File: {path}"))?,
                    ),
                    None => return Err(anyhow::anyhow!("Caminho invalido em Delete File: {path}")),
                };
                let (target_parent, ws) = if parent_raw.as_os_str().is_empty() {
                    resolve_in_workspaces(workspaces, None, false)?
                } else {
                    resolve_in_workspaces(workspaces, Some(&parent_raw.to_string_lossy()), true)?
                };
                #[cfg(windows)]
                crate::security::validate_windows_new_component(file_name)?;
                let target = target_parent.join(file_name);
                if primary_workspace.is_empty() {
                    primary_workspace = ws.path.clone();
                }
                has_deletions = true;
                if is_sensitive_path(&target) {
                    touches_sensitive = true;
                }
                let meta = std::fs::symlink_metadata(&target).map_err(|_| {
                    anyhow::anyhow!("Caminho nao encontrado para Delete File: {}", target.display())
                })?;
                if crate::security::is_windows_reparse_junction_or_symlink(&meta) {
                    return Err(anyhow::anyhow!(
                        "Delete File bloqueado por symlink/junction no destino: {}",
                        target.display()
                    ));
                }
                if meta.is_dir() {
                    return Err(anyhow::anyhow!(
                        "Delete File nao remove diretorios: {}",
                        target.display()
                    ));
                }
                let key = patch_path_key(&target);
                let old = match virtual_fs.get(&key) {
                    Some(Some(prev)) => prev.clone(),
                    _ if meta.file_type().is_symlink() => String::new(),
                    _ => std::fs::read_to_string(&target).unwrap_or_default(),
                };
                virtual_fs.insert(key, None);
                let label = relative_patch_label(&target, &ws.path);
                diff_chunks.push(format_diff(&label, &old, ""));
                resolved_ops.push(ResolvedPatchOp::Delete { target });
            }
            PatchOp::UpdateFile {
                path,
                move_to,
                hunks,
            } => {
                let (src, ws) = resolve_in_workspaces(workspaces, Some(&path), false)?;
                if primary_workspace.is_empty() {
                    primary_workspace = ws.path.clone();
                }
                if is_sensitive_path(&src) {
                    touches_sensitive = true;
                }
                let src_key = patch_path_key(&src);
                let raw_old = match virtual_fs.get(&src_key) {
                    Some(Some(prev)) => prev.clone(),
                    Some(None) => {
                        return Err(anyhow::anyhow!(
                            "Update File apos Delete File no mesmo patch: {}",
                            src.display()
                        ));
                    }
                    None => std::fs::read_to_string(&src).map_err(|e| {
                        anyhow::anyhow!("Falha ao ler '{}': {e}", src.display())
                    })?,
                };
                let uses_crlf = raw_old.contains("\r\n");
                let normalized_old = raw_old.replace("\r\n", "\n");
                let new_normalized = apply_hunks(&normalized_old, &hunks, &path)?;
                let new_content = if uses_crlf {
                    new_normalized.replace('\n', "\r\n")
                } else {
                    new_normalized.clone()
                };

                if let Some(dest_str) = move_to {
                    let (mut dest, dest_ws) =
                        resolve_in_workspaces(workspaces, Some(&dest_str), true)?;
                    // Preserve requested case for Windows case-only renames when canonicalize kept old case.
                    if let (Some(req_name), Some(src_name), Some(dest_name)) = (
                        Path::new(dest_str.trim()).file_name(),
                        src.file_name(),
                        dest.file_name(),
                    ) {
                        if req_name != dest_name
                            && req_name.to_string_lossy().eq_ignore_ascii_case(&dest_name.to_string_lossy())
                            && src.parent() == dest.parent()
                            && src_name.to_string_lossy().eq_ignore_ascii_case(&req_name.to_string_lossy())
                        {
                            dest = dest.with_file_name(req_name);
                        }
                    }
                    if is_sensitive_path(&dest) {
                        touches_sensitive = true;
                    }
                    if std::fs::symlink_metadata(&dest).is_ok()
                        && !patch_path_key(&dest).eq(&src_key)
                    {
                        has_deletions = true;
                    }
                    if dest != src {
                        has_deletions = true;
                    }
                    virtual_fs.insert(src_key, None);
                    virtual_fs.insert(patch_path_key(&dest), Some(new_content.clone()));
                    let src_label = relative_patch_label(&src, &ws.path);
                    let dest_label = relative_patch_label(&dest, &dest_ws.path);
                    diff_chunks.push(format_diff(
                        &format!("{src_label} -> {dest_label}"),
                        &normalized_old,
                        &new_normalized,
                    ));
                    resolved_ops.push(ResolvedPatchOp::MoveAndWrite {
                        from: src,
                        to: dest,
                        new_content,
                    });
                } else {
                    virtual_fs.insert(src_key, Some(new_content.clone()));
                    let label = relative_patch_label(&src, &ws.path);
                    diff_chunks.push(format_diff(
                        &label,
                        &normalized_old,
                        &new_normalized,
                    ));
                    resolved_ops.push(ResolvedPatchOp::Write {
                        target: src,
                        new_content,
                        kind: "M",
                    });
                }
            }
        }
    }

    let mut seen_hash_keys = HashSet::new();
    let mut expected_before_hashes = Vec::new();
    let mut record_expected = |p: &Path| -> anyhow::Result<()> {
        let k = patch_path_key(p);
        if seen_hash_keys.insert(k) {
            let h = match std::fs::symlink_metadata(p) {
                Ok(meta) if meta.is_file() => {
                    let b = std::fs::read(p)?;
                    Some(crate::snapshots::sha256_hex(&b))
                }
                _ => None,
            };
            expected_before_hashes.push((p.to_path_buf(), h));
        }
        Ok(())
    };
    for op in &resolved_ops {
        match op {
            ResolvedPatchOp::Write { target, .. } | ResolvedPatchOp::Delete { target } => {
                record_expected(target)?;
            }
            ResolvedPatchOp::MoveAndWrite { from, to, .. } => {
                record_expected(from)?;
                record_expected(to)?;
            }
        }
    }

    Ok(PreparedPatch {
        ops: resolved_ops,
        unified_preview: diff_chunks.join("\n"),
        has_deletions,
        touches_sensitive,
        primary_workspace,
        expected_before_hashes,
    })
}

fn snapshot_path_backup(
    path: &Path,
    seen: &mut HashSet<String>,
    out: &mut Vec<(String, bool, Option<Vec<u8>>)>,
) -> anyhow::Result<()> {
    let dedup_key = patch_path_key(path);
    if !seen.insert(dedup_key) {
        return Ok(());
    }
    let key = path.to_string_lossy().to_string();
    if path.is_file() {
        let bytes = std::fs::read(path)?;
        out.push((key, true, Some(bytes)));
    } else {
        out.push((key, false, None));
    }
    Ok(())
}

pub type PatchBackupEntry = (String, bool, Option<Vec<u8>>);

/// Captures pre-patch contents/existence of every touched path in `prepared.ops`.
pub fn capture_patch_backups(
    prepared: &PreparedPatch,
) -> anyhow::Result<Vec<PatchBackupEntry>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for op in &prepared.ops {
        match op {
            ResolvedPatchOp::Write { target, .. } | ResolvedPatchOp::Delete { target } => {
                snapshot_path_backup(target, &mut seen, &mut out)?;
            }
            ResolvedPatchOp::MoveAndWrite { from, to, .. } => {
                snapshot_path_backup(from, &mut seen, &mut out)?;
                snapshot_path_backup(to, &mut seen, &mut out)?;
            }
        }
    }
    Ok(out)
}

/// Builds typed file operation entries for the persistent Snapshot Engine.
pub fn snapshot_entries_for_patch(prepared: &PreparedPatch) -> Vec<(PathBuf, &'static str)> {
    let mut out = Vec::new();
    for op in &prepared.ops {
        match op {
            ResolvedPatchOp::Write { target, kind, .. } => {
                let op_kind = if *kind == "A" { "add" } else { "modify" };
                out.push((target.clone(), op_kind));
            }
            ResolvedPatchOp::MoveAndWrite { from, to, .. } => {
                out.push((from.clone(), "move_from"));
                if patch_path_key(from) != patch_path_key(to) {
                    out.push((to.clone(), "move_to"));
                }
            }
            ResolvedPatchOp::Delete { target } => {
                out.push((target.clone(), "delete"));
            }
        }
    }
    out
}

static PATCH_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

enum PatchUndoOp {
    RestorePath {
        path: PathBuf,
        prev_bytes: Option<Vec<u8>>,
    },
    RevertCaseRename {
        original_from: PathBuf,
        current_to: PathBuf,
        prev_bytes: Vec<u8>,
    },
}

fn ensure_parent_dirs_tracked(
    target_parent: &Path,
    created_dirs: &mut Vec<PathBuf>,
) -> anyhow::Result<()> {
    let mut missing = Vec::new();
    let mut cur = Some(target_parent);
    while let Some(d) = cur {
        if d.as_os_str().is_empty() || d.exists() {
            break;
        }
        missing.push(d.to_path_buf());
        cur = d.parent();
    }
    for d in missing.into_iter().rev() {
        std::fs::create_dir(&d)?;
        created_dirs.push(d);
    }
    Ok(())
}

pub fn execute_prepared_patch(prepared: PreparedPatch) -> anyhow::Result<String> {
    if !prepared.primary_workspace.is_empty() {
        let total_write_bytes: u64 = prepared
            .ops
            .iter()
            .map(|op| match op {
                ResolvedPatchOp::Write { new_content, .. }
                | ResolvedPatchOp::MoveAndWrite { new_content, .. } => new_content.len() as u64,
                ResolvedPatchOp::Delete { .. } => 0,
            })
            .sum();
        crate::snapshots::check_free_disk_space(
            Path::new(&prepared.primary_workspace),
            total_write_bytes.saturating_add(4096),
        )?;
    }

    // Transaction Stage 1: TOCTOU pre-execution conflict check against hashes captured at prepare_patch.
    for (path, expected_sha) in &prepared.expected_before_hashes {
        let current_sha = match std::fs::symlink_metadata(path) {
            Ok(meta) if crate::security::is_windows_reparse_junction_or_symlink(&meta) => {
                return Err(anyhow::anyhow!(
                    "Transacao abortada: symlink/junction inesperado no destino '{}'",
                    path.display()
                ));
            }
            Ok(meta) if meta.is_file() => {
                let b = std::fs::read(path)?;
                Some(crate::snapshots::sha256_hex(&b))
            }
            _ => None,
        };
        if &current_sha != expected_sha {
            return Err(anyhow::anyhow!(
                "Conflito de transacao (TOCTOU): '{}' foi modificado externamente entre a preparacao e a aplicacao do patch. Releia o arquivo e gere o patch novamente.",
                path.display()
            ));
        }
    }

    let mut summary_lines = Vec::new();
    let mut undo_stack: Vec<PatchUndoOp> = Vec::new();
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    let mut final_expected: HashMap<String, (PathBuf, Option<String>)> = HashMap::new();

    let record_undo = |p: &Path, undo: &mut Vec<PatchUndoOp>| {
        if let Ok(meta) = std::fs::symlink_metadata(p) {
            if meta.is_file() {
                undo.push(PatchUndoOp::RestorePath {
                    path: p.to_path_buf(),
                    prev_bytes: std::fs::read(p).ok(),
                });
                return;
            }
        }
        undo.push(PatchUndoOp::RestorePath {
            path: p.to_path_buf(),
            prev_bytes: None,
        });
    };

    let res: anyhow::Result<()> = (|| {
        for op in prepared.ops {
            match op {
                ResolvedPatchOp::Write {
                    target,
                    new_content,
                    kind,
                } => {
                    record_undo(&target, &mut undo_stack);
                    if let Some(parent) = target.parent() {
                        ensure_parent_dirs_tracked(parent, &mut created_dirs)?;
                    }
                    let bytes = new_content.as_bytes();
                    crate::snapshots::write_atomic_with_retry(&target, bytes)?;
                    let sha = crate::snapshots::sha256_hex(bytes);
                    final_expected.insert(patch_path_key(&target), (target.clone(), Some(sha)));
                    summary_lines.push(format!("{kind} {}", target.display()));
                }
                ResolvedPatchOp::MoveAndWrite {
                    from,
                    to,
                    new_content,
                } => {
                    #[cfg(windows)]
                    let is_case_only_rename = from != to
                        && from
                            .to_string_lossy()
                            .eq_ignore_ascii_case(&to.to_string_lossy());
                    #[cfg(not(windows))]
                    let is_case_only_rename = false;

                    let bytes = new_content.as_bytes();
                    if is_case_only_rename {
                        let orig_bytes = std::fs::read(&from)?;
                        let seq = PATCH_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let tmp = to.with_file_name(format!(
                            ".gpt_rename_tmp_{}_{}",
                            std::process::id(),
                            seq
                        ));
                        crate::snapshots::rename_with_retry(&from, &tmp)?;
                        if let Err(e) = crate::snapshots::write_atomic_with_retry(&tmp, bytes)
                            .and_then(|_| crate::snapshots::rename_with_retry(&tmp, &to).map_err(Into::into))
                        {
                            if let Err(rev_err) = crate::snapshots::write_atomic_with_retry(&tmp, &orig_bytes)
                                .and_then(|_| crate::snapshots::rename_with_retry(&tmp, &from).map_err(Into::into))
                            {
                                return Err(anyhow::anyhow!(
                                    "{e:#}; ROLLBACK_INCOMPLETE ao restaurar '{}': {rev_err:#}",
                                    from.display()
                                ));
                            }
                            return Err(e);
                        }
                        undo_stack.push(PatchUndoOp::RevertCaseRename {
                            original_from: from.clone(),
                            current_to: to.clone(),
                            prev_bytes: orig_bytes,
                        });
                    } else {
                        record_undo(&from, &mut undo_stack);
                        if from != to {
                            record_undo(&to, &mut undo_stack);
                        }
                        if let Some(parent) = to.parent() {
                            ensure_parent_dirs_tracked(parent, &mut created_dirs)?;
                        }
                        crate::snapshots::write_atomic_with_retry(&to, bytes)?;
                        if from != to && std::fs::symlink_metadata(&from).is_ok() {
                            crate::snapshots::remove_file_with_retry(&from)?;
                        }
                        if patch_path_key(&from) != patch_path_key(&to) {
                            final_expected.insert(patch_path_key(&from), (from.clone(), None));
                        }
                    }
                    let sha = crate::snapshots::sha256_hex(bytes);
                    final_expected.insert(patch_path_key(&to), (to.clone(), Some(sha)));
                    summary_lines.push(format!("R {} -> {}", from.display(), to.display()));
                }
                ResolvedPatchOp::Delete { target } => {
                    record_undo(&target, &mut undo_stack);
                    if std::fs::symlink_metadata(&target).is_ok() {
                        crate::snapshots::remove_file_with_retry(&target)?;
                    }
                    final_expected.insert(patch_path_key(&target), (target.clone(), None));
                    summary_lines.push(format!("D {}", target.display()));
                }
            }
        }

        // Transaction Stage 2: Post-write SHA-256 integrity verification
        for (_k, (path, expected_sha)) in &final_expected {
            let actual_sha = match std::fs::symlink_metadata(path) {
                Ok(meta) if meta.is_file() => {
                    let b = std::fs::read(path)?;
                    Some(crate::snapshots::sha256_hex(&b))
                }
                _ => None,
            };
            if &actual_sha != expected_sha {
                return Err(anyhow::anyhow!(
                    "Falha de integridade pos-escrita na transacao para '{}': estado em disco diverge do esperado.",
                    path.display()
                ));
            }
        }
        Ok(())
    })();

    if let Err(err) = res {
        let mut rollback_errors = Vec::new();
        for op in undo_stack.into_iter().rev() {
            match op {
                PatchUndoOp::RestorePath { path, prev_bytes } => match prev_bytes {
                    Some(bytes) => {
                        if let Err(e) = crate::snapshots::write_atomic_with_retry(&path, &bytes) {
                            rollback_errors.push(format!("{}: {e:#}", path.display()));
                        }
                    }
                    None => {
                        if let Err(e) = crate::snapshots::remove_file_with_retry(&path) {
                            rollback_errors.push(format!("{}: {e:#}", path.display()));
                        }
                    }
                },
                PatchUndoOp::RevertCaseRename {
                    original_from,
                    current_to,
                    prev_bytes,
                } => {
                    let seq = PATCH_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let tmp = original_from.with_file_name(format!(
                        ".gpt_rename_undo_{}_{}",
                        std::process::id(),
                        seq
                    ));
                    if let Err(e) = crate::snapshots::rename_with_retry(&current_to, &tmp)
                        .map_err(anyhow::Error::from)
                        .and_then(|_| crate::snapshots::write_atomic_with_retry(&tmp, &prev_bytes))
                        .and_then(|_| {
                            crate::snapshots::rename_with_retry(&tmp, &original_from)
                                .map_err(anyhow::Error::from)
                        })
                    {
                        rollback_errors.push(format!("{}: {e:#}", original_from.display()));
                    }
                }
            }
        }
        for dir in created_dirs.into_iter().rev() {
            let _ = std::fs::remove_dir(dir);
        }
        if !rollback_errors.is_empty() {
            return Err(anyhow::anyhow!(
                "{err:#}\nROLLBACK_INCOMPLETE: {}",
                rollback_errors.join("; ")
            ));
        }
        return Err(err);
    }

    Ok(format!(
        "Patch aplicado com sucesso:\n{}",
        summary_lines.join("\n")
    ))
}

fn apply_hunks(old_text: &str, hunks: &[PatchHunk], file_label: &str) -> anyhow::Result<String> {
    let had_trailing_nl = old_text.ends_with('\n');
    let mut lines: Vec<String> = old_text.lines().map(ToString::to_string).collect();
    let mut search_cursor = 0usize;

    for (idx, hunk) in hunks.iter().enumerate() {
        let mut expected: Vec<String> = Vec::new();
        let mut replacement: Vec<String> = Vec::new();
        for l in &hunk.lines {
            match l {
                HunkLine::Context(s) => {
                    expected.push(s.clone());
                    replacement.push(s.clone());
                }
                HunkLine::Remove(s) => expected.push(s.clone()),
                HunkLine::Add(s) => replacement.push(s.clone()),
            }
        }

        if expected.is_empty() {
            // Pure addition at cursor or end
            let pos = search_cursor.min(lines.len());
            lines.splice(pos..pos, replacement.iter().cloned());
            search_cursor = pos + replacement.len();
            continue;
        }

        // Optional context hint narrows start position when available
        let hint_start = hunk
            .context_header
            .as_deref()
            .and_then(|hdr| {
                lines[search_cursor..]
                    .iter()
                    .position(|l| l.contains(hdr))
                    .map(|rel| search_cursor + rel)
            })
            .unwrap_or(search_cursor);

        let match_pos = find_subslice(&lines, &expected, hint_start)
            .or_else(|| find_subslice(&lines, &expected, search_cursor))
            .or_else(|| find_subslice(&lines, &expected, 0))
            .or_else(|| find_subslice_trimmed(&lines, &expected, hint_start))
            .or_else(|| find_subslice_trimmed(&lines, &expected, search_cursor))
            .or_else(|| find_subslice_trimmed(&lines, &expected, 0))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Hunk #{} nao corresponde ao arquivo '{}'. Releia o trecho com read_file e tente novamente.",
                    idx + 1,
                    file_label
                )
            })?;

        lines.splice(match_pos..match_pos + expected.len(), replacement.iter().cloned());
        search_cursor = match_pos + replacement.len();
    }

    let mut result = lines.join("\n");
    if had_trailing_nl && !result.is_empty() {
        result.push('\n');
    }
    Ok(result)
}

fn find_subslice(haystack: &[String], needle: &[String], start: usize) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() || start > haystack.len() - needle.len() {
        return None;
    }
    (start..=haystack.len() - needle.len()).find(|&i| haystack[i..i + needle.len()] == *needle)
}

fn find_subslice_trimmed(haystack: &[String], needle: &[String], start: usize) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() || start > haystack.len() - needle.len() {
        return None;
    }
    (start..=haystack.len() - needle.len()).find(|&i| {
        haystack[i..i + needle.len()]
            .iter()
            .zip(needle.iter())
            .all(|(a, b)| a.trim_end() == b.trim_end())
    })
}

fn relative_patch_label(target: &std::path::Path, ws_path: &str) -> String {
    let ws = clean_canonical_path(std::path::Path::new(ws_path))
        .unwrap_or_else(|_| std::path::PathBuf::from(ws_path));
    if let Ok(rel) = target.strip_prefix(&ws) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    #[cfg(windows)]
    {
        let t_norm = target.to_string_lossy().replace('\\', "/");
        let w_norm = ws.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_string();
        if t_norm.len() > w_norm.len()
            && t_norm[..w_norm.len()].eq_ignore_ascii_case(&w_norm)
            && t_norm.as_bytes().get(w_norm.len()) == Some(&b'/')
        {
            return t_norm[w_norm.len() + 1..].to_string();
        }
    }
    target.display().to_string().replace('\\', "/")
}

fn format_diff(label: &str, old: &str, new: &str) -> String {
    let old_header = if old.is_empty() {
        "/dev/null".to_string()
    } else {
        format!("a/{label}")
    };
    let new_header = if new.is_empty() {
        "/dev/null".to_string()
    } else {
        format!("b/{label}")
    };
    TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header(&old_header, &new_header)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::clean_canonical_path;
    use std::sync::atomic::{AtomicU64, Ordering};

    static PATCH_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new() -> Self {
            let n = PATCH_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "gpt_code_patch_{}_{n}",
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

    #[test]
    fn parse_rejects_missing_markers_and_empty_patch() {
        assert!(parse_apply_patch("no markers").is_err());
        assert!(parse_apply_patch("*** Begin Patch\n*** End Patch").is_err());
    }

    #[test]
    fn prepare_and_execute_add_update_move_and_delete() {
        let dir = TempDirGuard::new();
        let ws_path = dir.0.join("repo");
        let outside = dir.0.join("outside.txt");
        std::fs::create_dir_all(&ws_path).unwrap();
        std::fs::write(ws_path.join("edit.txt"), "alpha\nbeta\ngamma\n").unwrap();
        std::fs::write(ws_path.join("old.txt"), "remove me\n").unwrap();
        std::fs::write(&outside, "untouchable").unwrap();

        let workspaces = vec![WorkspaceFolder {
            id: 1,
            path: clean_canonical_path(&ws_path).unwrap().to_string_lossy().to_string(),
            name: "repo".into(),
            enabled: true,
            is_active: true,
            created_at: "2026-01-01T00:00:00Z".into(),
        }];

        let patch_text = "\
*** Begin Patch
*** Add File: created/hello.txt
+line 1
+line 2
*** Update File: edit.txt
*** Move to: renamed.txt
@@ alpha
 alpha
-beta
+BETA
 gamma
*** Delete File: old.txt
*** End Patch";

        let prepared = prepare_patch(&workspaces, patch_text).unwrap();
        assert!(prepared.has_deletions);
        assert!(prepared.unified_preview.contains("+BETA"));

        let out = execute_prepared_patch(prepared).unwrap();
        assert!(out.contains("Patch aplicado com sucesso"));
        assert_eq!(
            std::fs::read_to_string(ws_path.join("created/hello.txt")).unwrap(),
            "line 1\nline 2\n"
        );
        assert!(!ws_path.join("edit.txt").exists());
        assert_eq!(
            std::fs::read_to_string(ws_path.join("renamed.txt")).unwrap(),
            "alpha\nBETA\ngamma\n"
        );
        assert!(!ws_path.join("old.txt").exists());

        let escape_patch = "\
*** Begin Patch
*** Update File: ../outside.txt
@@
-untouchable
+hacked
*** End Patch";
        assert!(prepare_patch(&workspaces, escape_patch).is_err());
    }

    #[test]
    fn capture_patch_backups_records_pre_patch_state_for_all_ops() {
        let dir = TempDirGuard::new();
        let ws_path = dir.0.join("repo");
        std::fs::create_dir_all(&ws_path).unwrap();
        std::fs::write(ws_path.join("edit.txt"), "before\n").unwrap();
        std::fs::write(ws_path.join("gone.txt"), "bye\n").unwrap();

        let workspaces = vec![WorkspaceFolder {
            id: 1,
            path: clean_canonical_path(&ws_path).unwrap().to_string_lossy().to_string(),
            name: "repo".into(),
            enabled: true,
            is_active: true,
            created_at: "2026-01-01T00:00:00Z".into(),
        }];

        let patch_text = "\
*** Begin Patch
*** Add File: created.txt
+hello
*** Update File: edit.txt
*** Move to: moved.txt
@@
-before
+after
*** Delete File: gone.txt
*** End Patch";

        let prepared = prepare_patch(&workspaces, patch_text).unwrap();
        let backups = capture_patch_backups(&prepared).unwrap();
        assert_eq!(backups.len(), 4);

        let find = |name: &str| {
            backups
                .iter()
                .find(|(p, _, _)| p.ends_with(name))
                .expect(name)
        };
        assert!(!find("created.txt").1);
        assert!(find("created.txt").2.is_none());

        assert!(find("edit.txt").1);
        assert_eq!(find("edit.txt").2.as_deref(), Some(b"before\n".as_slice()));

        assert!(!find("moved.txt").1);
        assert!(find("moved.txt").2.is_none());

        assert!(find("gone.txt").1);
        assert_eq!(find("gone.txt").2.as_deref(), Some(b"bye\n".as_slice()));
    }

    #[test]
    fn end_of_file_marker_and_case_only_rename_work_safely() {
        let dir = TempDirGuard::new();
        let ws_path = dir.0.join("repo");
        std::fs::create_dir_all(&ws_path).unwrap();
        std::fs::write(ws_path.join("Foo.txt"), "hello").unwrap();

        let workspaces = vec![WorkspaceFolder {
            id: 1,
            path: clean_canonical_path(&ws_path)
                .unwrap()
                .to_string_lossy()
                .to_string(),
            name: "repo".into(),
            enabled: true,
            is_active: true,
            created_at: "2026-01-01T00:00:00Z".into(),
        }];

        let patch_text = "\
*** Begin Patch
*** Update File: Foo.txt
*** Move to: foo.txt
@@
-hello
+world
*** End of File
*** End Patch";

        let prepared = prepare_patch(&workspaces, patch_text).unwrap();
        execute_prepared_patch(prepared).unwrap();

        assert_eq!(std::fs::read_to_string(ws_path.join("foo.txt")).unwrap(), "world");
        let names: Vec<String> = std::fs::read_dir(&ws_path)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["foo.txt"]);
    }

    #[test]
    fn transaction_aborts_on_toctou_external_edit_without_partial_writes() {
        let dir = TempDirGuard::new();
        let ws_path = dir.0.join("repo");
        std::fs::create_dir_all(&ws_path).unwrap();
        std::fs::write(ws_path.join("a.txt"), "original_a\n").unwrap();
        std::fs::write(ws_path.join("b.txt"), "original_b\n").unwrap();

        let workspaces = vec![WorkspaceFolder {
            id: 1,
            path: clean_canonical_path(&ws_path).unwrap().to_string_lossy().to_string(),
            name: "repo".into(),
            enabled: true,
            is_active: true,
            created_at: "2026-01-01T00:00:00Z".into(),
        }];

        let patch_text = "\
*** Begin Patch
*** Update File: a.txt
@@
-original_a
+new_a
*** Update File: b.txt
@@
-original_b
+new_b
*** End Patch";

        let prepared = prepare_patch(&workspaces, patch_text).unwrap();
        // Simulate external concurrent edit to b.txt after prepare_patch
        std::fs::write(ws_path.join("b.txt"), "user_changed_b\n").unwrap();

        let err = execute_prepared_patch(prepared).unwrap_err();
        assert!(err.to_string().contains("TOCTOU"));
        // Verify zero partial mutation: a.txt is untouched and b.txt preserves user edit!
        assert_eq!(std::fs::read_to_string(ws_path.join("a.txt")).unwrap(), "original_a\n");
        assert_eq!(std::fs::read_to_string(ws_path.join("b.txt")).unwrap(), "user_changed_b\n");
    }

    #[cfg(windows)]
    #[test]
    fn mid_patch_failure_rolls_back_first_file_and_cleans_created_dirs() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = TempDirGuard::new();
        let ws_path = dir.0.join("repo");
        std::fs::create_dir_all(&ws_path).unwrap();
        std::fs::write(ws_path.join("a.txt"), "before_a\n").unwrap();
        std::fs::write(ws_path.join("b.txt"), "before_b\n").unwrap();

        let workspaces = vec![WorkspaceFolder {
            id: 1,
            path: clean_canonical_path(&ws_path).unwrap().to_string_lossy().to_string(),
            name: "repo".into(),
            enabled: true,
            is_active: true,
            created_at: "2026-01-01T00:00:00Z".into(),
        }];

        let patch_text = "\
*** Begin Patch
*** Update File: a.txt
@@
-before_a
+after_a
*** Add File: nested/sub/new.txt
+brand_new
*** Update File: b.txt
@@
-before_b
+after_b
*** End Patch";

        let prepared = prepare_patch(&workspaces, patch_text).unwrap();

        // Lock b.txt with FILE_SHARE_READ (1): prepare & Stage 1 SHA-256 reads succeed,
        // so op 1 + op 2 actually mutate disk BEFORE op 3 hits MoveFileExW FILE_LOCKED mid-patch!
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(ws_path.join("b.txt"))
            .unwrap();

        let err = execute_prepared_patch(prepared).unwrap_err();
        assert!(err.to_string().contains("FILE_LOCKED"), "unexpected error: {err}");
        // Verify full rollback of earlier ops + directory cleanup!
        assert_eq!(std::fs::read_to_string(ws_path.join("a.txt")).unwrap(), "before_a\n");
        assert!(!ws_path.join("nested").exists());
        drop(_lock);
        assert_eq!(std::fs::read_to_string(ws_path.join("b.txt")).unwrap(), "before_b\n");
    }

    #[cfg(windows)]
    #[test]
    fn case_only_rename_rollback_preserves_original_casing() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = TempDirGuard::new();
        let ws_path = dir.0.join("repo");
        std::fs::create_dir_all(&ws_path).unwrap();
        std::fs::write(ws_path.join("Foo.txt"), "orig_foo\n").unwrap();
        std::fs::write(ws_path.join("locked.txt"), "orig_locked\n").unwrap();

        let workspaces = vec![WorkspaceFolder {
            id: 1,
            path: clean_canonical_path(&ws_path).unwrap().to_string_lossy().to_string(),
            name: "repo".into(),
            enabled: true,
            is_active: true,
            created_at: "2026-01-01T00:00:00Z".into(),
        }];

        let patch_text = "\
*** Begin Patch
*** Update File: Foo.txt
*** Move to: foo.txt
@@
-orig_foo
+renamed_foo
*** Update File: locked.txt
@@
-orig_locked
+after_locked
*** End Patch";

        let prepared = prepare_patch(&workspaces, patch_text).unwrap();
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(ws_path.join("locked.txt"))
            .unwrap();

        let err = execute_prepared_patch(prepared).unwrap_err();
        assert!(err.to_string().contains("FILE_LOCKED"), "unexpected error: {err}");
        assert_eq!(std::fs::read_to_string(ws_path.join("Foo.txt")).unwrap(), "orig_foo\n");
        let names: Vec<String> = std::fs::read_dir(&ws_path)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(names.contains(&"Foo.txt".to_string()), "names were: {names:?}");
        assert!(!names.contains(&"foo.txt".to_string()), "names were: {names:?}");
    }

    #[test]
    fn check_free_disk_space_allows_small_writes_and_rejects_impossible_requirement() {
        let dir = TempDirGuard::new();
        crate::snapshots::check_free_disk_space(&dir.0, 4096).unwrap();
        let err = crate::snapshots::check_free_disk_space(&dir.0, u64::MAX / 2).unwrap_err();
        assert!(err.to_string().contains("DISK_SPACE_LOW"));
    }
}
