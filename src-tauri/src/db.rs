use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};

use crate::models::{
    ApprovalMode, AuditEntry, AuditLogPage, ChatSession, ChatTurn, PendingApproval,
    StorageStats, WorkspaceFolder,
};

pub struct Database {
    db_path: PathBuf,
    conn: Mutex<Connection>,
    meta_version: AtomicU64,
}

impl Database {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "
            PRAGMA busy_timeout = 5000;
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = FULL;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS workspaces (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT UNIQUE NOT NULL,
                name TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1,
                is_active INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS approvals (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                summary TEXT NOT NULL,
                detail_json TEXT NOT NULL,
                risk_level TEXT NOT NULL,
                status TEXT NOT NULL,
                resolved_at TEXT
            );

            CREATE TABLE IF NOT EXISTS chat_sessions (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                title TEXT NOT NULL,
                workspace_path TEXT,
                started_at TEXT NOT NULL,
                ended_at TEXT,
                status TEXT NOT NULL,
                summary TEXT
            );

            CREATE TABLE IF NOT EXISTS chat_turns (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                chat_session_id INTEGER NOT NULL,
                message TEXT NOT NULL DEFAULT '',
                started_at TEXT NOT NULL,
                ended_at TEXT,
                status TEXT NOT NULL,
                summary TEXT
            );

            CREATE TABLE IF NOT EXISTS audit_logs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                workspace_path TEXT,
                summary TEXT NOT NULL,
                risk_level TEXT NOT NULL,
                decision TEXT NOT NULL,
                status TEXT NOT NULL,
                duration_ms INTEGER NOT NULL,
                request_preview TEXT NOT NULL,
                response_preview TEXT NOT NULL,
                chat_session_id INTEGER,
                chat_turn_id INTEGER
            );

            CREATE TABLE IF NOT EXISTS turn_file_backups (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                turn_id INTEGER NOT NULL,
                file_path TEXT NOT NULL,
                existed INTEGER NOT NULL,
                old_content BLOB,
                UNIQUE(turn_id, file_path)
            );

            CREATE TABLE IF NOT EXISTS file_snapshots (
                id TEXT PRIMARY KEY,
                created_at TEXT NOT NULL,
                workspace_path TEXT NOT NULL,
                workspace_key TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                summary TEXT NOT NULL,
                file_count INTEGER NOT NULL,
                total_bytes INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS snapshot_files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                snapshot_id TEXT NOT NULL REFERENCES file_snapshots(id) ON DELETE CASCADE,
                file_path TEXT NOT NULL,
                file_key TEXT NOT NULL,
                rel_path TEXT NOT NULL,
                op_kind TEXT NOT NULL,
                existed_before INTEGER NOT NULL,
                before_sha256 TEXT,
                before_bytes BLOB,
                existed_after INTEGER NOT NULL,
                after_sha256 TEXT
            );

            CREATE TABLE IF NOT EXISTS project_context (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                workspace_key TEXT NOT NULL,
                category TEXT NOT NULL,
                entry_key TEXT NOT NULL,
                content TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                UNIQUE(workspace_key, category, entry_key)
            );

            CREATE TABLE IF NOT EXISTS workspace_build_config (
                workspace_key TEXT PRIMARY KEY,
                config_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS tx_journal (
                tx_id TEXT PRIMARY KEY,
                workspace_key TEXT NOT NULL,
                op_kind TEXT NOT NULL,
                status TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                entries_json TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS tx_journal_blobs (
                tx_id TEXT NOT NULL REFERENCES tx_journal(tx_id) ON DELETE CASCADE,
                file_path TEXT NOT NULL,
                existed_before INTEGER NOT NULL,
                before_sha256 TEXT,
                before_bytes BLOB,
                expected_after_sha256 TEXT,
                moved_from TEXT,
                PRIMARY KEY(tx_id, file_path)
            );
            ",
        )?;

        // Idempotent migration for existing databases created before chat_session_id / chat_turn_id / after_sha256 existed.
        let cols: Vec<String> = {
            let mut stmt = conn.prepare("PRAGMA table_info(audit_logs)")?;
            let mapped = stmt
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<Result<Vec<_>, _>>()?;
            mapped
        };
        if !cols.iter().any(|name| name == "chat_session_id") {
            conn.execute("ALTER TABLE audit_logs ADD COLUMN chat_session_id INTEGER", [])?;
        }
        if !cols.iter().any(|name| name == "chat_turn_id") {
            conn.execute("ALTER TABLE audit_logs ADD COLUMN chat_turn_id INTEGER", [])?;
        }
        let tfb_cols: Vec<String> = {
            let mut stmt = conn.prepare("PRAGMA table_info(turn_file_backups)")?;
            let mapped = stmt
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<Result<Vec<_>, _>>()?;
            mapped
        };
        if !tfb_cols.iter().any(|name| name == "after_sha256") {
            conn.execute("ALTER TABLE turn_file_backups ADD COLUMN after_sha256 TEXT", [])?;
        }
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS managed_processes (
                pid INTEGER PRIMARY KEY,
                create_time_100ns INTEGER NOT NULL,
                workspace_key TEXT,
                label TEXT,
                cmd TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS project_context_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                workspace_key TEXT NOT NULL,
                category TEXT NOT NULL,
                key_norm TEXT NOT NULL,
                entry_key TEXT NOT NULL,
                version INTEGER NOT NULL,
                content TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            ",
        )?;
        let pc_cols: Vec<String> = {
            let mut stmt = conn.prepare("PRAGMA table_info(project_context)")?;
            let mapped = stmt
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<Result<Vec<_>, _>>()?;
            mapped
        };
        if !pc_cols.iter().any(|name| name == "key_norm") {
            conn.execute("ALTER TABLE project_context ADD COLUMN key_norm TEXT", [])?;
        }
        if !pc_cols.iter().any(|name| name == "version") {
            conn.execute(
                "ALTER TABLE project_context ADD COLUMN version INTEGER NOT NULL DEFAULT 1",
                [],
            )?;
        }
        if !pc_cols.iter().any(|name| name == "created_at") {
            conn.execute("ALTER TABLE project_context ADD COLUMN created_at TEXT", [])?;
        }
        if !pc_cols.iter().any(|name| name == "content_hash") {
            conn.execute("ALTER TABLE project_context ADD COLUMN content_hash TEXT", [])?;
        }
        conn.execute_batch(
            "
            UPDATE project_context
            SET key_norm = lower(trim(entry_key)),
                created_at = COALESCE(created_at, updated_at),
                content_hash = COALESCE(content_hash, '')
            WHERE key_norm IS NULL OR created_at IS NULL OR content_hash IS NULL;

            DELETE FROM project_context
            WHERE EXISTS (
                SELECT 1 FROM project_context AS newer
                WHERE newer.workspace_key = project_context.workspace_key
                  AND newer.category = project_context.category
                  AND COALESCE(newer.key_norm, lower(trim(newer.entry_key))) =
                      COALESCE(project_context.key_norm, lower(trim(project_context.entry_key)))
                  AND (
                      newer.updated_at > project_context.updated_at
                      OR (newer.updated_at = project_context.updated_at AND newer.id > project_context.id)
                  )
            );

            CREATE UNIQUE INDEX IF NOT EXISTS idx_project_context_unique_norm
                ON project_context(workspace_key, category, key_norm);
            CREATE INDEX IF NOT EXISTS idx_project_context_history_lookup
                ON project_context_history(workspace_key, category, key_norm, version DESC);
            CREATE INDEX IF NOT EXISTS idx_audit_logs_chat_session_id ON audit_logs(chat_session_id);
            CREATE INDEX IF NOT EXISTS idx_audit_logs_chat_turn_id ON audit_logs(chat_turn_id);
            CREATE INDEX IF NOT EXISTS idx_chat_turns_session_id ON chat_turns(chat_session_id);
            CREATE INDEX IF NOT EXISTS idx_turn_file_backups_turn_id ON turn_file_backups(turn_id);
            CREATE INDEX IF NOT EXISTS idx_file_snapshots_ws_created ON file_snapshots(workspace_key, created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_snapshot_files_snap_id ON snapshot_files(snapshot_id);
            CREATE INDEX IF NOT EXISTS idx_snapshot_files_file_key ON snapshot_files(file_key);
            CREATE INDEX IF NOT EXISTS idx_project_context_ws_cat ON project_context(workspace_key, category);
            CREATE INDEX IF NOT EXISTS idx_tx_journal_status ON tx_journal(status, updated_at);
            ",
        )?;

        // Backfill legacy chats without explicit chat_turns rows and link their audit entries.
        conn.execute_batch(
            "
            INSERT INTO chat_turns (chat_session_id, message, started_at, ended_at, status, summary)
            SELECT id, '', started_at, ended_at, status, summary
            FROM chat_sessions
            WHERE NOT EXISTS (
                SELECT 1 FROM chat_turns WHERE chat_turns.chat_session_id = chat_sessions.id
            );

            UPDATE audit_logs
            SET chat_turn_id = (
                SELECT id FROM chat_turns
                WHERE chat_turns.chat_session_id = audit_logs.chat_session_id
                ORDER BY id DESC LIMIT 1
            )
            WHERE chat_turn_id IS NULL AND chat_session_id IS NOT NULL;
            ",
        )?;

        // Close stale active chat sessions & turns left open from previous app runs.
        conn.execute(
            "UPDATE chat_turns
             SET status = 'completed',
                 ended_at = COALESCE(
                     (SELECT MAX(created_at) FROM audit_logs WHERE audit_logs.chat_turn_id = chat_turns.id),
                     started_at
                 )
             WHERE status = 'active'",
            [],
        )?;
        conn.execute(
            "UPDATE chat_sessions
             SET status = 'completed',
                 ended_at = COALESCE(
                     (SELECT MAX(created_at) FROM audit_logs WHERE audit_logs.chat_session_id = chat_sessions.id),
                     started_at
                 )
             WHERE status = 'active'",
            [],
        )?;

        // Expire stale pending approvals from previous sessions on boot.
        conn.execute(
            "UPDATE approvals SET status = 'expired', resolved_at = ?1 WHERE status = 'pending'",
            params![Utc::now().to_rfc3339()],
        )?;

        let db = Self {
            db_path: path.to_path_buf(),
            conn: Mutex::new(conn),
            meta_version: AtomicU64::new(0),
        };
        db.ensure_defaults()?;
        Ok(db)
    }

    pub fn meta_version(&self) -> u64 {
        self.meta_version.load(Ordering::Acquire)
    }

    fn ensure_defaults(&self) -> anyhow::Result<()> {
        if self.get_setting("approval_mode")?.is_none() {
            self.set_setting("approval_mode", ApprovalMode::Default.as_str())?;
        }
        if self.get_setting("armed")?.is_none() {
            self.set_setting("armed", "true")?;
        }
        if self.get_setting("capability_token")?.is_none() {
            let token = generate_capability_token()?;
            self.set_setting("capability_token", &token)?;
        }
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> anyhow::Result<Option<String>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let val = conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(val)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> anyhow::Result<()> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        self.meta_version.fetch_add(1, Ordering::Release);
        Ok(())
    }

    pub fn approval_mode(&self) -> anyhow::Result<ApprovalMode> {
        let raw = self.get_setting("approval_mode")?.unwrap_or_default();
        Ok(ApprovalMode::from_str(&raw))
    }

    pub fn is_armed(&self) -> anyhow::Result<bool> {
        Ok(self
            .get_setting("armed")?
            .map(|v| v == "true")
            .unwrap_or(true))
    }

    pub fn capability_token(&self) -> anyhow::Result<String> {
        if let Some(tok) = self.get_setting("capability_token")? {
            return Ok(tok);
        }
        let tok = generate_capability_token()?;
        self.set_setting("capability_token", &tok)?;
        Ok(tok)
    }

    pub fn regenerate_capability_token(&self) -> anyhow::Result<String> {
        let tok = generate_capability_token()?;
        self.set_setting("capability_token", &tok)?;
        Ok(tok)
    }

    pub fn list_approved_prefixes(&self) -> anyhow::Result<Vec<String>> {
        let Some(raw) = self.get_setting("approved_prefix_rules")? else {
            return Ok(Vec::new());
        };
        let parsed: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
        Ok(parsed)
    }

    pub fn add_approved_prefix(&self, prefix: &str) -> anyhow::Result<()> {
        let normalized = prefix
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if normalized.is_empty() {
            return Ok(());
        }
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let current_raw: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'approved_prefix_rules'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let mut list: Vec<String> = current_raw
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        if !list.iter().any(|existing| existing == &normalized) {
            list.push(normalized);
            let encoded = serde_json::to_string(&list)?;
            conn.execute(
                "INSERT INTO settings (key, value) VALUES ('approved_prefix_rules', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![encoded],
            )?;
            self.meta_version.fetch_add(1, Ordering::Release);
        }
        Ok(())
    }

    pub fn list_workspaces(&self) -> anyhow::Result<Vec<WorkspaceFolder>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let mut stmt = conn.prepare(
            "SELECT id, path, name, enabled, is_active, created_at
             FROM workspaces ORDER BY is_active DESC, id ASC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(WorkspaceFolder {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    name: row.get(2)?,
                    enabled: row.get::<_, i64>(3)? != 0,
                    is_active: row.get::<_, i64>(4)? != 0,
                    created_at: row.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn add_workspace(&self, canonical_path: &str, name: &str) -> anyhow::Result<()> {
        let mut conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let tx = conn.transaction()?;
        let norm = normalize_workspace_key(canonical_path);
        let existing_id: Option<i64> = {
            let mut stmt = tx.prepare("SELECT id, path FROM workspaces")?;
            let rows: Vec<(i64, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            rows.into_iter()
                .find(|(_, p)| normalize_workspace_key(p) == norm)
                .map(|(id, _)| id)
        };
        let has_active: i64 = tx.query_row(
            "SELECT COUNT(*) FROM workspaces WHERE is_active = 1 AND enabled = 1",
            [],
            |r| r.get(0),
        )?;
        let make_active = if has_active == 0 { 1 } else { 0 };
        if let Some(id) = existing_id {
            tx.execute(
                "UPDATE workspaces
                 SET path = ?1,
                     name = ?2,
                     enabled = 1,
                     is_active = CASE WHEN ?3 = 1 THEN 1 ELSE is_active END
                 WHERE id = ?4",
                params![canonical_path, name, make_active, id],
            )?;
        } else {
            tx.execute(
                "INSERT INTO workspaces (path, name, enabled, is_active, created_at)
                 VALUES (?1, ?2, 1, ?3, ?4)
                 ON CONFLICT(path) DO UPDATE SET
                     enabled = 1,
                     name = excluded.name,
                     is_active = CASE WHEN excluded.is_active = 1 THEN 1 ELSE workspaces.is_active END",
                params![canonical_path, name, make_active, Utc::now().to_rfc3339()],
            )?;
        }
        tx.commit()?;
        self.meta_version.fetch_add(1, Ordering::Release);
        Ok(())
    }

    pub fn toggle_workspace(&self, id: i64, enabled: bool) -> anyhow::Result<()> {
        let mut conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE workspaces SET enabled = ?1 WHERE id = ?2",
            params![if enabled { 1 } else { 0 }, id],
        )?;
        if !enabled {
            tx.execute(
                "UPDATE workspaces SET is_active = 0 WHERE id = ?1",
                params![id],
            )?;
            // Promote another enabled workspace to active if none remains active.
            let active_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM workspaces WHERE is_active = 1 AND enabled = 1",
                [],
                |r| r.get(0),
            )?;
            if active_count == 0 {
                tx.execute(
                    "UPDATE workspaces SET is_active = 1
                     WHERE id = (SELECT id FROM workspaces WHERE enabled = 1 ORDER BY id ASC LIMIT 1)",
                    [],
                )?;
            }
        } else {
            let active_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM workspaces WHERE is_active = 1 AND enabled = 1",
                [],
                |r| r.get(0),
            )?;
            if active_count == 0 {
                tx.execute(
                    "UPDATE workspaces SET is_active = 1 WHERE id = ?1",
                    params![id],
                )?;
            }
        }
        tx.commit()?;
        self.meta_version.fetch_add(1, Ordering::Release);
        Ok(())
    }

    pub fn set_active_workspace(&self, id: i64) -> anyhow::Result<()> {
        let mut conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let tx = conn.transaction()?;
        tx.execute("UPDATE workspaces SET is_active = 0", [])?;
        let updated = tx.execute(
            "UPDATE workspaces SET is_active = 1, enabled = 1 WHERE id = ?1",
            params![id],
        )?;
        if updated == 0 {
            return Err(anyhow::anyhow!("Pasta #{id} nao encontrada."));
        }
        tx.commit()?;
        self.meta_version.fetch_add(1, Ordering::Release);
        Ok(())
    }

    pub fn remove_workspace(&self, id: i64) -> anyhow::Result<()> {
        let mut conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let tx = conn.transaction()?;
        let ws_path: Option<String> = tx
            .query_row("SELECT path FROM workspaces WHERE id = ?1", params![id], |r| r.get(0))
            .optional()?;
        tx.execute("DELETE FROM workspaces WHERE id = ?1", params![id])?;
        if let Some(p) = ws_path {
            let ws_key = normalize_workspace_key(&p);
            let same_key_remaining: i64 = tx.query_row(
                "SELECT COUNT(*) FROM workspaces WHERE lower(replace(trim(path), '\\', '/')) = ?1",
                params![&ws_key],
                |r| r.get(0),
            )?;
            if same_key_remaining == 0 {
                tx.execute("DELETE FROM project_context WHERE workspace_key = ?1", params![&ws_key])?;
                tx.execute(
                    "DELETE FROM project_context_history WHERE workspace_key = ?1",
                    params![&ws_key],
                )?;
            }
        }
        let active_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM workspaces WHERE is_active = 1 AND enabled = 1",
            [],
            |r| r.get(0),
        )?;
        if active_count == 0 {
            tx.execute(
                "UPDATE workspaces SET is_active = 1
                 WHERE id = (SELECT id FROM workspaces WHERE enabled = 1 ORDER BY id ASC LIMIT 1)",
                [],
            )?;
        }
        tx.commit()?;
        self.meta_version.fetch_add(1, Ordering::Release);
        Ok(())
    }

    pub fn create_approval(
        &self,
        tool_name: &str,
        summary: &str,
        detail_json: &str,
        risk_level: &str,
    ) -> anyhow::Result<PendingApproval> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO approvals (created_at, tool_name, summary, detail_json, risk_level, status)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending')",
            params![now, tool_name, summary, detail_json, risk_level],
        )?;
        let id = conn.last_insert_rowid();
        Ok(PendingApproval {
            id,
            created_at: now,
            tool_name: tool_name.to_string(),
            summary: summary.to_string(),
            detail_json: detail_json.to_string(),
            risk_level: risk_level.to_string(),
            status: "pending".to_string(),
        })
    }

    pub fn resolve_approval(&self, id: i64, approved: bool) -> anyhow::Result<Option<PendingApproval>> {
        let mut conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let tx = conn.transaction()?;
        let status = if approved { "approved" } else { "denied" };
        let now = Utc::now().to_rfc3339();
        let updated = tx.execute(
            "UPDATE approvals SET status = ?1, resolved_at = ?2 WHERE id = ?3 AND status = 'pending'",
            params![status, now, id],
        )?;
        if updated == 0 {
            return Ok(None);
        }
        let item = tx
            .query_row(
                "SELECT id, created_at, tool_name, summary, detail_json, risk_level, status
                 FROM approvals WHERE id = ?1",
                params![id],
                |row| {
                    Ok(PendingApproval {
                        id: row.get(0)?,
                        created_at: row.get(1)?,
                        tool_name: row.get(2)?,
                        summary: row.get(3)?,
                        detail_json: row.get(4)?,
                        risk_level: row.get(5)?,
                        status: row.get(6)?,
                    })
                },
            )
            .optional()?;
        tx.commit()?;
        Ok(item)
    }

    pub fn get_approval(&self, id: i64) -> anyhow::Result<Option<PendingApproval>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        conn.query_row(
            "SELECT id, created_at, tool_name, summary, detail_json, risk_level, status
             FROM approvals WHERE id = ?1",
            params![id],
            |row| {
                Ok(PendingApproval {
                    id: row.get(0)?,
                    created_at: row.get(1)?,
                    tool_name: row.get(2)?,
                    summary: row.get(3)?,
                    detail_json: row.get(4)?,
                    risk_level: row.get(5)?,
                    status: row.get(6)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    /// Atomically transitions an approved item to `executed` so it can run at most once.
    pub fn claim_approved_action(&self, id: i64) -> anyhow::Result<Option<PendingApproval>> {
        let mut conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let tx = conn.transaction()?;
        let updated = tx.execute(
            "UPDATE approvals SET status = 'executed' WHERE id = ?1 AND status = 'approved'",
            params![id],
        )?;
        let item = if updated == 1 {
            tx.query_row(
                "SELECT id, created_at, tool_name, summary, detail_json, risk_level, status
                 FROM approvals WHERE id = ?1",
                params![id],
                |row| {
                    Ok(PendingApproval {
                        id: row.get(0)?,
                        created_at: row.get(1)?,
                        tool_name: row.get(2)?,
                        summary: row.get(3)?,
                        detail_json: row.get(4)?,
                        risk_level: row.get(5)?,
                        status: row.get(6)?,
                    })
                },
            )
            .optional()?
        } else {
            None
        };
        tx.commit()?;
        Ok(item)
    }

    pub fn list_pending_approvals(&self) -> anyhow::Result<Vec<PendingApproval>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let mut stmt = conn.prepare(
            "SELECT id, created_at, tool_name, summary, detail_json, risk_level, status
             FROM approvals WHERE status = 'pending' ORDER BY id DESC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(PendingApproval {
                    id: row.get(0)?,
                    created_at: row.get(1)?,
                    tool_name: row.get(2)?,
                    summary: row.get(3)?,
                    detail_json: row.get(4)?,
                    risk_level: row.get(5)?,
                    status: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn start_chat_session(
        &self,
        title: &str,
        workspace_path: Option<&str>,
    ) -> anyhow::Result<ChatSession> {
        self.start_or_resume_chat_session(None, title, workspace_path)
    }

    pub fn start_or_resume_chat_session(
        &self,
        session_id: Option<i64>,
        title: &str,
        workspace_path: Option<&str>,
    ) -> anyhow::Result<ChatSession> {
        let (session, _) = self.start_chat_and_turn(session_id, title, None, workspace_path)?;
        Ok(session)
    }

    pub fn get_chat_session(&self, chat_id: i64) -> anyhow::Result<Option<ChatSession>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        conn.query_row(
            "SELECT id, title, workspace_path, started_at, ended_at, status, summary
             FROM chat_sessions WHERE id = ?1",
            params![chat_id],
            row_to_chat_session,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn start_chat_and_turn(
        &self,
        session_id: Option<i64>,
        title: &str,
        message: Option<&str>,
        workspace_path: Option<&str>,
    ) -> anyhow::Result<(ChatSession, ChatTurn)> {
        let mut conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let tx = conn.transaction()?;
        let res = Self::start_chat_and_turn_tx(&tx, session_id, title, message, workspace_path)?;
        tx.commit()?;
        Ok(res)
    }

    fn start_chat_and_turn_tx(
        tx: &rusqlite::Transaction<'_>,
        session_id: Option<i64>,
        title: &str,
        message: Option<&str>,
        workspace_path: Option<&str>,
    ) -> anyhow::Result<(ChatSession, ChatTurn)> {
        let now = Utc::now().to_rfc3339();
        let clean_msg = message
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_chars(s, 2000))
            .unwrap_or_default();
        let mut fallback_title: Option<String> = None;

        if let Some(target_id) = session_id {
            let existing: Option<(i64, String, Option<String>)> = tx
                .query_row(
                    "SELECT id, title, workspace_path FROM chat_sessions WHERE id = ?1",
                    params![target_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            let Some((id, existing_title, existing_ws)) = existing else {
                return Err(anyhow::anyhow!("Chat/sessao #{target_id} nao encontrado."));
            };

            let cross_workspace = match (existing_ws.as_deref(), workspace_path) {
                (Some(old_ws), Some(new_ws)) => !workspaces_match(Some(old_ws), Some(new_ws)),
                _ => false,
            };

            if !cross_workspace {
                tx.execute(
                    "UPDATE chat_turns
                     SET status = 'completed',
                         ended_at = COALESCE(ended_at, ?1)
                     WHERE status = 'active'",
                    params![now],
                )?;
                tx.execute(
                    "UPDATE chat_sessions
                     SET status = 'completed',
                         ended_at = COALESCE(ended_at, ?1)
                     WHERE status = 'active' AND id != ?2",
                    params![now, id],
                )?;
                tx.execute(
                    "UPDATE chat_sessions
                     SET status = 'active',
                         ended_at = NULL,
                         workspace_path = COALESCE(workspace_path, ?1)
                     WHERE id = ?2",
                    params![workspace_path, id],
                )?;
                tx.execute(
                    "INSERT INTO chat_turns (chat_session_id, message, started_at, ended_at, status, summary)
                     VALUES (?1, ?2, ?3, NULL, 'active', NULL)",
                    params![id, clean_msg, now],
                )?;
                let turn_id = tx.last_insert_rowid();
                let session = tx.query_row(
                    "SELECT id, title, workspace_path, started_at, ended_at, status, summary
                     FROM chat_sessions WHERE id = ?1",
                    params![id],
                    row_to_chat_session,
                )?;
                let turn = tx.query_row(
                    "SELECT id, chat_session_id, message, started_at, ended_at, status, summary
                     FROM chat_turns WHERE id = ?1",
                    params![turn_id],
                    row_to_chat_turn,
                )?;
                return Ok((session, turn));
            }

            if title.trim().is_empty() {
                fallback_title = Some(derive_short_chat_title(&clean_msg, &existing_title));
            }
        }

        let owned_title = if !title.trim().is_empty() {
            title.trim().to_string()
        } else {
            fallback_title.unwrap_or_default()
        };
        let trimmed = owned_title.as_str();
        if trimmed.is_empty() {
            return Err(anyhow::anyhow!(
                "O titulo do chat/sessao nao pode ficar vazio."
            ));
        }

        tx.execute(
            "UPDATE chat_turns
             SET status = 'completed',
                 ended_at = COALESCE(ended_at, ?1)
             WHERE status = 'active'",
            params![now],
        )?;
        tx.execute(
            "UPDATE chat_sessions
             SET status = 'completed',
                 ended_at = COALESCE(ended_at, ?1)
             WHERE status = 'active'",
            params![now],
        )?;

        tx.execute(
            "INSERT INTO chat_sessions (title, workspace_path, started_at, ended_at, status, summary)
             VALUES (?1, ?2, ?3, NULL, 'active', NULL)",
            params![trimmed, workspace_path, now],
        )?;
        let chat_id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO chat_turns (chat_session_id, message, started_at, ended_at, status, summary)
             VALUES (?1, ?2, ?3, NULL, 'active', NULL)",
            params![chat_id, clean_msg, now],
        )?;
        let turn_id = tx.last_insert_rowid();

        let session = tx.query_row(
            "SELECT id, title, workspace_path, started_at, ended_at, status, summary
             FROM chat_sessions WHERE id = ?1",
            params![chat_id],
            row_to_chat_session,
        )?;
        let turn = tx.query_row(
            "SELECT id, chat_session_id, message, started_at, ended_at, status, summary
             FROM chat_turns WHERE id = ?1",
            params![turn_id],
            row_to_chat_turn,
        )?;
        Ok((session, turn))
    }

    pub fn start_turn(
        &self,
        chat_id: Option<i64>,
        message: &str,
        workspace_path: Option<&str>,
    ) -> anyhow::Result<(ChatSession, ChatTurn)> {
        let clean_msg = truncate_chars(message.trim(), 2000);
        if clean_msg.is_empty() {
            return Err(anyhow::anyhow!(
                "A mensagem/descricao do turno nao pode ficar vazia."
            ));
        }

        let mut conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let tx = conn.transaction()?;
        let target_id_opt: Option<i64> = match chat_id {
            Some(id) => Some(id),
            None => {
                let mut stmt = tx.prepare(
                    "SELECT id, status, workspace_path
                     FROM chat_sessions
                     ORDER BY id DESC",
                )?;
                let candidates: Vec<(i64, String, Option<String>)> = stmt
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                if let Some(ws) = workspace_path {
                    candidates
                        .iter()
                        .find(|(_, st, cws)| {
                            st == "active"
                                && cws
                                    .as_deref()
                                    .is_some_and(|p| workspaces_match(Some(p), Some(ws)))
                        })
                        .or_else(|| {
                            candidates.iter().find(|(_, _, cws)| {
                                cws.as_deref()
                                    .is_some_and(|p| workspaces_match(Some(p), Some(ws)))
                            })
                        })
                        .map(|(id, _, _)| *id)
                } else {
                    candidates
                        .iter()
                        .find(|(_, st, _)| st == "active")
                        .or_else(|| candidates.first())
                        .map(|(id, _, _)| *id)
                }
            }
        };

        let res = match target_id_opt {
            Some(target_id) => Self::start_chat_and_turn_tx(
                &tx,
                Some(target_id),
                "",
                Some(&clean_msg),
                workspace_path,
            )?,
            None if workspace_path.is_some() => {
                let derived = derive_short_chat_title(&clean_msg, "Novo chat");
                Self::start_chat_and_turn_tx(&tx, None, &derived, Some(&clean_msg), workspace_path)?
            }
            None => {
                return Err(anyhow::anyhow!(
                    "Nenhum chat existente encontrado. Chame start_chat uma vez para iniciar a conversa."
                ));
            }
        };
        tx.commit()?;
        Ok(res)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn finish_chat_session(
        &self,
        session_id: Option<i64>,
        summary: Option<&str>,
    ) -> anyhow::Result<ChatSession> {
        let (session, _) = self.finish_chat_turn(session_id, None, summary)?;
        Ok(session)
    }

    pub fn finish_chat_turn(
        &self,
        session_id: Option<i64>,
        turn_id: Option<i64>,
        summary: Option<&str>,
    ) -> anyhow::Result<(ChatSession, Option<ChatTurn>)> {
        let now = Utc::now().to_rfc3339();
        let clean_summary = summary
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_chars(s, 8_000));
        let mut conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let tx = conn.transaction()?;

        let target_id: Option<i64> = match session_id {
            Some(id) => Some(id),
            None => tx
                .query_row(
                    "SELECT id FROM chat_sessions WHERE status = 'active' ORDER BY id DESC LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .optional()?,
        };

        let Some(id) = target_id else {
            return Err(anyhow::anyhow!(
                "Nenhum chat/sessao ativo encontrado. Chame start_chat ou start_turn antes de finalizar."
            ));
        };

        let updated = tx.execute(
            "UPDATE chat_sessions
             SET status = 'completed',
                 ended_at = COALESCE(ended_at, ?1),
                 summary = COALESCE(?2, summary)
             WHERE id = ?3",
            params![now, clean_summary, id],
        )?;
        if updated == 0 {
            return Err(anyhow::anyhow!("Chat/sessao #{id} nao encontrado."));
        }

        let resolved_turn_id: Option<i64> = match turn_id {
            Some(tid) => Some(tid),
            None => tx
                .query_row(
                    "SELECT id FROM chat_turns WHERE chat_session_id = ?1 AND status = 'active' ORDER BY id DESC LIMIT 1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?
                .or_else(|| {
                    tx.query_row(
                        "SELECT id FROM chat_turns WHERE chat_session_id = ?1 ORDER BY id DESC LIMIT 1",
                        params![id],
                        |row| row.get(0),
                    )
                    .optional()
                    .ok()
                    .flatten()
                }),
        };

        if let Some(tid) = resolved_turn_id {
            tx.execute(
                "UPDATE chat_turns
                 SET status = 'completed',
                     ended_at = COALESCE(ended_at, ?1),
                     summary = COALESCE(?2, summary)
                 WHERE id = ?3 AND chat_session_id = ?4",
                params![now, clean_summary, tid, id],
            )?;
        }

        let session = tx.query_row(
            "SELECT id, title, workspace_path, started_at, ended_at, status, summary
             FROM chat_sessions WHERE id = ?1",
            params![id],
            row_to_chat_session,
        )?;
        let turn = match resolved_turn_id {
            Some(tid) => tx
                .query_row(
                    "SELECT id, chat_session_id, message, started_at, ended_at, status, summary
                     FROM chat_turns WHERE id = ?1 AND chat_session_id = ?2",
                    params![tid, id],
                    row_to_chat_turn,
                )
                .optional()?,
            None => None,
        };
        tx.commit()?;
        Ok((session, turn))
    }

    pub fn rename_chat_session(&self, chat_id: i64, title: &str) -> anyhow::Result<()> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Err(anyhow::anyhow!("O titulo do chat nao pode ficar vazio."));
        }
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        conn.execute(
            "UPDATE chat_sessions SET title = ?1 WHERE id = ?2",
            params![truncate_chars(trimmed, 200), chat_id],
        )?;
        Ok(())
    }

    pub fn delete_chat_session(&self, chat_id: i64) -> anyhow::Result<()> {
        let mut conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM turn_file_backups
             WHERE turn_id IN (SELECT id FROM chat_turns WHERE chat_session_id = ?1)",
            params![chat_id],
        )?;
        tx.execute(
            "DELETE FROM audit_logs WHERE chat_session_id = ?1",
            params![chat_id],
        )?;
        tx.execute(
            "DELETE FROM chat_turns WHERE chat_session_id = ?1",
            params![chat_id],
        )?;
        tx.execute("DELETE FROM chat_sessions WHERE id = ?1", params![chat_id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn get_active_turn_id_for_session(&self, chat_id: i64) -> anyhow::Result<Option<i64>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        conn.query_row(
            "SELECT id FROM chat_turns WHERE chat_session_id = ?1 AND status = 'active' ORDER BY id DESC LIMIT 1",
            params![chat_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_active_turn_id_for_workspace(
        &self,
        workspace_path: Option<&str>,
    ) -> anyhow::Result<Option<i64>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let (_, active_turn_id) = resolve_active_chat_and_turn_ids(&conn, workspace_path)?;
        Ok(active_turn_id)
    }

    pub fn get_turn_workspace_path(&self, turn_id: i64) -> anyhow::Result<Option<String>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        conn.query_row(
            "SELECT cs.workspace_path
             FROM chat_turns ct
             JOIN chat_sessions cs ON cs.id = ct.chat_session_id
             WHERE ct.id = ?1",
            params![turn_id],
            |row| row.get(0),
        )
        .optional()
        .map(|opt| opt.flatten())
        .map_err(Into::into)
    }

    pub fn save_turn_file_backup_once(
        &self,
        turn_id: i64,
        file_path: &str,
        existed: bool,
        old_content: Option<&[u8]>,
    ) -> anyhow::Result<()> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        conn.execute(
            "INSERT OR IGNORE INTO turn_file_backups (turn_id, file_path, existed, old_content)
             VALUES (?1, ?2, ?3, ?4)",
            params![turn_id, file_path, if existed { 1 } else { 0 }, old_content],
        )?;
        Ok(())
    }

    pub fn list_reversible_turn_ids(&self) -> anyhow::Result<Vec<i64>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let mut stmt = conn.prepare(
            "SELECT DISTINCT turn_id FROM turn_file_backups ORDER BY turn_id DESC",
        )?;
        let rows = stmt
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    #[allow(clippy::type_complexity)]
    pub fn list_turn_file_backups(
        &self,
        turn_id: i64,
    ) -> anyhow::Result<Vec<(i64, String, bool, Option<Vec<u8>>)>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let mut stmt = conn.prepare(
            "SELECT id, file_path, existed, old_content
             FROM turn_file_backups
             WHERE turn_id = ?1
             ORDER BY id DESC",
        )?;
        let rows = stmt
            .query_map(params![turn_id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)? != 0,
                    row.get::<_, Option<Vec<u8>>>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn delete_turn_file_backup(&self, backup_id: i64) -> anyhow::Result<()> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        conn.execute(
            "DELETE FROM turn_file_backups WHERE id = ?1",
            params![backup_id],
        )?;
        Ok(())
    }

    pub fn update_turn_file_backup_after_sha(
        &self,
        turn_id: i64,
        file_path: &str,
        after_sha256: Option<&str>,
    ) -> anyhow::Result<()> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        conn.execute(
            "UPDATE turn_file_backups SET after_sha256 = ?1 WHERE turn_id = ?2 AND file_path = ?3",
            params![after_sha256, turn_id, file_path],
        )?;
        Ok(())
    }

    #[allow(clippy::type_complexity)]
    pub fn list_turn_file_backups_with_after(
        &self,
        turn_id: i64,
    ) -> anyhow::Result<Vec<(i64, String, bool, Option<Vec<u8>>, Option<String>)>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let mut stmt = conn.prepare(
            "SELECT id, file_path, existed, old_content, after_sha256
             FROM turn_file_backups
             WHERE turn_id = ?1
             ORDER BY id DESC",
        )?;
        let rows = stmt
            .query_map(params![turn_id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)? != 0,
                    row.get::<_, Option<Vec<u8>>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn delete_turn_file_backups_for_turn(&self, turn_id: i64) -> anyhow::Result<()> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        conn.execute(
            "DELETE FROM turn_file_backups WHERE turn_id = ?1",
            params![turn_id],
        )?;
        Ok(())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[allow(clippy::type_complexity)]
    pub fn take_turn_file_backups(
        &self,
        turn_id: i64,
    ) -> anyhow::Result<Vec<(String, bool, Option<Vec<u8>>)>> {
        let mut conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let tx = conn.transaction()?;
        let rows = {
            let mut stmt = tx.prepare(
                "SELECT file_path, existed, old_content
                 FROM turn_file_backups
                 WHERE turn_id = ?1
                 ORDER BY id DESC",
            )?;
            let mapped = stmt
                .query_map(params![turn_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)? != 0,
                        row.get::<_, Option<Vec<u8>>>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            mapped
        };
        tx.execute(
            "DELETE FROM turn_file_backups WHERE turn_id = ?1",
            params![turn_id],
        )?;
        tx.commit()?;
        Ok(rows)
    }

    pub fn list_chat_sessions(&self, limit: usize) -> anyhow::Result<Vec<ChatSession>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let mut stmt = conn.prepare(
            "SELECT id, title, workspace_path, started_at, ended_at, status, summary
             FROM chat_sessions ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], row_to_chat_session)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn list_chat_turns(&self, limit: usize) -> anyhow::Result<Vec<ChatTurn>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let mut stmt = conn.prepare(
            "SELECT id, chat_session_id, message, started_at, ended_at, status, summary
             FROM chat_turns ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], row_to_chat_turn)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_audit(
        &self,
        tool_name: &str,
        workspace_path: Option<&str>,
        summary: &str,
        risk_level: &str,
        decision: &str,
        status: &str,
        duration_ms: i64,
        request_preview: &str,
        response_preview: &str,
    ) -> anyhow::Result<()> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let (active_chat_id, active_turn_id) =
            resolve_active_chat_and_turn_ids(&conn, workspace_path)?;
        let req_limit = if tool_name == "apply_patch" {
            512_000
        } else {
            8_000
        };
        conn.execute(
            "INSERT INTO audit_logs
             (created_at, tool_name, workspace_path, summary, risk_level, decision, status, duration_ms, request_preview, response_preview, chat_session_id, chat_turn_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                Utc::now().to_rfc3339(),
                tool_name,
                workspace_path,
                summary,
                risk_level,
                decision,
                status,
                duration_ms,
                truncate_chars(request_preview, req_limit),
                truncate_chars(response_preview, 8_000),
                active_chat_id,
                active_turn_id,
            ],
        )?;
        Ok(())
    }

    pub fn list_audit_logs(&self, limit: usize) -> anyhow::Result<Vec<AuditEntry>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let mut stmt = conn.prepare(
            "SELECT id, created_at, tool_name, workspace_path, summary, risk_level, decision, status, duration_ms, request_preview, response_preview, chat_session_id, chat_turn_id
             FROM audit_logs ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], row_to_audit_entry)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn list_audit_logs_before(
        &self,
        before_id: i64,
        limit: usize,
    ) -> anyhow::Result<AuditLogPage> {
        let bounded = limit.clamp(1, 200);
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let total_count: i64 =
            conn.query_row("SELECT COUNT(*) FROM audit_logs", [], |row| row.get(0))?;
        let mut stmt = conn.prepare(
            "SELECT id, created_at, tool_name, workspace_path, summary, risk_level, decision, status, duration_ms, request_preview, response_preview, chat_session_id, chat_turn_id
             FROM audit_logs WHERE id < ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let mut items = stmt
            .query_map(params![before_id, (bounded + 1) as i64], row_to_audit_entry)?
            .collect::<Result<Vec<_>, _>>()?;
        let has_more = items.len() > bounded;
        if has_more {
            items.truncate(bounded);
        }
        Ok(AuditLogPage {
            items,
            has_more,
            total_count: total_count.max(0) as usize,
        })
    }

    pub fn count_audit_logs(&self) -> anyhow::Result<usize> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let count: i64 =
            conn.query_row("SELECT COUNT(*) FROM audit_logs", [], |row| row.get(0))?;
        Ok(count.max(0) as usize)
    }

    pub fn clear_audit_logs(&self) -> anyhow::Result<()> {
        let mut conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM turn_file_backups", [])?;
        tx.execute("DELETE FROM audit_logs", [])?;
        tx.execute("DELETE FROM chat_turns", [])?;
        tx.execute("DELETE FROM chat_sessions", [])?;
        tx.execute("DELETE FROM approvals WHERE status != 'pending'", [])?;
        tx.commit()?;
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;");
        Ok(())
    }

    pub fn upsert_managed_process(
        &self,
        pid: u32,
        create_time_100ns: i64,
        workspace_key: Option<&str>,
        label: Option<&str>,
        cmd: &str,
    ) -> anyhow::Result<()> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO managed_processes (pid, create_time_100ns, workspace_key, label, cmd, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(pid) DO UPDATE SET
                 create_time_100ns = excluded.create_time_100ns,
                 workspace_key = excluded.workspace_key,
                 label = excluded.label,
                 cmd = excluded.cmd,
                 created_at = excluded.created_at",
            params![pid as i64, create_time_100ns, workspace_key, label, cmd, now],
        )?;
        Ok(())
    }

    pub fn remove_managed_process(&self, pid: u32) -> anyhow::Result<()> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        conn.execute("DELETE FROM managed_processes WHERE pid = ?1", params![pid as i64])?;
        Ok(())
    }

    pub fn list_managed_processes(
        &self,
    ) -> anyhow::Result<Vec<(u32, i64, Option<String>, Option<String>, String)>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let mut stmt = conn.prepare(
            "SELECT pid, create_time_100ns, workspace_key, label, cmd
             FROM managed_processes ORDER BY created_at DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)? as u32,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn storage_stats(&self, finished_pty_count: usize) -> anyhow::Result<StorageStats> {
        self.storage_stats_with_temp(finished_pty_count, &std::env::temp_dir(), 300)
    }

    pub(crate) fn storage_stats_with_temp(
        &self,
        finished_pty_count: usize,
        temp_root: &Path,
        min_temp_age_secs: u64,
    ) -> anyhow::Result<StorageStats> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let audit_count: i64 =
            conn.query_row("SELECT COUNT(*) FROM audit_logs", [], |r| r.get(0))?;
        let chat_count: i64 =
            conn.query_row("SELECT COUNT(*) FROM chat_sessions", [], |r| r.get(0))?;
        let completed_chat_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM chat_sessions WHERE status != 'active'",
            [],
            |r| r.get(0),
        )?;
        let resolved_approvals_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM approvals WHERE status != 'pending'",
            [],
            |r| r.get(0),
        )?;
        let context_entries_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM project_context", [], |r| r.get(0))
            .unwrap_or(0);
        drop(conn);

        let mut db_bytes = std::fs::metadata(&self.db_path)
            .map(|m| m.len())
            .unwrap_or(0);
        for suffix in ["-wal", "-shm"] {
            let sidecar = PathBuf::from(format!("{}{}", self.db_path.display(), suffix));
            db_bytes += std::fs::metadata(&sidecar).map(|m| m.len()).unwrap_or(0);
        }

        let (temp_dir_count, temp_bytes) = scan_orphaned_temp_dirs(temp_root, min_temp_age_secs, false);

        Ok(StorageStats {
            db_path: self.db_path.display().to_string(),
            db_bytes,
            audit_count: audit_count.max(0) as usize,
            chat_count: chat_count.max(0) as usize,
            completed_chat_count: completed_chat_count.max(0) as usize,
            resolved_approvals_count: resolved_approvals_count.max(0) as usize,
            temp_dir_count,
            temp_bytes,
            finished_pty_count,
            context_entries_count: context_entries_count.max(0) as usize,
        })
    }

    pub fn clean_storage_scope(&self, scope: &str, temp_root: &Path) -> anyhow::Result<()> {
        self.clean_storage_scope_with_age(scope, temp_root, 300)
    }

    pub(crate) fn clean_storage_scope_with_age(
        &self,
        scope: &str,
        temp_root: &Path,
        min_temp_age_secs: u64,
    ) -> anyhow::Result<()> {
        let _ = scan_orphaned_temp_dirs(temp_root, min_temp_age_secs, true);
        let mut conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let tx = conn.transaction()?;
        match scope {
            "completed_chats" => {
                tx.execute(
                    "DELETE FROM turn_file_backups
                     WHERE turn_id IN (
                         SELECT id FROM chat_turns
                         WHERE chat_session_id IN (SELECT id FROM chat_sessions WHERE status != 'active')
                     )",
                    [],
                )?;
                tx.execute(
                    "DELETE FROM audit_logs
                     WHERE chat_session_id IN (SELECT id FROM chat_sessions WHERE status != 'active')",
                    [],
                )?;
                tx.execute(
                    "DELETE FROM chat_turns
                     WHERE chat_session_id IN (SELECT id FROM chat_sessions WHERE status != 'active')",
                    [],
                )?;
                tx.execute("DELETE FROM chat_sessions WHERE status != 'active'", [])?;
                tx.execute("DELETE FROM approvals WHERE status != 'pending'", [])?;
            }
            "all_history" => {
                tx.execute("DELETE FROM turn_file_backups", [])?;
                tx.execute("DELETE FROM audit_logs", [])?;
                tx.execute("DELETE FROM chat_turns", [])?;
                tx.execute("DELETE FROM chat_sessions", [])?;
                tx.execute("DELETE FROM approvals WHERE status != 'pending'", [])?;
            }
            _ => {
                // "cache_and_temp": non-destructive compaction + resolved approval history purge
                tx.execute("DELETE FROM approvals WHERE status != 'pending'", [])?;
            }
        }
        tx.commit()?;
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;");
        Ok(())
    }

    pub fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> anyhow::Result<T>) -> anyhow::Result<T> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        f(&conn)
    }

    pub fn with_conn_mut<T>(&self, f: impl FnOnce(&mut Connection) -> anyhow::Result<T>) -> anyhow::Result<T> {
        let mut conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        f(&mut conn)
    }
}

fn resolve_active_chat_and_turn_ids(
    conn: &Connection,
    workspace_path: Option<&str>,
) -> anyhow::Result<(Option<i64>, Option<i64>)> {
    let active_chat_id: Option<i64> = {
        let mut stmt = conn.prepare(
            "SELECT id, workspace_path FROM chat_sessions WHERE status = 'active' ORDER BY id DESC",
        )?;
        let actives = stmt
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(ws) = workspace_path {
            actives
                .iter()
                .find(|(_, cws)| {
                    cws.as_deref()
                        .is_some_and(|p| workspaces_match(Some(p), Some(ws)))
                })
                .or_else(|| actives.iter().find(|(_, cws)| cws.is_none()))
                .map(|(id, _)| *id)
        } else {
            actives.first().map(|(id, _)| *id)
        }
    };
    let active_turn_id: Option<i64> = match active_chat_id {
        Some(cid) => conn
            .query_row(
                "SELECT id FROM chat_turns WHERE chat_session_id = ?1 AND status = 'active' ORDER BY id DESC LIMIT 1",
                params![cid],
                |row| row.get(0),
            )
            .optional()?,
        None => None,
    };
    Ok((active_chat_id, active_turn_id))
}

fn dir_size_bytes(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| dir_size_bytes(&entry.path()))
        .sum()
}

fn scan_orphaned_temp_dirs(temp_root: &Path, min_age_secs: u64, delete: bool) -> (usize, u64) {
    let Ok(entries) = std::fs::read_dir(temp_root) else {
        return (0, 0);
    };
    let now = std::time::SystemTime::now();
    let mut count = 0usize;
    let mut bytes = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("gpt_code_edge_") && !name_str.starts_with("gpt-code-edge-") {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        if min_age_secs > 0 {
            let Ok(modified) = meta.modified() else {
                continue;
            };
            let Ok(age) = now.duration_since(modified) else {
                continue;
            };
            if age.as_secs() < min_age_secs {
                continue;
            }
        }
        count += 1;
        bytes += dir_size_bytes(&path);
        if delete {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
    (count, bytes)
}

fn row_to_chat_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChatSession> {
    Ok(ChatSession {
        id: row.get(0)?,
        title: row.get(1)?,
        workspace_path: row.get(2)?,
        started_at: row.get(3)?,
        ended_at: row.get(4)?,
        status: row.get(5)?,
        summary: row.get(6)?,
    })
}

fn row_to_chat_turn(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChatTurn> {
    Ok(ChatTurn {
        id: row.get(0)?,
        chat_session_id: row.get(1)?,
        message: row.get(2)?,
        started_at: row.get(3)?,
        ended_at: row.get(4)?,
        status: row.get(5)?,
        summary: row.get(6)?,
    })
}

fn row_to_audit_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<AuditEntry> {
    Ok(AuditEntry {
        id: row.get(0)?,
        created_at: row.get(1)?,
        tool_name: row.get(2)?,
        workspace_path: row.get(3)?,
        summary: row.get(4)?,
        risk_level: row.get(5)?,
        decision: row.get(6)?,
        status: row.get(7)?,
        duration_ms: row.get(8)?,
        request_preview: row.get(9)?,
        response_preview: row.get(10)?,
        chat_session_id: row.get(11)?,
        chat_turn_id: row.get(12)?,
    })
}

pub fn generate_capability_token() -> anyhow::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("RNG falhou: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("\n...[truncado]");
        out
    }
}

pub(crate) fn normalize_workspace_key(path: &str) -> String {
    let trimmed = path.trim();
    let normalized = if let Some(rest) = trimmed.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        trimmed.to_string()
    };
    normalized.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

pub(crate) fn workspaces_match(a: Option<&str>, b: Option<&str>) -> bool {
    match (a.map(normalize_workspace_key), b.map(normalize_workspace_key)) {
        (Some(x), Some(y)) if !x.is_empty() && !y.is_empty() => x == y,
        (None, _) | (_, None) => true,
        _ => false,
    }
}

pub(crate) fn derive_short_chat_title(message: &str, fallback: &str) -> String {
    let words: Vec<&str> = message
        .split_whitespace()
        .filter(|w| !w.is_empty())
        .take(5)
        .collect();
    if words.is_empty() {
        let fb = fallback.trim();
        if fb.is_empty() {
            "Novo chat".to_string()
        } else {
            truncate_chars(fb, 60)
        }
    } else {
        truncate_chars(&words.join(" "), 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static DB_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDbGuard(PathBuf);

    impl TempDbGuard {
        fn new() -> Self {
            let n = DB_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "gpt_code_db_{}_{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDbGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn initializes_defaults_in_wal_mode_and_claims_approval_once() {
        let guard = TempDbGuard::new();
        let db_path = guard.0.join("state.db");
        let db = Database::open(&db_path).unwrap();

        assert_eq!(db.approval_mode().unwrap(), ApprovalMode::Default);
        assert!(db.is_armed().unwrap());
        let token = db.capability_token().unwrap();
        assert!(token.len() >= 40);

        {
            let conn = db.conn.lock().unwrap();
            let mode: String = conn
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .unwrap();
            assert_eq!(mode.to_lowercase(), "wal");
        }

        let pending = db
            .create_approval("exec_command", "Rodar npm build", "{}", "medium")
            .unwrap();
        assert_eq!(pending.status, "pending");
        assert!(db.claim_approved_action(pending.id).unwrap().is_none());

        let resolved = db.resolve_approval(pending.id, true).unwrap().unwrap();
        assert_eq!(resolved.status, "approved");

        let claimed_first = db.claim_approved_action(pending.id).unwrap();
        assert!(claimed_first.is_some());
        assert_eq!(claimed_first.unwrap().status, "executed");

        // Second claim must fail so an approved command or patch executes at most once.
        assert!(db.claim_approved_action(pending.id).unwrap().is_none());
    }

    #[test]
    fn paginates_audit_logs_by_cursor_without_gaps_or_duplicates() {
        let guard = TempDbGuard::new();
        let db_path = guard.0.join("state_paging.db");
        let db = Database::open(&db_path).unwrap();

        for idx in 1..=7 {
            db.record_audit(
                "read_file",
                Some("C:/repo"),
                &format!("Leitura {idx}"),
                "low",
                "auto_approved",
                "ok",
                idx as i64,
                "{}",
                "ok",
            )
            .unwrap();
        }

        assert_eq!(db.count_audit_logs().unwrap(), 7);

        let latest = db.list_audit_logs(3).unwrap();
        assert_eq!(latest.iter().map(|e| e.id).collect::<Vec<_>>(), vec![7, 6, 5]);

        let page2 = db.list_audit_logs_before(5, 3).unwrap();
        assert_eq!(page2.total_count, 7);
        assert!(page2.has_more);
        assert_eq!(page2.items.iter().map(|e| e.id).collect::<Vec<_>>(), vec![4, 3, 2]);

        let page3 = db.list_audit_logs_before(2, 3).unwrap();
        assert_eq!(page3.total_count, 7);
        assert!(!page3.has_more);
        assert_eq!(page3.items.iter().map(|e| e.id).collect::<Vec<_>>(), vec![1]);

        let empty_page = db.list_audit_logs_before(1, 3).unwrap();
        assert!(!empty_page.has_more);
        assert!(empty_page.items.is_empty());
    }

    #[test]
    fn chat_sessions_link_audit_entries_and_close_previous_cleanly() {
        let guard = TempDbGuard::new();
        let db_path = guard.0.join("state_chats.db");
        let db = Database::open(&db_path).unwrap();

        let s1 = db
            .start_chat_session("Corrigir bug DevTools", Some("C:/repo"))
            .unwrap();
        assert_eq!(s1.status, "active");
        assert!(s1.ended_at.is_none());

        db.record_audit(
            "read_file",
            Some("C:/repo"),
            "Ler browser_tool.rs",
            "low",
            "auto_approved",
            "ok",
            12,
            "{}",
            "ok",
        )
        .unwrap();

        let s2 = db
            .start_chat_session("Nova secao desktop", Some("C:/repo"))
            .unwrap();
        assert_ne!(s2.id, s1.id);

        db.record_audit(
            "list_dir",
            Some("C:/repo"),
            "Listar src-tauri",
            "low",
            "auto_approved",
            "ok",
            5,
            "{}",
            "ok",
        )
        .unwrap();

        let finished = db
            .finish_chat_session(None, Some("Concluido com testes"))
            .unwrap();
        assert_eq!(finished.id, s2.id);
        assert_eq!(finished.status, "completed");
        assert!(finished.ended_at.is_some());
        assert_eq!(finished.summary.as_deref(), Some("Concluido com testes"));

        // Reusing session_id reopens the same sidebar chat entry without creating a duplicate row.
        let resumed = db
            .start_or_resume_chat_session(Some(s2.id), "Nova secao desktop", Some("C:/repo"))
            .unwrap();
        assert_eq!(resumed.id, s2.id);
        assert_eq!(resumed.status, "active");
        assert!(resumed.ended_at.is_none());

        let sessions = db.list_chat_sessions(10).unwrap();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, s2.id);
        assert_eq!(sessions[1].id, s1.id);
        assert_eq!(sessions[1].status, "completed");

        let logs = db.list_audit_logs(10).unwrap();
        assert_eq!(logs[0].chat_session_id, Some(s2.id));
        assert_eq!(logs[1].chat_session_id, Some(s1.id));

        db.clear_audit_logs().unwrap();
        assert!(db.list_chat_sessions(10).unwrap().is_empty());
        assert_eq!(db.count_audit_logs().unwrap(), 0);
    }

    #[test]
    fn start_turn_keeps_single_chat_and_apply_patch_keeps_large_diff() {
        let guard = TempDbGuard::new();
        let db_path = guard.0.join("state_turns.db");
        let db = Database::open(&db_path).unwrap();

        let (chat, turn1) = db
            .start_chat_and_turn(
                None,
                "Pagoda voxel",
                Some("Recriar projeto anterior como pagoda flutuante voxel"),
                Some("C:/Teste"),
            )
            .unwrap();
        assert_eq!(chat.title, "Pagoda voxel");
        assert_eq!(turn1.chat_session_id, chat.id);

        let large_patch = format!("+++ b/big.ts\n{}", "+const x = 1;\n".repeat(1500));
        assert!(large_patch.len() > 15_000);
        db.record_audit(
            "apply_patch",
            Some("C:/Teste"),
            "Aplicar patch em C:/Teste",
            "low",
            "auto_allow",
            "ok",
            45,
            &large_patch,
            "Atualizado",
        )
        .unwrap();

        db.finish_chat_turn(Some(chat.id), Some(turn1.id), Some("Pagoda pronta"))
            .unwrap();

        let (same_chat, turn2) = db
            .start_turn(
                Some(chat.id),
                "Conte quantas linhas foram alteradas no total",
                Some("C:/Teste"),
            )
            .unwrap();
        assert_eq!(same_chat.id, chat.id);
        assert_ne!(turn2.id, turn1.id);
        assert_eq!(turn2.chat_session_id, chat.id);

        db.record_audit(
            "exec_command",
            Some("C:/Teste"),
            "git diff --numstat",
            "low",
            "auto_allow",
            "ok",
            12,
            "git diff --numstat",
            "717 insertions",
        )
        .unwrap();

        let sessions = db.list_chat_sessions(10).unwrap();
        assert_eq!(sessions.len(), 1);

        let turns = db.list_chat_turns(10).unwrap();
        assert_eq!(turns.len(), 2);

        let logs = db.list_audit_logs(10).unwrap();
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].chat_turn_id, Some(turn2.id));
        assert_eq!(logs[1].chat_turn_id, Some(turn1.id));
        assert_eq!(logs[1].request_preview.len(), large_patch.len());

        db.rename_chat_session(chat.id, "Pagoda Voxel 3D").unwrap();
        assert_eq!(db.list_chat_sessions(10).unwrap()[0].title, "Pagoda Voxel 3D");

        db.delete_chat_session(chat.id).unwrap();
        assert!(db.list_chat_sessions(10).unwrap().is_empty());
        assert!(db.list_chat_turns(10).unwrap().is_empty());
        assert!(db.list_audit_logs(10).unwrap().is_empty());
    }

    #[test]
    fn switching_workspace_keeps_previous_chat_in_original_folder_and_never_moves_history() {
        let guard = TempDbGuard::new();
        let db_path = guard.0.join("state_multi_ws.db");
        let db = Database::open(&db_path).unwrap();

        let (chat_a, turn_a1) = db
            .start_chat_and_turn(
                None,
                "App Pagoda",
                Some("Criar cena inicial"),
                Some("C:\\Users\\Dev\\PastaA"),
            )
            .unwrap();
        db.record_audit(
            "apply_patch",
            Some("C:\\Users\\Dev\\PastaA"),
            "Atualizar PastaA",
            "low",
            "auto_allow",
            "ok",
            15,
            "+const a = 1;",
            "ok",
        )
        .unwrap();
        db.finish_chat_turn(Some(chat_a.id), Some(turn_a1.id), Some("Pronto em PastaA"))
            .unwrap();

        // Even if the caller accidentally reuses chat_a.id while working in PastaB,
        // PastaA's chat must NEVER move out of PastaA.
        let (chat_b, _turn_b1) = db
            .start_chat_and_turn(
                Some(chat_a.id),
                "Projeto API",
                Some("Criar servidor em PastaB"),
                Some("C:/Users/Dev/PastaB"),
            )
            .unwrap();
        assert_ne!(chat_b.id, chat_a.id);
        assert_eq!(chat_b.workspace_path.as_deref(), Some("C:/Users/Dev/PastaB"));

        let saved_a = db.get_chat_session(chat_a.id).unwrap().unwrap();
        assert_eq!(
            saved_a.workspace_path.as_deref(),
            Some("C:\\Users\\Dev\\PastaA")
        );

        // Even start_turn with chat_id = chat_a.id targeting PastaC must fork into PastaC,
        // keeping chat_a in PastaA intact!
        let (chat_c, _) = db
            .start_turn(
                Some(chat_a.id),
                "Adicionar testes unitarios no repo C",
                Some("C:/Users/Dev/PastaC"),
            )
            .unwrap();
        assert_ne!(chat_c.id, chat_a.id);
        assert_ne!(chat_c.id, chat_b.id);
        assert_eq!(chat_c.workspace_path.as_deref(), Some("C:/Users/Dev/PastaC"));

        let sessions = db.list_chat_sessions(10).unwrap();
        assert_eq!(sessions.len(), 3);
        let saved_a_after = db.get_chat_session(chat_a.id).unwrap().unwrap();
        assert_eq!(
            saved_a_after.workspace_path.as_deref(),
            Some("C:\\Users\\Dev\\PastaA")
        );
    }

    #[test]
    fn storage_stats_and_selective_cleanup_reclaim_waste_safely() {
        let guard = TempDbGuard::new();
        let db_path = guard.0.join("state_storage.db");
        let db = Database::open(&db_path).unwrap();

        let (c1, t1) = db
            .start_chat_and_turn(None, "Concluido", Some("Passo 1"), Some("C:/Repo"))
            .unwrap();
        db.finish_chat_turn(Some(c1.id), Some(t1.id), Some("Feito"))
            .unwrap();
        let (_c2, _) = db
            .start_chat_and_turn(None, "Ativo", Some("Passo 2"), Some("C:/Repo"))
            .unwrap();
        let ap = db
            .create_approval("exec_command", "echo ok", "{}", "low")
            .unwrap();
        db.resolve_approval(ap.id, true).unwrap();

        let fake_temp_root = guard.0.join("temp_root");
        let stale_edge = fake_temp_root.join("gpt_code_edge_9999_1");
        std::fs::create_dir_all(&stale_edge).unwrap();
        std::fs::write(stale_edge.join("Cache.bin"), vec![1u8; 4096]).unwrap();

        let stats = db.storage_stats_with_temp(2, &fake_temp_root, 0).unwrap();
        assert_eq!(stats.chat_count, 2);
        assert_eq!(stats.completed_chat_count, 1);
        assert_eq!(stats.resolved_approvals_count, 1);
        assert_eq!(stats.temp_dir_count, 1);
        assert_eq!(stats.temp_bytes, 4096);
        assert_eq!(stats.finished_pty_count, 2);

        db.clean_storage_scope_with_age("cache_and_temp", &fake_temp_root, 0)
            .unwrap();
        let after_cache = db.storage_stats_with_temp(0, &fake_temp_root, 0).unwrap();
        assert_eq!(after_cache.temp_dir_count, 0);
        assert_eq!(after_cache.resolved_approvals_count, 0);
        assert_eq!(after_cache.chat_count, 2);

        db.clean_storage_scope_with_age("completed_chats", &fake_temp_root, 0)
            .unwrap();
        let after_completed = db.storage_stats_with_temp(0, &fake_temp_root, 0).unwrap();
        assert_eq!(after_completed.chat_count, 1);
        assert_eq!(after_completed.completed_chat_count, 0);

        db.clean_storage_scope_with_age("all_history", &fake_temp_root, 0)
            .unwrap();
        let after_all = db.storage_stats_with_temp(0, &fake_temp_root, 0).unwrap();
        assert_eq!(after_all.chat_count, 0);
        assert_eq!(after_all.audit_count, 0);
    }

    #[test]
    fn approved_prefixes_and_turn_file_backups_persist_cleanly() {
        let guard = TempDbGuard::new();
        let db_path = guard.0.join("state_codex_upgrades.db");
        let db = Database::open(&db_path).unwrap();

        let v0 = db.meta_version();
        assert!(db.list_approved_prefixes().unwrap().is_empty());

        db.add_approved_prefix("  Pnpm   Test ").unwrap();
        assert_eq!(db.list_approved_prefixes().unwrap(), vec!["pnpm test"]);
        let v1 = db.meta_version();
        assert!(v1 > v0);

        // Duplicate prefix does not duplicate entry or bump meta_version
        db.add_approved_prefix("pnpm test").unwrap();
        assert_eq!(db.list_approved_prefixes().unwrap(), vec!["pnpm test"]);
        assert_eq!(db.meta_version(), v1);

        db.add_approved_prefix("npm run").unwrap();
        assert_eq!(
            db.list_approved_prefixes().unwrap(),
            vec!["pnpm test", "npm run"]
        );

        let (chat, turn) = db
            .start_chat_and_turn(None, "Backup Test", Some("Editar arquivos"), Some("C:/Repo"))
            .unwrap();
        assert_eq!(
            db.get_active_turn_id_for_session(chat.id).unwrap(),
            Some(turn.id)
        );

        // First backup wins (INSERT OR IGNORE)
        db.save_turn_file_backup_once(turn.id, "C:/Repo/a.rs", true, Some(b"orig"))
            .unwrap();
        db.save_turn_file_backup_once(turn.id, "C:/Repo/a.rs", true, Some(b"second"))
            .unwrap();
        db.save_turn_file_backup_once(turn.id, "C:/Repo/new.rs", false, None)
            .unwrap();

        assert_eq!(db.list_reversible_turn_ids().unwrap(), vec![turn.id]);

        let taken = db.take_turn_file_backups(turn.id).unwrap();
        assert_eq!(taken.len(), 2);
        assert!(taken
            .iter()
            .any(|(p, ex, bytes)| p == "C:/Repo/a.rs" && *ex && bytes.as_deref() == Some(b"orig".as_slice())));
        assert!(taken
            .iter()
            .any(|(p, ex, bytes)| p == "C:/Repo/new.rs" && !*ex && bytes.is_none()));
        assert!(db.list_reversible_turn_ids().unwrap().is_empty());
    }

    #[test]
    fn finish_chat_turn_preserves_long_markdown_summary() {
        let guard = TempDbGuard::new();
        let db_path = guard.0.join("state_long_summary.db");
        let db = Database::open(&db_path).unwrap();

        let (chat, turn) = db
            .start_chat_and_turn(None, "Markdown", Some("Gerar resumo"), Some("C:/Repo"))
            .unwrap();

        let long_md = format!(
            "### Resumo\n\n- **Arquivo**: `src/App.tsx`\n{}\n",
            "- Item detalhado com `codigo` e **negrito**.\n".repeat(60)
        );
        assert!(long_md.chars().count() > 2000);
        assert!(long_md.chars().count() < 8000);

        let (finished_chat, finished_turn) = db
            .finish_chat_turn(Some(chat.id), Some(turn.id), Some(&long_md))
            .unwrap();
        let expected = long_md.trim();
        assert_eq!(finished_chat.summary.as_deref(), Some(expected));
        assert_eq!(
            finished_turn.as_ref().and_then(|t| t.summary.as_deref()),
            Some(expected)
        );
    }

    #[test]
    fn cleanup_turn_isolation_active_invariant_and_single_approval() {
        let guard = TempDbGuard::new();
        let db = Database::open(&guard.0.join("state_hardening.db")).unwrap();
        db.add_workspace("C:/RepoWS1", "RepoWS1").unwrap();
        assert_eq!(
            db.list_workspaces().unwrap().iter().filter(|w| w.is_active).count(),
            1
        );
        assert!(db.set_active_workspace(999_999).is_err());
        assert_eq!(
            db.list_workspaces().unwrap().iter().filter(|w| w.is_active).count(),
            1
        );

        let (c1, t1) = db
            .start_chat_and_turn(None, "Chat1", Some("Req1"), Some("C:/RepoWS1"))
            .unwrap();
        let (c2, t2) = db
            .start_chat_and_turn(None, "Chat2", Some("Req2"), Some("C:/RepoWS1"))
            .unwrap();

        // Cross-session turn_id must not mutate t1 from c2.
        db.finish_chat_turn(Some(c2.id), Some(t1.id), Some("WrongSession"))
            .unwrap();
        let turns = db.list_chat_turns(20).unwrap();
        assert_eq!(
            turns.iter().find(|t| t.id == t1.id).unwrap().summary,
            None
        );

        db.finish_chat_turn(Some(c1.id), Some(t1.id), Some("Done1"))
            .unwrap();
        let (c3, t3) = db
            .start_chat_and_turn(None, "ActiveChat", Some("Req3"), Some("C:/RepoWS1"))
            .unwrap();

        let temp_root = guard.0.join("temps");
        let edge_tmp = temp_root.join("gpt-code-edge-fresh");
        std::fs::create_dir_all(&edge_tmp).unwrap();
        std::fs::write(edge_tmp.join("lock"), "1").unwrap();

        db.clean_storage_scope_with_age("completed_chats", &temp_root, 300)
            .unwrap();
        assert!(db.get_chat_session(c1.id).unwrap().is_none());
        assert!(db.get_chat_session(c2.id).unwrap().is_none());
        assert!(db.get_chat_session(c3.id).unwrap().is_some());
        let remaining_turns = db.list_chat_turns(20).unwrap();
        assert!(remaining_turns.iter().all(|t| t.id != t1.id && t.id != t2.id));
        assert!(remaining_turns.iter().any(|t| t.id == t3.id));
        assert!(edge_tmp.exists());

        db.clean_storage_scope_with_age("cache_and_temp", &temp_root, 0)
            .unwrap();
        assert!(!edge_tmp.exists());

        let ap = db
            .create_approval("exec_command", "echo 1", "{}", "low")
            .unwrap();
        assert!(db.resolve_approval(ap.id, true).unwrap().is_some());
        assert!(db.resolve_approval(ap.id, true).unwrap().is_none());
    }
}
