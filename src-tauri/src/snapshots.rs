use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use similar::TextDiff;

use crate::db::{Database, normalize_workspace_key};
use crate::models::WorkspaceFolder;
use crate::security::{
    clean_canonical_path, is_windows_reparse_junction_or_symlink, resolve_in_workspaces,
};

pub const DEFAULT_MAX_SNAPSHOTS: usize = 150;
pub const DEFAULT_MAX_SNAPSHOT_BYTES: u64 = 100 * 1024 * 1024; // 100 MiB
const MAX_SNAPSHOT_FILE_BYTES: u64 = 16 * 1024 * 1024; // 16 MiB per file blob cap
const MIN_SAFETY_DISK_HEADROOM_BYTES: u64 = 16 * 1024 * 1024; // 16 MiB safety margin

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
static SNAP_SEQ: AtomicU64 = AtomicU64::new(1);
static TX_SEQ: AtomicU64 = AtomicU64::new(1);

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Streaming FIPS 180-4 SHA-256 hasher (O(1) memory).
pub struct Sha256Hasher {
    state: [u32; 8],
    block: [u8; 64],
    block_len: usize,
    total_len: u64,
}

impl Sha256Hasher {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            block: [0u8; 64],
            block_len: 0,
            total_len: 0,
        }
    }

    fn compress(state: &mut [u32; 8], chunk: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(hh);
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.block_len > 0 {
            let need = 64 - self.block_len;
            let take = need.min(data.len());
            self.block[self.block_len..self.block_len + take].copy_from_slice(&data[..take]);
            self.block_len += take;
            data = &data[take..];
            if self.block_len == 64 {
                let blk = self.block;
                Self::compress(&mut self.state, &blk);
                self.block_len = 0;
            }
        }
        while data.len() >= 64 {
            let blk: [u8; 64] = data[..64].try_into().expect("64 bytes");
            Self::compress(&mut self.state, &blk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.block[..data.len()].copy_from_slice(data);
            self.block_len = data.len();
        }
    }

    pub fn finalize(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.block[self.block_len] = 0x80;
        self.block_len += 1;
        if self.block_len > 56 {
            self.block[self.block_len..64].fill(0);
            let blk = self.block;
            Self::compress(&mut self.state, &blk);
            self.block_len = 0;
        }
        self.block[self.block_len..56].fill(0);
        self.block[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let blk = self.block;
        Self::compress(&mut self.state, &blk);

        let mut out = String::with_capacity(64);
        for word in self.state {
            out.push_str(&format!("{word:08x}"));
        }
        out
    }
}

/// Pure-Rust FIPS 180-4 SHA-256 returning lowercase 64-char hex.
pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256Hasher::new();
    hasher.update(data);
    hasher.finalize()
}

pub fn hash_file_if_exists(path: &Path) -> anyhow::Result<Option<String>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if is_windows_reparse_junction_or_symlink(&meta) => Err(anyhow::anyhow!(
            "Symlink/junction nao permitido no destino: {}",
            path.display()
        )),
        Ok(meta) if meta.is_file() => {
            let mut f = crate::fs_tools::open_file_with_retry(path)?;
            let mut hasher = Sha256Hasher::new();
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            Ok(Some(hasher.finalize()))
        }
        Ok(_) => Err(anyhow::anyhow!("Caminho e um diretorio: {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn check_free_disk_space(dir: &Path, required_bytes: u64) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

        let mut probe = dir;
        while !probe.exists() {
            match probe.parent() {
                Some(p) => probe = p,
                None => break,
            }
        }
        if !probe.exists() {
            return Ok(());
        }
        let wide: Vec<u16> = probe
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut free_bytes_available: u64 = 0;
        let mut total_bytes: u64 = 0;
        let mut total_free: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free_bytes_available,
                &mut total_bytes,
                &mut total_free,
            )
        };
        if ok != 0 {
            let needed = required_bytes
                .saturating_mul(2)
                .saturating_add(MIN_SAFETY_DISK_HEADROOM_BYTES);
            if free_bytes_available < needed {
                return Err(anyhow::anyhow!(
                    "DISK_SPACE_LOW: espaco livre insuficiente em '{}' ({} bytes livres, minimo seguro {} bytes).",
                    probe.display(),
                    free_bytes_available,
                    needed
                ));
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (dir, required_bytes);
    }
    Ok(())
}

fn is_transient_windows_fs_error(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(windows)]
    {
        if let Some(code) = err.raw_os_error() {
            // ERROR_ACCESS_DENIED (5), ERROR_SHARING_VIOLATION (32), ERROR_LOCK_VIOLATION (33)
            return matches!(code, 5 | 32 | 33);
        }
    }
    false
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let delays_ms = [0u64, 25, 60, 120, 250, 500];
    let mut last_err = None;
    for delay in delays_ms {
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        #[cfg(windows)]
        let res = {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::{
                MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
            };
            let src_w: Vec<u16> = from.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
            let dst_w: Vec<u16> = to.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
            let ok = unsafe {
                MoveFileExW(
                    src_w.as_ptr(),
                    dst_w.as_ptr(),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            };
            if ok != 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        };
        #[cfg(not(windows))]
        let res = std::fs::rename(from, to);

        match res {
            Ok(()) => return Ok(()),
            Err(e) => {
                let transient = is_transient_windows_fs_error(&e);
                last_err = Some(e);
                if !transient {
                    break;
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("falha ao renomear arquivo")))
}

/// Strictly atomic sibling-temp write with sync_data and MoveFileExW retries.
/// Never falls back to non-atomic in-place writes so locked files cannot be truncated/corrupted.
pub fn write_atomic_with_retry(target: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(target) {
        if is_windows_reparse_junction_or_symlink(&meta) {
            return Err(anyhow::anyhow!(
                "Escrita bloqueada por symlink/junction no destino: {}",
                target.display()
            ));
        }
    }
    let parent = target
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Destino sem diretorio pai: {}", target.display()))?;
    std::fs::create_dir_all(parent)?;

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = target
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let tmp_path = parent.join(format!(".gptc_tmp_{}_{}_{}", std::process::id(), seq, file_name));
    let mut guard = TempFileGuard::new(tmp_path.clone());

    {
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_data()?;
    }

    match rename_with_retry(&tmp_path, target) {
        Ok(()) => {
            guard.disarm();
            Ok(())
        }
        Err(e) => {
            let tag = if is_transient_windows_fs_error(&e) {
                "FILE_LOCKED"
            } else {
                "ATOMIC_WRITE_FAILED"
            };
            Err(anyhow::anyhow!(
                "{tag}: falha ao gravar '{}' de forma atomica (nenhum dado existente foi truncado): {e}",
                target.display()
            ))
        }
    }
}

pub fn remove_file_with_retry(target: &Path) -> anyhow::Result<()> {
    for delay in [0u64, 25, 60, 120, 250] {
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        match std::fs::remove_file(target) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) if is_transient_windows_fs_error(&e) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    std::fs::remove_file(target).map_err(|e| {
        anyhow::anyhow!(
            "FILE_LOCKED: falha ao remover '{}': {e}",
            target.display()
        )
    })
}

#[derive(Debug, Clone)]
pub struct PreFileState {
    pub file_path: PathBuf,
    pub rel_path: String,
    pub op_kind: String,
    pub existed_before: bool,
    pub before_sha256: Option<String>,
    pub before_bytes: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TxJournalEntry {
    pub file_path: String,
    pub rel_path: String,
    pub op_kind: String,
    pub existed_before: bool,
    pub before_sha256: Option<String>,
    #[serde(skip)]
    pub before_bytes: Option<Vec<u8>>,
    pub expected_after_sha256: Option<String>,
    pub moved_from: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecoveryReport {
    pub recovered_transactions: usize,
    pub rolled_back_files: usize,
    pub untouched_files: usize,
    pub cleaned_temp_files: usize,
    pub conflicts: Vec<String>,
}

pub fn begin_tx_journal(
    db: &Database,
    workspace_path: &str,
    op_kind: &str,
    entries: &[TxJournalEntry],
) -> anyhow::Result<String> {
    let seq = TX_SEQ.fetch_add(1, Ordering::Relaxed);
    let tx_id = format!("tx-{}-{seq:04}", Utc::now().format("%Y%m%d-%H%M%S"));
    let ws_key = normalize_workspace_key(workspace_path);
    let now = Utc::now().to_rfc3339();
    let entries_json = serde_json::to_string(entries)?;

    db.with_conn_mut(|conn| {
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO tx_journal (tx_id, workspace_key, op_kind, status, created_at, updated_at, entries_json)
             VALUES (?1, ?2, ?3, 'applying', ?4, ?4, ?5)",
            params![&tx_id, &ws_key, op_kind, &now, &entries_json],
        )?;
        for e in entries {
            tx.execute(
                "INSERT INTO tx_journal_blobs
                 (tx_id, file_path, existed_before, before_sha256, before_bytes, expected_after_sha256, moved_from)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    &tx_id,
                    &e.file_path,
                    if e.existed_before { 1i64 } else { 0i64 },
                    e.before_sha256.as_deref(),
                    e.before_bytes.as_deref(),
                    e.expected_after_sha256.as_deref(),
                    e.moved_from.as_deref(),
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    })?;
    Ok(tx_id)
}

pub fn finish_tx_journal(db: &Database, tx_id: &str, final_status: &str) -> anyhow::Result<()> {
    let now = Utc::now().to_rfc3339();
    db.with_conn_mut(|conn| {
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE tx_journal SET status = ?1, updated_at = ?2 WHERE tx_id = ?3",
            params![final_status, &now, tx_id],
        )?;
        if matches!(final_status, "committed" | "rolled_back") {
            tx.execute("DELETE FROM tx_journal_blobs WHERE tx_id = ?1", params![tx_id])?;
        }
        tx.commit()?;
        Ok(())
    })
}

fn cleanup_temp_files_in_dir(dir: &Path) -> usize {
    let mut cleaned = 0usize;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    for ent in entries.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        if (name.starts_with(".gptc_tmp_") || name.starts_with(".gpt_rename_tmp_"))
            && ent.file_type().is_ok_and(|ft| ft.is_file())
        {
            if std::fs::remove_file(ent.path()).is_ok() {
                cleaned += 1;
            }
        }
    }
    cleaned
}

/// Recovers any interrupted `applying` transactions after an abrupt process crash.
/// Never overwrites subsequent user edits (files whose disk SHA-256 matches neither before nor expected_after).
pub fn recover_incomplete_transactions(db: &Database) -> anyhow::Result<RecoveryReport> {
    #[allow(clippy::type_complexity)]
    let pending: Vec<(String, Vec<(String, bool, Option<String>, Option<Vec<u8>>, Option<String>)>)> =
        db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT tx_id FROM tx_journal WHERE status = 'applying' ORDER BY created_at ASC",
            )?;
            let ids: Vec<String> = stmt
                .query_map([], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            drop(stmt);

            let mut out = Vec::new();
            for tx_id in ids {
                let mut b_stmt = conn.prepare(
                    "SELECT file_path, existed_before, before_sha256, before_bytes, expected_after_sha256
                     FROM tx_journal_blobs WHERE tx_id = ?1",
                )?;
                let blobs = b_stmt
                    .query_map(params![&tx_id], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)? != 0,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, Option<Vec<u8>>>(3)?,
                            r.get::<_, Option<String>>(4)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                out.push((tx_id, blobs));
            }
            Ok(out)
        })?;

    let mut report = RecoveryReport {
        recovered_transactions: 0,
        rolled_back_files: 0,
        untouched_files: 0,
        cleaned_temp_files: 0,
        conflicts: Vec::new(),
    };
    if pending.is_empty() {
        return Ok(report);
    }

    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    for (tx_id, blobs) in pending {
        let mut tx_conflicts = Vec::new();
        for (file_path, existed_before, before_sha, before_bytes, expected_after_sha) in blobs {
            let p = PathBuf::from(&file_path);
            if let Some(parent) = p.parent() {
                if visited_dirs.insert(parent.to_path_buf()) {
                    report.cleaned_temp_files += cleanup_temp_files_in_dir(parent);
                }
            }
            let disk_sha = hash_file_if_exists(&p).ok().flatten();
            let matches_before = match (existed_before, &before_sha, &disk_sha) {
                (false, _, None) => true,
                (true, Some(b_sha), Some(d_sha)) => b_sha == d_sha,
                _ => false,
            };
            if matches_before {
                report.untouched_files += 1;
                continue;
            }

            let matches_expected_after = match (&expected_after_sha, &disk_sha) {
                (Some(exp), Some(d_sha)) => exp == d_sha,
                (None, None) => true,
                _ => false,
            };
            if !matches_expected_after {
                let msg = format!(
                    "Conflito na recuperacao de '{tx_id}' em '{}': alterado externamente apos crash (nao sobrescrito).",
                    p.display()
                );
                tx_conflicts.push(msg.clone());
                report.conflicts.push(msg);
                continue;
            }

            if existed_before {
                if let Some(bytes) = before_bytes {
                    if let Some(b_sha) = &before_sha {
                        if sha256_hex(&bytes) != *b_sha {
                            let msg = format!("Blob corrompido no journal '{tx_id}' para '{}'.", p.display());
                            tx_conflicts.push(msg.clone());
                            report.conflicts.push(msg);
                            continue;
                        }
                    }
                    if write_atomic_with_retry(&p, &bytes).is_ok() {
                        report.rolled_back_files += 1;
                    } else {
                        let msg = format!("Falha ao restaurar '{}' no journal '{tx_id}'.", p.display());
                        tx_conflicts.push(msg.clone());
                        report.conflicts.push(msg);
                    }
                }
            } else if remove_file_with_retry(&p).is_ok() {
                report.rolled_back_files += 1;
            }
        }
        let status = if tx_conflicts.is_empty() {
            "rolled_back"
        } else {
            "needs_manual_resolution"
        };
        let _ = finish_tx_journal(db, &tx_id, status);
        report.recovered_transactions += 1;
    }

    Ok(report)
}

#[derive(Debug, Clone, Serialize)]
pub struct SnapshotSummary {
    pub id: String,
    pub created_at: String,
    pub workspace_path: String,
    pub tool_name: String,
    pub summary: String,
    pub file_count: usize,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SnapshotFileEntry {
    pub file_path: String,
    pub rel_path: String,
    pub op_kind: String,
    pub existed_before: bool,
    pub before_sha256: Option<String>,
    pub before_size: usize,
    pub existed_after: bool,
    pub after_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SnapshotDetail {
    pub snapshot: SnapshotSummary,
    pub files: Vec<SnapshotFileEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SnapshotQuota {
    pub max_snapshots: usize,
    pub max_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SnapshotStorageStats {
    pub snapshot_count: usize,
    pub file_entries: usize,
    pub total_bytes: u64,
    pub quota: SnapshotQuota,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreConflict {
    pub rel_path: String,
    pub file_path: String,
    pub expected_after_sha256: Option<String>,
    pub current_disk_sha256: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreOutcome {
    pub snapshot_id: String,
    pub backup_snapshot_id: Option<String>,
    pub restored_files: Vec<String>,
    pub removed_files: Vec<String>,
    pub forced: bool,
}

pub fn get_snapshot_quota(db: &Database) -> SnapshotQuota {
    let max_snapshots = db
        .get_setting("snapshot_max_count")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<usize>().ok())
        .map(|n| n.clamp(5, 2000))
        .unwrap_or(DEFAULT_MAX_SNAPSHOTS);
    let max_bytes = db
        .get_setting("snapshot_max_bytes")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<u64>().ok())
        .map(|n| n.clamp(1024 * 1024, 2 * 1024 * 1024 * 1024))
        .unwrap_or(DEFAULT_MAX_SNAPSHOT_BYTES);
    SnapshotQuota {
        max_snapshots,
        max_bytes,
    }
}

pub fn set_snapshot_quota(
    db: &Database,
    max_snapshots: Option<usize>,
    max_bytes: Option<u64>,
) -> anyhow::Result<SnapshotQuota> {
    if let Some(cnt) = max_snapshots {
        let clamped = cnt.clamp(5, 2000);
        db.set_setting("snapshot_max_count", &clamped.to_string())?;
    }
    if let Some(bytes) = max_bytes {
        let clamped = bytes.clamp(1024 * 1024, 2 * 1024 * 1024 * 1024);
        db.set_setting("snapshot_max_bytes", &clamped.to_string())?;
    }
    Ok(get_snapshot_quota(db))
}

pub fn snapshot_storage_stats(db: &Database) -> anyhow::Result<SnapshotStorageStats> {
    let quota = get_snapshot_quota(db);
    db.with_conn(|conn| {
        let (snapshot_count, total_bytes): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(total_bytes), 0) FROM file_snapshots",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let file_entries: i64 = conn.query_row(
            "SELECT COUNT(*) FROM snapshot_files",
            [],
            |r| r.get(0),
        )?;
        Ok(SnapshotStorageStats {
            snapshot_count: snapshot_count.max(0) as usize,
            file_entries: file_entries.max(0) as usize,
            total_bytes: total_bytes.max(0) as u64,
            quota,
        })
    })
}

fn normalize_file_key(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    {
        raw.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw
    }
}

fn relative_display(target: &Path, workspace_path: &str) -> String {
    let ws = clean_canonical_path(Path::new(workspace_path))
        .unwrap_or_else(|_| PathBuf::from(workspace_path));
    if let Ok(rel) = target.strip_prefix(&ws) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    #[cfg(windows)]
    {
        let t_norm = target.to_string_lossy().replace('\\', "/");
        let w_norm = ws
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string();
        if t_norm.len() > w_norm.len()
            && t_norm[..w_norm.len()].eq_ignore_ascii_case(&w_norm)
            && t_norm.as_bytes().get(w_norm.len()) == Some(&b'/')
        {
            return t_norm[w_norm.len() + 1..].to_string();
        }
    }
    target.to_string_lossy().replace('\\', "/")
}

pub fn capture_pre_states(
    entries: &[(PathBuf, &'static str)],
    workspace_path: &str,
) -> anyhow::Result<Vec<PreFileState>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (path, op_kind) in entries {
        let key = normalize_file_key(path);
        if !seen.insert(key) {
            continue;
        }
        let rel_path = relative_display(path, workspace_path);
        match std::fs::symlink_metadata(path) {
            Ok(meta) if is_windows_reparse_junction_or_symlink(&meta) => {
                return Err(anyhow::anyhow!(
                    "Captura de snapshot bloqueada por symlink/junction: {}",
                    path.display()
                ));
            }
            Ok(meta) if meta.is_file() => {
                if meta.len() > MAX_SNAPSHOT_FILE_BYTES {
                    let sha = hash_file_if_exists(path)?;
                    out.push(PreFileState {
                        file_path: path.clone(),
                        rel_path,
                        op_kind: (*op_kind).to_string(),
                        existed_before: true,
                        before_sha256: sha,
                        before_bytes: None,
                    });
                } else {
                    let bytes = std::fs::read(path)?;
                    let sha = sha256_hex(&bytes);
                    out.push(PreFileState {
                        file_path: path.clone(),
                        rel_path,
                        op_kind: (*op_kind).to_string(),
                        existed_before: true,
                        before_sha256: Some(sha),
                        before_bytes: Some(bytes),
                    });
                }
            }
            _ => {
                out.push(PreFileState {
                    file_path: path.clone(),
                    rel_path,
                    op_kind: (*op_kind).to_string(),
                    existed_before: false,
                    before_sha256: None,
                    before_bytes: None,
                });
            }
        }
    }
    Ok(out)
}

fn generate_snapshot_id() -> String {
    let seq = SNAP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut rnd = [0u8; 3];
    let _ = getrandom::fill(&mut rnd);
    let hex_rnd = format!("{:02x}{:02x}{:02x}", rnd[0], rnd[1], rnd[2]);
    format!(
        "snap-{}-{seq:03}-{hex_rnd}",
        Utc::now().format("%Y%m%d-%H%M%S")
    )
}

/// Persists a completed mutation snapshot (recording both before and after SHA-256 hashes)
/// and enforces configurable storage quotas.
pub fn finalize_snapshot(
    db: &Database,
    workspace_path: &str,
    tool_name: &str,
    summary: &str,
    pre_states: &[PreFileState],
) -> anyhow::Result<SnapshotSummary> {
    if pre_states.is_empty() {
        return Err(anyhow::anyhow!("Nenhum arquivo para registrar no snapshot."));
    }
    let id = generate_snapshot_id();
    let created_at = Utc::now().to_rfc3339();
    let ws_key = normalize_workspace_key(workspace_path);

    let mut total_bytes: u64 = 0;
    let mut rows = Vec::with_capacity(pre_states.len());
    for pre in pre_states {
        if let Some(b) = &pre.before_bytes {
            total_bytes = total_bytes.saturating_add(b.len() as u64);
        }
        let after_sha256 = hash_file_if_exists(&pre.file_path).ok().flatten();
        let existed_after = after_sha256.is_some();
        rows.push((
            pre.file_path.to_string_lossy().to_string(),
            normalize_file_key(&pre.file_path),
            pre.rel_path.clone(),
            pre.op_kind.clone(),
            pre.existed_before,
            pre.before_sha256.clone(),
            pre.before_bytes.clone(),
            existed_after,
            after_sha256,
        ));
    }

    let file_count = rows.len();
    db.with_conn_mut(|conn| {
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO file_snapshots (id, created_at, workspace_path, workspace_key, tool_name, summary, file_count, total_bytes)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                &id,
                &created_at,
                workspace_path,
                &ws_key,
                tool_name,
                summary,
                file_count as i64,
                total_bytes as i64,
            ],
        )?;
        for (
            file_path,
            file_key,
            rel_path,
            op_kind,
            existed_before,
            before_sha256,
            before_bytes,
            existed_after,
            after_sha256,
        ) in &rows
        {
            tx.execute(
                "INSERT INTO snapshot_files
                 (snapshot_id, file_path, file_key, rel_path, op_kind, existed_before, before_sha256, before_bytes, existed_after, after_sha256)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    &id,
                    file_path,
                    file_key,
                    rel_path,
                    op_kind,
                    if *existed_before { 1i64 } else { 0i64 },
                    before_sha256.as_deref(),
                    before_bytes.as_deref(),
                    if *existed_after { 1i64 } else { 0i64 },
                    after_sha256.as_deref(),
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    })?;

    let _ = enforce_snapshot_quota(db);

    Ok(SnapshotSummary {
        id,
        created_at,
        workspace_path: workspace_path.to_string(),
        tool_name: tool_name.to_string(),
        summary: summary.to_string(),
        file_count,
        total_bytes,
    })
}

pub fn enforce_snapshot_quota(db: &Database) -> anyhow::Result<usize> {
    let quota = get_snapshot_quota(db);
    db.with_conn_mut(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, total_bytes FROM file_snapshots ORDER BY created_at DESC, rowid DESC",
        )?;
        let items: Vec<(String, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);

        let mut kept_bytes: u64 = 0;
        let mut to_delete = Vec::new();
        for (idx, (id, sz)) in items.into_iter().enumerate() {
            let sz_u = sz.max(0) as u64;
            if idx == 0 {
                kept_bytes = kept_bytes.saturating_add(sz_u);
                continue;
            }
            if idx >= quota.max_snapshots || kept_bytes.saturating_add(sz_u) > quota.max_bytes {
                to_delete.push(id);
            } else {
                kept_bytes = kept_bytes.saturating_add(sz_u);
            }
        }

        if to_delete.is_empty() {
            return Ok(0);
        }
        let tx = conn.transaction()?;
        for id in &to_delete {
            tx.execute("DELETE FROM file_snapshots WHERE id = ?1", params![id])?;
        }
        tx.commit()?;
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
        Ok(to_delete.len())
    })
}

pub fn list_snapshots(
    db: &Database,
    workspace_path: Option<&str>,
    file_filter: Option<&str>,
    limit: usize,
) -> anyhow::Result<Vec<SnapshotSummary>> {
    let lim = limit.clamp(1, 200) as i64;
    let ws_key = workspace_path.map(normalize_workspace_key);
    let file_needle = file_filter.map(|f| f.trim().replace('\\', "/").to_lowercase());

    db.with_conn(|conn| {
        let mut out = Vec::new();
        if let Some(needle) = file_needle.filter(|s| !s.is_empty()) {
            let like = format!("%{needle}%");
            let sql = if ws_key.is_some() {
                "SELECT DISTINCT s.id, s.created_at, s.workspace_path, s.tool_name, s.summary, s.file_count, s.total_bytes
                 FROM file_snapshots s
                 JOIN snapshot_files f ON f.snapshot_id = s.id
                 WHERE s.workspace_key = ?1 AND (LOWER(f.rel_path) LIKE ?2 OR f.file_key LIKE ?2)
                 ORDER BY s.created_at DESC, s.rowid DESC LIMIT ?3"
            } else {
                return Ok(Vec::new());
            };
            let mut stmt = conn.prepare(sql)?;
            let map_row = |r: &rusqlite::Row<'_>| {
                Ok(SnapshotSummary {
                    id: r.get(0)?,
                    created_at: r.get(1)?,
                    workspace_path: r.get(2)?,
                    tool_name: r.get(3)?,
                    summary: r.get(4)?,
                    file_count: r.get::<_, i64>(5)?.max(0) as usize,
                    total_bytes: r.get::<_, i64>(6)?.max(0) as u64,
                })
            };
            if let Some(wk) = ws_key.as_deref() {
                for row in stmt.query_map(params![wk, &like, lim], map_row)? {
                    out.push(row?);
                }
            }
        } else if let Some(wk) = ws_key.as_deref() {
            let mut stmt = conn.prepare(
                "SELECT id, created_at, workspace_path, tool_name, summary, file_count, total_bytes
                 FROM file_snapshots WHERE workspace_key = ?1
                 ORDER BY created_at DESC, rowid DESC LIMIT ?2",
            )?;
            for row in stmt.query_map(params![wk, lim], |r| {
                Ok(SnapshotSummary {
                    id: r.get(0)?,
                    created_at: r.get(1)?,
                    workspace_path: r.get(2)?,
                    tool_name: r.get(3)?,
                    summary: r.get(4)?,
                    file_count: r.get::<_, i64>(5)?.max(0) as usize,
                    total_bytes: r.get::<_, i64>(6)?.max(0) as u64,
                })
            })? {
                out.push(row?);
            }
        } else {
            return Ok(Vec::new());
        }
        Ok(out)
    })
}

struct StoredSnapshotFile {
    file_path: String,
    rel_path: String,
    op_kind: String,
    existed_before: bool,
    before_sha256: Option<String>,
    before_bytes: Option<Vec<u8>>,
    existed_after: bool,
    after_sha256: Option<String>,
}

fn load_snapshot_raw(
    db: &Database,
    snapshot_id: &str,
) -> anyhow::Result<(SnapshotSummary, Vec<StoredSnapshotFile>)> {
    db.with_conn(|conn| {
        let snap = conn
            .query_row(
                "SELECT id, created_at, workspace_path, tool_name, summary, file_count, total_bytes
                 FROM file_snapshots WHERE id = ?1",
                params![snapshot_id],
                |r| {
                    Ok(SnapshotSummary {
                        id: r.get(0)?,
                        created_at: r.get(1)?,
                        workspace_path: r.get(2)?,
                        tool_name: r.get(3)?,
                        summary: r.get(4)?,
                        file_count: r.get::<_, i64>(5)?.max(0) as usize,
                        total_bytes: r.get::<_, i64>(6)?.max(0) as u64,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("Snapshot nao encontrado: {snapshot_id}"))?;

        let mut stmt = conn.prepare(
            "SELECT file_path, rel_path, op_kind, existed_before, before_sha256, before_bytes, existed_after, after_sha256
             FROM snapshot_files WHERE snapshot_id = ?1 ORDER BY id ASC",
        )?;
        let files = stmt
            .query_map(params![snapshot_id], |r| {
                Ok(StoredSnapshotFile {
                    file_path: r.get(0)?,
                    rel_path: r.get(1)?,
                    op_kind: r.get(2)?,
                    existed_before: r.get::<_, i64>(3)? != 0,
                    before_sha256: r.get(4)?,
                    before_bytes: r.get(5)?,
                    existed_after: r.get::<_, i64>(6)? != 0,
                    after_sha256: r.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((snap, files))
    })
}

pub fn inspect_snapshot(db: &Database, snapshot_id: &str) -> anyhow::Result<SnapshotDetail> {
    let (snapshot, raw_files) = load_snapshot_raw(db, snapshot_id)?;
    let files = raw_files
        .into_iter()
        .map(|f| SnapshotFileEntry {
            file_path: f.file_path,
            rel_path: f.rel_path,
            op_kind: f.op_kind,
            existed_before: f.existed_before,
            before_sha256: f.before_sha256,
            before_size: f.before_bytes.as_ref().map(|b| b.len()).unwrap_or(0),
            existed_after: f.existed_after,
            after_sha256: f.after_sha256,
        })
        .collect();
    Ok(SnapshotDetail { snapshot, files })
}

fn select_snapshot_files<'a>(
    raw_files: &'a [StoredSnapshotFile],
    snapshot_id: &str,
    file_filter: Option<&str>,
) -> anyhow::Result<Vec<&'a StoredSnapshotFile>> {
    let Some(f) = file_filter.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(raw_files.iter().collect());
    };
    let norm = f.replace('\\', "/").to_lowercase();
    let exact: Vec<&StoredSnapshotFile> = raw_files
        .iter()
        .filter(|entry| {
            let rel = entry.rel_path.replace('\\', "/").to_lowercase();
            let full = entry.file_path.replace('\\', "/").to_lowercase();
            rel == norm || full == norm
        })
        .collect();
    if !exact.is_empty() {
        return Ok(exact);
    }

    let suffix: Vec<&StoredSnapshotFile> = raw_files
        .iter()
        .filter(|entry| {
            let rel = entry.rel_path.replace('\\', "/").to_lowercase();
            let full = entry.file_path.replace('\\', "/").to_lowercase();
            rel.ends_with(&format!("/{norm}")) || full.ends_with(&format!("/{norm}"))
        })
        .collect();
    if suffix.len() > 1 {
        let candidates: Vec<String> = suffix.iter().map(|s| s.rel_path.clone()).collect();
        return Err(anyhow::anyhow!(
            "Filtro '{f}' ambiguo no snapshot '{snapshot_id}'. Especifique o caminho completo dentre: {}",
            candidates.join(", ")
        ));
    }
    if suffix.is_empty() {
        return Err(anyhow::anyhow!(
            "Nenhum arquivo correspondente no snapshot '{}' para o filtro informado.",
            snapshot_id
        ));
    }
    Ok(suffix)
}

/// Compares snapshot pre-state against current disk content and reports conflict status.
pub fn compare_snapshot(
    db: &Database,
    snapshot_id: &str,
    file_filter: Option<&str>,
    max_diff_chars: usize,
) -> anyhow::Result<String> {
    let (snap, raw_files) = load_snapshot_raw(db, snapshot_id)?;
    let selected = select_snapshot_files(&raw_files, snapshot_id, file_filter)?;

    let mut out = format!(
        "Snapshot: {} ({})\nTool: {} | Resumo: {}\nArquivos comparados: {}\n",
        snap.id, snap.created_at, snap.tool_name, snap.summary, selected.len()
    );

    for f in selected {
        let path = Path::new(&f.file_path);
        let (disk_exists, disk_bytes, disk_sha) = match std::fs::symlink_metadata(path) {
            Ok(meta) if is_windows_reparse_junction_or_symlink(&meta) => (false, None, None),
            Ok(meta) if meta.is_file() => {
                let s = hash_file_if_exists(path)?;
                let b = if meta.len() <= MAX_SNAPSHOT_FILE_BYTES {
                    std::fs::read(path).ok()
                } else {
                    None
                };
                (true, b, s)
            }
            _ => (false, None, None),
        };

        let conflict = disk_exists != f.existed_after || disk_sha != f.after_sha256;
        let status_tag = if conflict {
            "MODIFIED_AFTER_SNAPSHOT (conflito potencial ao restaurar)"
        } else {
            "CLEAN (disco corresponde ao pos-snapshot)"
        };
        out.push_str(&format!(
            "\n=== {} [{}] ===\nStatus: {}\nAntes: existed={} sha256={}\nDisco atual: existed={} sha256={}\n",
            f.rel_path,
            f.op_kind,
            status_tag,
            f.existed_before,
            f.before_sha256.as_deref().unwrap_or("none"),
            disk_exists,
            disk_sha.as_deref().unwrap_or("none"),
        ));

        if f.existed_before && f.before_bytes.is_none() {
            out.push_str("(payload original excedeu 16 MiB — comparacao apenas por SHA-256)\n");
            continue;
        }
        if disk_exists && disk_bytes.is_none() {
            out.push_str("(arquivo atual em disco excedeu 16 MiB — comparacao apenas por SHA-256)\n");
            continue;
        }

        let before_txt = f
            .before_bytes
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).to_string())
            .unwrap_or_default();
        let disk_txt = disk_bytes
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).to_string())
            .unwrap_or_default();
        if before_txt == disk_txt && f.existed_before == disk_exists {
            out.push_str("(sem diferencas entre pre-snapshot e disco atual)\n");
        } else {
            let diff = TextDiff::from_lines(&disk_txt, &before_txt)
                .unified_diff()
                .context_radius(3)
                .header(
                    &format!("current/{}", f.rel_path),
                    &format!("snapshot_before/{}", f.rel_path),
                )
                .to_string();
            if diff.len() > max_diff_chars {
                out.push_str(&diff[..diff.floor_char_boundary(max_diff_chars)]);
                out.push_str("\n...[diff truncado]\n");
            } else {
                out.push_str(&diff);
            }
        }
    }

    Ok(out)
}

/// Restores a snapshot (full transaction or single file) with workspace confinement,
/// blob corruption pre-check, disk space check, persistent crash-recovery journal,
/// conflict detection against post-snapshot edits, safety backup snapshot, atomic writes,
/// and post-restore SHA-256 verification.
pub fn restore_snapshot(
    db: &Database,
    workspaces: &[WorkspaceFolder],
    snapshot_id: &str,
    file_filter: Option<&str>,
    force: bool,
) -> Result<RestoreOutcome, RestoreError> {
    let (snap, raw_files) = load_snapshot_raw(db, snapshot_id).map_err(RestoreError::Other)?;
    let selected = select_snapshot_files(&raw_files, snapshot_id, file_filter).map_err(RestoreError::Other)?;

    // Phase 1: Verify confinement, blob integrity (corrupted snapshot detection), disk space, and conflicts
    let mut resolved_targets: Vec<(PathBuf, &StoredSnapshotFile)> = Vec::with_capacity(selected.len());
    let mut conflicts: Vec<RestoreConflict> = Vec::new();
    let mut total_write_bytes: u64 = 0;

    for entry in &selected {
        let (mut target, _) = resolve_in_workspaces(workspaces, Some(&entry.file_path), true)
            .map_err(RestoreError::Other)?;
        // Preserve exact filename casing stored in snapshot for Windows case-only renames
        if let Some(orig_name) = Path::new(&entry.file_path).file_name() {
            if let Some(cur_name) = target.file_name() {
                if cur_name != orig_name
                    && cur_name.to_string_lossy().eq_ignore_ascii_case(&orig_name.to_string_lossy())
                {
                    target = target.with_file_name(orig_name);
                }
            }
        }

        if let Ok(meta) = std::fs::symlink_metadata(&target) {
            if is_windows_reparse_junction_or_symlink(&meta) {
                return Err(RestoreError::Other(anyhow::anyhow!(
                    "Restauracao bloqueada por symlink/junction no destino: {}",
                    target.display()
                )));
            }
        }
        if entry.existed_before {
            let Some(bytes) = entry.before_bytes.as_deref() else {
                return Err(RestoreError::Other(anyhow::anyhow!(
                    "Snapshot '{}' nao possui payload completo para '{}' (arquivo excedeu limite de blob).",
                    snapshot_id,
                    entry.rel_path
                )));
            };
            if let Some(expected_sha) = entry.before_sha256.as_deref() {
                let actual_blob_sha = sha256_hex(bytes);
                if actual_blob_sha != expected_sha {
                    return Err(RestoreError::Other(anyhow::anyhow!(
                        "CORRUPTED_SNAPSHOT: payload armazenado no snapshot '{}' para '{}' nao confere com SHA-256 esperado ({} != {}).",
                        snapshot_id,
                        entry.rel_path,
                        actual_blob_sha,
                        expected_sha
                    )));
                }
            }
            total_write_bytes = total_write_bytes.saturating_add(bytes.len() as u64);
        }
        let disk_sha = hash_file_if_exists(&target).map_err(RestoreError::Other)?;
        let disk_exists = disk_sha.is_some();
        if disk_exists != entry.existed_after || disk_sha != entry.after_sha256 {
            let reason = if !entry.existed_after && disk_exists {
                "Arquivo foi recriado ou modificado apos o snapshot."
            } else if entry.existed_after && !disk_exists {
                "Arquivo foi removido ou movido apos o snapshot."
            } else {
                "Arquivo foi modificado no disco apos o snapshot (ex.: edicao manual do usuario)."
            };
            conflicts.push(RestoreConflict {
                rel_path: entry.rel_path.clone(),
                file_path: entry.file_path.clone(),
                expected_after_sha256: entry.after_sha256.clone(),
                current_disk_sha256: disk_sha,
                reason: reason.to_string(),
            });
        }
        resolved_targets.push((target, *entry));
    }

    if !conflicts.is_empty() && !force {
        return Err(RestoreError::Conflicts(conflicts));
    }

    check_free_disk_space(Path::new(&snap.workspace_path), total_write_bytes)
        .map_err(RestoreError::Other)?;

    // Phase 2: Capture safety backup + persist crash-recovery journal BEFORE mutating disk
    let backup_entries: Vec<(PathBuf, &'static str)> = resolved_targets
        .iter()
        .map(|(p, _)| (p.clone(), "restore_backup"))
        .collect();
    let pre_backup = capture_pre_states(&backup_entries, &snap.workspace_path)
        .map_err(RestoreError::Other)?;

    let mut journal_entries = Vec::with_capacity(resolved_targets.len());
    for (target, entry) in &resolved_targets {
        let pre_match = pre_backup
            .iter()
            .find(|p| normalize_file_key(&p.file_path) == normalize_file_key(target));
        journal_entries.push(TxJournalEntry {
            file_path: target.to_string_lossy().to_string(),
            rel_path: entry.rel_path.clone(),
            op_kind: "restore".to_string(),
            existed_before: pre_match.is_some_and(|p| p.existed_before),
            before_sha256: pre_match.and_then(|p| p.before_sha256.clone()),
            before_bytes: pre_match.and_then(|p| p.before_bytes.clone()),
            expected_after_sha256: entry.before_sha256.clone(),
            moved_from: None,
        });
    }
    let tx_id = begin_tx_journal(db, &snap.workspace_path, "snapshot_restore", &journal_entries)
        .map_err(RestoreError::Other)?;

    // Phase 3: Apply restoration with in-memory undo stack + post-write SHA-256 verification
    let mut undo_stack: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    let mut restored_files = Vec::new();
    let mut removed_files = Vec::new();

    let apply_res: anyhow::Result<()> = (|| {
        for (target, entry) in &resolved_targets {
            let prev = match std::fs::symlink_metadata(target) {
                Ok(m) if m.is_file() => Some(std::fs::read(target)?),
                _ => None,
            };
            undo_stack.push((target.clone(), prev));

            if entry.existed_before {
                if let Some(parent) = target.parent() {
                    if !parent.exists() {
                        std::fs::create_dir_all(parent)?;
                        created_dirs.push(parent.to_path_buf());
                    }
                }
                let bytes = entry.before_bytes.as_deref().unwrap_or_default();
                // Handle Windows case-only restoration when disk has a differently-cased file
                #[cfg(windows)]
                if let Some(disk_canon) = std::fs::canonicalize(target).ok() {
                    let disk_name = disk_canon.file_name().map(|n| n.to_string_lossy().to_string());
                    let want_name = target.file_name().map(|n| n.to_string_lossy().to_string());
                    if let (Some(dn), Some(wn)) = (disk_name, want_name) {
                        if dn != wn && dn.eq_ignore_ascii_case(&wn) {
                            let tmp = target.with_file_name(format!(".gpt_rename_tmp_{}", std::process::id()));
                            rename_with_retry(target, &tmp)?;
                            let _ = std::fs::remove_file(&tmp);
                        }
                    }
                }
                write_atomic_with_retry(target, bytes)?;
                if let Some(expected_sha) = &entry.before_sha256 {
                    let actual_sha = hash_file_if_exists(target)?;
                    if actual_sha.as_deref() != Some(expected_sha.as_str()) {
                        return Err(anyhow::anyhow!(
                            "Falha na verificacao de integridade SHA-256 apos restaurar '{}'",
                            entry.rel_path
                        ));
                    }
                }
                restored_files.push(entry.rel_path.clone());
            } else {
                if std::fs::symlink_metadata(target).is_ok() {
                    remove_file_with_retry(target)?;
                }
                removed_files.push(entry.rel_path.clone());
            }
        }
        Ok(())
    })();

    if let Err(err) = apply_res {
        let mut rollback_errors = Vec::new();
        for (p, prev) in undo_stack.into_iter().rev() {
            let rb = match prev {
                Some(bytes) => write_atomic_with_retry(&p, &bytes),
                None => remove_file_with_retry(&p),
            };
            if let Err(re) = rb {
                rollback_errors.push(format!("{}: {re}", p.display()));
            }
        }
        for d in created_dirs.into_iter().rev() {
            let _ = std::fs::remove_dir(&d);
        }
        if rollback_errors.is_empty() {
            let _ = finish_tx_journal(db, &tx_id, "rolled_back");
            return Err(RestoreError::Other(err));
        }
        let _ = finish_tx_journal(db, &tx_id, "needs_manual_resolution");
        return Err(RestoreError::Other(anyhow::anyhow!(
            "Falha na restauracao ({err}) E erro ao reverter rollback: {}",
            rollback_errors.join("; ")
        )));
    }

    let _ = finish_tx_journal(db, &tx_id, "committed");
    let backup_snapshot_id = finalize_snapshot(
        db,
        &snap.workspace_path,
        "snapshot_restore",
        &format!("Backup automatico antes de restaurar {}", snap.id),
        &pre_backup,
    )
    .ok()
    .map(|s| s.id);

    Ok(RestoreOutcome {
        snapshot_id: snap.id,
        backup_snapshot_id,
        restored_files,
        removed_files,
        forced: force && !conflicts.is_empty(),
    })
}

#[derive(Debug)]
pub enum RestoreError {
    Conflicts(Vec<RestoreConflict>),
    Other(anyhow::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempGuard(PathBuf);
    impl TempGuard {
        fn new() -> Self {
            let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("gptc_snap_test_{}_{n}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn snapshot_persists_detects_conflicts_and_restores_atomically() {
        let guard = TempGuard::new();
        let ws_dir = guard.0.join("repo");
        std::fs::create_dir_all(&ws_dir).unwrap();
        let db_path = guard.0.join("state.db");
        let db = Database::open(&db_path).unwrap();

        let ws_canon = clean_canonical_path(&ws_dir)
            .unwrap()
            .to_string_lossy()
            .to_string();
        let workspaces = vec![WorkspaceFolder {
            id: 1,
            path: ws_canon.clone(),
            name: "repo".into(),
            enabled: true,
            is_active: true,
            created_at: Utc::now().to_rfc3339(),
        }];

        let f1 = ws_dir.join("a.txt");
        let f2 = ws_dir.join("created.txt");
        std::fs::write(&f1, "v1\n").unwrap();

        let pre = capture_pre_states(
            &[(f1.clone(), "modify"), (f2.clone(), "add")],
            &ws_canon,
        )
        .unwrap();
        write_atomic_with_retry(&f1, b"v2\n").unwrap();
        write_atomic_with_retry(&f2, b"new file\n").unwrap();

        let snap = finalize_snapshot(&db, &ws_canon, "apply_patch", "edit a + add created", &pre).unwrap();
        assert_eq!(snap.file_count, 2);

        // Persistence across DB reopen
        drop(db);
        let db = Database::open(&db_path).unwrap();
        let listed = list_snapshots(&db, Some(&ws_canon), Some("a.txt"), 10).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, snap.id);

        // Simulate user modifying a.txt after the snapshot -> conflict MUST block restore
        std::fs::write(&f1, "user manual edit\n").unwrap();
        let conflict_res = restore_snapshot(&db, &workspaces, &snap.id, None, false);
        match conflict_res {
            Err(RestoreError::Conflicts(c)) => {
                assert_eq!(c.len(), 1);
                assert_eq!(c[0].rel_path, "a.txt");
            }
            other => panic!("Esperava conflito, recebeu: {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&f1).unwrap(), "user manual edit\n");
        assert!(f2.exists());

        // Force restore succeeds and creates a safety backup snapshot
        let outcome = restore_snapshot(&db, &workspaces, &snap.id, None, true).unwrap();
        assert!(outcome.forced);
        assert!(outcome.backup_snapshot_id.is_some());
        assert_eq!(std::fs::read_to_string(&f1).unwrap(), "v1\n");
        assert!(!f2.exists());

        // Safety backup recovers user's manual edit
        let backup_id = outcome.backup_snapshot_id.unwrap();
        let undo_restore = restore_snapshot(&db, &workspaces, &backup_id, Some("a.txt"), false).unwrap();
        assert_eq!(undo_restore.restored_files, vec!["a.txt"]);
        assert_eq!(std::fs::read_to_string(&f1).unwrap(), "user manual edit\n");
    }

    #[test]
    fn quota_pruning_enforces_max_snapshots() {
        let guard = TempGuard::new();
        let ws_dir = guard.0.join("repo");
        std::fs::create_dir_all(&ws_dir).unwrap();
        let db = Database::open(&guard.0.join("quota.db")).unwrap();
        set_snapshot_quota(&db, Some(5), None).unwrap();

        let ws_canon = clean_canonical_path(&ws_dir)
            .unwrap()
            .to_string_lossy()
            .to_string();
        let f = ws_dir.join("q.txt");
        std::fs::write(&f, "0").unwrap();

        for i in 1..=8 {
            let pre = capture_pre_states(&[(f.clone(), "modify")], &ws_canon).unwrap();
            write_atomic_with_retry(&f, format!("{i}").as_bytes()).unwrap();
            finalize_snapshot(&db, &ws_canon, "apply_patch", &format!("step {i}"), &pre).unwrap();
        }
        let all = list_snapshots(&db, Some(&ws_canon), None, 50).unwrap();
        assert_eq!(all.len(), 5);
    }

    #[test]
    fn detects_corrupted_snapshot_blob_and_recovers_crashed_transactions_without_clobbering_user_edits() {
        let guard = TempGuard::new();
        let ws_dir = guard.0.join("repo");
        std::fs::create_dir_all(&ws_dir).unwrap();
        let db_path = guard.0.join("crash.db");
        let db = Database::open(&db_path).unwrap();

        let ws_canon = clean_canonical_path(&ws_dir)
            .unwrap()
            .to_string_lossy()
            .to_string();
        let workspaces = vec![WorkspaceFolder {
            id: 1,
            path: ws_canon.clone(),
            name: "repo".into(),
            enabled: true,
            is_active: true,
            created_at: Utc::now().to_rfc3339(),
        }];

        // 1. Corrupted snapshot blob must abort BEFORE mutating disk
        let f_ok = ws_dir.join("ok.txt");
        let f_corrupt = ws_dir.join("corrupt.txt");
        std::fs::write(&f_ok, "before_ok\n").unwrap();
        std::fs::write(&f_corrupt, "before_corrupt\n").unwrap();
        let pre = capture_pre_states(
            &[(f_ok.clone(), "modify"), (f_corrupt.clone(), "modify")],
            &ws_canon,
        )
        .unwrap();
        write_atomic_with_retry(&f_ok, b"after_ok\n").unwrap();
        write_atomic_with_retry(&f_corrupt, b"after_corrupt\n").unwrap();
        let snap = finalize_snapshot(&db, &ws_canon, "apply_patch", "two files", &pre).unwrap();

        db.with_conn(|conn| {
            conn.execute(
                "UPDATE snapshot_files SET before_bytes = X'deadbeef' WHERE snapshot_id = ?1 AND rel_path = 'corrupt.txt'",
                params![&snap.id],
            )?;
            Ok(())
        })
        .unwrap();

        let err = restore_snapshot(&db, &workspaces, &snap.id, None, true).unwrap_err();
        match err {
            RestoreError::Other(e) => assert!(e.to_string().contains("CORRUPTED_SNAPSHOT"), "got: {e}"),
            other => panic!("Expected CORRUPTED_SNAPSHOT, got: {other:?}"),
        }
        // First file must remain untouched (no partial restore before pre-flight fails!)
        assert_eq!(std::fs::read_to_string(&f_ok).unwrap(), "after_ok\n");

        // 2. Crash recovery journal: rolls back partial crashed writes, preserves user edits, cleans temp files
        let f_crashed = ws_dir.join("crashed_partial.txt");
        let f_user_edited = ws_dir.join("user_edited_after_crash.txt");
        let f_new_crashed = ws_dir.join("created_by_crash.txt");
        std::fs::write(&f_crashed, "v_orig\n").unwrap();
        std::fs::write(&f_user_edited, "v_orig_u\n").unwrap();

        let entries = vec![
            TxJournalEntry {
                file_path: f_crashed.to_string_lossy().to_string(),
                rel_path: "crashed_partial.txt".into(),
                op_kind: "modify".into(),
                existed_before: true,
                before_sha256: Some(sha256_hex(b"v_orig\n")),
                before_bytes: Some(b"v_orig\n".to_vec()),
                expected_after_sha256: Some(sha256_hex(b"v_crashed_after\n")),
                moved_from: None,
            },
            TxJournalEntry {
                file_path: f_user_edited.to_string_lossy().to_string(),
                rel_path: "user_edited_after_crash.txt".into(),
                op_kind: "modify".into(),
                existed_before: true,
                before_sha256: Some(sha256_hex(b"v_orig_u\n")),
                before_bytes: Some(b"v_orig_u\n".to_vec()),
                expected_after_sha256: Some(sha256_hex(b"v_crashed_u\n")),
                moved_from: None,
            },
            TxJournalEntry {
                file_path: f_new_crashed.to_string_lossy().to_string(),
                rel_path: "created_by_crash.txt".into(),
                op_kind: "add".into(),
                existed_before: false,
                before_sha256: None,
                before_bytes: None,
                expected_after_sha256: Some(sha256_hex(b"temp_new\n")),
                moved_from: None,
            },
        ];
        let _tx_id = begin_tx_journal(&db, &ws_canon, "apply_patch", &entries).unwrap();
        // Simulate partial crash writes + orphan temp file + user edit
        std::fs::write(&f_crashed, "v_crashed_after\n").unwrap();
        std::fs::write(&f_new_crashed, "temp_new\n").unwrap();
        std::fs::write(&f_user_edited, "USER_CONCURRENT_EDIT\n").unwrap();
        std::fs::write(ws_dir.join(".gptc_tmp_9999_1_orphan.txt"), "junk").unwrap();

        // Simulate app restart (reopen DB)
        drop(db);
        let db2 = Database::open(&db_path).unwrap();
        let rec = recover_incomplete_transactions(&db2).unwrap();
        assert_eq!(rec.recovered_transactions, 1);
        assert_eq!(rec.rolled_back_files, 2);
        assert_eq!(rec.cleaned_temp_files, 1);
        assert_eq!(rec.conflicts.len(), 1);
        // Rolled back files match original state
        assert_eq!(std::fs::read_to_string(&f_crashed).unwrap(), "v_orig\n");
        assert!(!f_new_crashed.exists());
        // User edit MUST NOT be overwritten!
        assert_eq!(std::fs::read_to_string(&f_user_edited).unwrap(), "USER_CONCURRENT_EDIT\n");
    }

    #[cfg(windows)]
    #[test]
    fn windows_exclusive_locked_file_aborts_cleanly_without_truncating_target() {
        use std::os::windows::fs::OpenOptionsExt;

        let guard = TempGuard::new();
        let locked_file = guard.0.join("locked.txt");
        std::fs::write(&locked_file, "PRECIOUS_ORIGINAL_DATA").unwrap();

        // Open with share_mode(0) = exclusive Windows lock so MoveFileExW hits SHARING_VIOLATION
        let _handle = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&locked_file)
            .unwrap();

        let res = write_atomic_with_retry(&locked_file, b"NEW_DATA_SHOULD_NOT_CORRUPT");
        assert!(res.is_err());
        let err_msg = res.unwrap_err().to_string();
        assert!(err_msg.contains("FILE_LOCKED"), "expected FILE_LOCKED, got: {err_msg}");
        drop(_handle);

        // Original content intact & zero orphaned temp files!
        assert_eq!(
            std::fs::read_to_string(&locked_file).unwrap(),
            "PRECIOUS_ORIGINAL_DATA"
        );
        let orphans: Vec<_> = std::fs::read_dir(&guard.0)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".gptc_tmp_"))
            .collect();
        assert!(orphans.is_empty(), "orphaned temp files left behind: {orphans:?}");
    }
}
