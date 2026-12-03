use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

use crate::db::{Database, normalize_workspace_key};

pub const VALID_CATEGORIES: &[&str] = &[
    "decisions",
    "structure",
    "goals",
    "tasks",
    "known_issues",
    "test_results",
    "conventions",
    "history",
    "session_summary",
    "continuity",
];

const MAX_ENTRY_CHARS: usize = 16_000;
const MAX_ENTRIES_PER_WORKSPACE: usize = 500;
const MAX_WORKSPACE_CONTENT_BYTES: usize = 2 * 1024 * 1024;
const MAX_HISTORY_PER_KEY: usize = 10;

#[derive(Debug, Clone, Serialize)]
pub struct ContextEntry {
    pub category: String,
    pub key: String,
    pub content: String,
    pub updated_at: String,
    #[serde(default)]
    pub version: i64,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub content_hash: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextHistoryEntry {
    pub category: String,
    pub key: String,
    pub version: i64,
    pub content: String,
    pub content_hash: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextQueryPage {
    pub entries: Vec<ContextEntry>,
    pub offset: usize,
    pub returned: usize,
    pub total_count: usize,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextCategoryCount {
    pub category: String,
    pub count: usize,
    pub latest_update: String,
}

pub fn validate_category(raw: &str) -> anyhow::Result<&'static str> {
    let norm = raw.trim().to_ascii_lowercase();
    for &cat in VALID_CATEGORIES {
        if cat == norm {
            return Ok(cat);
        }
    }
    Err(anyhow::anyhow!(
        "Categoria invalida '{}'. Use uma das categorias: {}.",
        raw,
        VALID_CATEGORIES.join(", ")
    ))
}

fn validate_key(raw: &str) -> anyhow::Result<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 160 {
        return Err(anyhow::anyhow!(
            "Chave 'key' invalida: deve ter entre 1 e 160 caracteres."
        ));
    }
    Ok((trimmed.to_string(), trimmed.to_ascii_lowercase()))
}

fn truncate_chars_preview(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.max(1);
    let end = text
        .char_indices()
        .nth(keep)
        .map(|(idx, _)| idx)
        .unwrap_or(text.len());
    format!("{} ... [truncated]", &text[..end])
}

fn archive_and_prune_history(
    tx: &rusqlite::Transaction<'_>,
    ws_key: &str,
    cat: &str,
    key_norm: &str,
    old_key: &str,
    old_version: i64,
    old_content: &str,
    old_hash: &str,
    old_updated_at: &str,
) -> anyhow::Result<()> {
    tx.execute(
        "INSERT INTO project_context_history
            (workspace_key, category, key_norm, entry_key, version, content, content_hash, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            ws_key,
            cat,
            key_norm,
            old_key,
            old_version,
            old_content,
            old_hash,
            old_updated_at,
        ],
    )?;
    tx.execute(
        "DELETE FROM project_context_history
         WHERE workspace_key = ?1 AND category = ?2 AND key_norm = ?3
           AND id NOT IN (
               SELECT id FROM project_context_history
               WHERE workspace_key = ?1 AND category = ?2 AND key_norm = ?3
               ORDER BY version DESC, id DESC
               LIMIT ?4
           )",
        params![ws_key, cat, key_norm, MAX_HISTORY_PER_KEY as i64],
    )?;
    Ok(())
}

pub fn list_categories(
    db: &Database,
    workspace_path: &str,
) -> anyhow::Result<Vec<ContextCategoryCount>> {
    let ws_key = normalize_workspace_key(workspace_path);
    db.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT category, COUNT(*), MAX(updated_at)
             FROM project_context
             WHERE workspace_key = ?1
             GROUP BY category
             ORDER BY category ASC",
        )?;
        let rows = stmt
            .query_map(params![ws_key], |row| {
                Ok(ContextCategoryCount {
                    category: row.get(0)?,
                    count: row.get::<_, i64>(1)?.max(0) as usize,
                    latest_update: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
}

fn tokenize_query(raw: &str) -> Vec<String> {
    raw.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_' && c != '/')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

fn score_entry(entry: &ContextEntry, q_lower: &str, tokens: &[String]) -> i64 {
    let key_l = entry.key.to_ascii_lowercase();
    let cat_l = entry.category.to_ascii_lowercase();
    let content_l = entry.content.to_ascii_lowercase();

    let mut score = 0i64;
    if key_l == q_lower {
        score += 1000;
    } else if key_l.contains(q_lower) {
        score += 400;
    }
    if content_l.contains(q_lower) {
        score += 200;
    }
    if cat_l == q_lower {
        score += 150;
    }

    let mut matched_tokens = 0usize;
    for tok in tokens {
        let mut tok_hit = false;
        if key_l.contains(tok) {
            score += 120;
            tok_hit = true;
        }
        if cat_l.contains(tok) {
            score += 60;
            tok_hit = true;
        }
        let occ = content_l.matches(tok).count().min(5) as i64;
        if occ > 0 {
            score += occ * 25;
            tok_hit = true;
        }
        if tok_hit {
            matched_tokens += 1;
        }
    }

    if !tokens.is_empty() && matched_tokens == tokens.len() {
        score += 200;
    }
    score
}

#[allow(clippy::too_many_arguments)]
pub fn query_entries_paged(
    db: &Database,
    workspace_path: &str,
    category: Option<&str>,
    key: Option<&str>,
    query: Option<&str>,
    offset: usize,
    limit: usize,
    keys_only: bool,
    max_content_chars: Option<usize>,
) -> anyhow::Result<ContextQueryPage> {
    let ws_key = normalize_workspace_key(workspace_path);
    let cat_filter = match category.map(str::trim).filter(|s| !s.is_empty()) {
        Some(c) => Some(validate_category(c)?.to_string()),
        None => None,
    };
    let key_norm_filter = key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|k| k.to_ascii_lowercase());
    let query_filter = query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|q| q.to_ascii_lowercase());
    let lim = limit.clamp(1, 200);

    let mut rows: Vec<ContextEntry> = db.with_conn(|conn| {
        let mut sql = String::from(
            "SELECT category, entry_key, content, updated_at, COALESCE(version, 1), COALESCE(created_at, updated_at), COALESCE(content_hash, '')
             FROM project_context
             WHERE workspace_key = ?1",
        );
        let mut idx = 2usize;
        if cat_filter.is_some() {
            sql.push_str(&format!(" AND category = ?{idx}"));
            idx += 1;
        }
        if key_norm_filter.is_some() {
            sql.push_str(&format!(" AND COALESCE(key_norm, lower(trim(entry_key))) = ?{idx}"));
        }
        sql.push_str(" ORDER BY updated_at DESC, COALESCE(key_norm, lower(trim(entry_key))) ASC");

        let mut stmt = conn.prepare(&sql)?;
        let mapper = |row: &rusqlite::Row<'_>| {
            Ok(ContextEntry {
                category: row.get(0)?,
                key: row.get(1)?,
                content: row.get(2)?,
                updated_at: row.get(3)?,
                version: row.get::<_, i64>(4)?.max(1),
                created_at: row.get(5)?,
                content_hash: row.get(6)?,
            })
        };

        let items = match (cat_filter.as_deref(), key_norm_filter.as_deref()) {
            (Some(c), Some(k)) => stmt
                .query_map(params![ws_key, c, k], mapper)?
                .collect::<Result<Vec<_>, _>>()?,
            (Some(c), None) => stmt
                .query_map(params![ws_key, c], mapper)?
                .collect::<Result<Vec<_>, _>>()?,
            (None, Some(k)) => stmt
                .query_map(params![ws_key, k], mapper)?
                .collect::<Result<Vec<_>, _>>()?,
            (None, None) => stmt
                .query_map(params![ws_key], mapper)?
                .collect::<Result<Vec<_>, _>>()?,
        };
        Ok(items)
    })?;

    if let Some(ref q) = query_filter {
        let tokens = tokenize_query(q);
        let mut scored: Vec<(i64, ContextEntry)> = rows
            .into_iter()
            .filter_map(|e| {
                let s = score_entry(&e, q, &tokens);
                if s > 0 { Some((s, e)) } else { None }
            })
            .collect();
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.updated_at.cmp(&a.1.updated_at))
                .then_with(|| a.1.key.to_ascii_lowercase().cmp(&b.1.key.to_ascii_lowercase()))
        });
        rows = scored.into_iter().map(|(_, e)| e).collect();
    }

    let total_count = rows.len();
    let effective_offset = offset.min(total_count);
    let mut page_entries: Vec<ContextEntry> = rows
        .into_iter()
        .skip(effective_offset)
        .take(lim)
        .collect();

    for entry in &mut page_entries {
        if keys_only {
            entry.content.clear();
        } else if let Some(max_c) = max_content_chars {
            entry.content = truncate_chars_preview(&entry.content, max_c);
        }
    }

    let returned = page_entries.len();
    let has_more = effective_offset + returned < total_count;
    Ok(ContextQueryPage {
        entries: page_entries,
        offset: effective_offset,
        returned,
        total_count,
        has_more,
    })
}

pub fn query_entries(
    db: &Database,
    workspace_path: &str,
    category: Option<&str>,
    key: Option<&str>,
    query: Option<&str>,
    limit: usize,
) -> anyhow::Result<Vec<ContextEntry>> {
    let page = query_entries_paged(db, workspace_path, category, key, query, 0, limit, false, None)?;
    Ok(page.entries)
}

pub fn set_entry(
    db: &Database,
    workspace_path: &str,
    category: &str,
    key: &str,
    content: &str,
) -> anyhow::Result<ContextEntry> {
    set_entry_with_version(db, workspace_path, category, key, content, None)
}

pub fn set_entry_with_version(
    db: &Database,
    workspace_path: &str,
    category: &str,
    key: &str,
    content: &str,
    expected_version: Option<i64>,
) -> anyhow::Result<ContextEntry> {
    let cat = validate_category(category)?;
    let (clean_key, key_norm) = validate_key(key)?;
    let trimmed_content = content.trim();
    if trimmed_content.chars().count() > MAX_ENTRY_CHARS {
        return Err(anyhow::anyhow!(
            "ENTRY_SIZE_LIMIT_EXCEEDED: conteudo para '{cat}/{clean_key}' excede o limite de {MAX_ENTRY_CHARS} caracteres."
        ));
    }
    let content_hash = crate::snapshots::sha256_hex(trimmed_content.as_bytes());
    let ws_key = normalize_workspace_key(workspace_path);
    let now = Utc::now().to_rfc3339();

    db.with_conn_mut(|conn| {
        let tx = conn.transaction()?;
        let existing: Option<(i64, String, String, i64, String, String, String)> = tx
            .query_row(
                "SELECT id, entry_key, content, COALESCE(version, 1), COALESCE(created_at, updated_at), COALESCE(content_hash, ''), updated_at
                 FROM project_context
                 WHERE workspace_key = ?1 AND category = ?2 AND COALESCE(key_norm, lower(trim(entry_key))) = ?3",
                params![&ws_key, cat, &key_norm],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get::<_, i64>(3)?.max(1),
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()?;

        let (entry_count, total_bytes): (i64, i64) = tx.query_row(
            "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(content AS BLOB))), 0)
             FROM project_context WHERE workspace_key = ?1",
            params![&ws_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;

        let result_entry = if let Some((id, old_key, old_content, old_ver, created_at, old_hash, old_updated)) = existing {
            if let Some(exp) = expected_version {
                if exp != old_ver {
                    return Err(anyhow::anyhow!(
                        "VERSION_CONFLICT: esperado v{exp} para '{cat}/{clean_key}', mas a versao atual e v{old_ver}."
                    ));
                }
            }
            let effective_old_hash = if old_hash.is_empty() {
                crate::snapshots::sha256_hex(old_content.as_bytes())
            } else {
                old_hash
            };
            if effective_old_hash == content_hash {
                tx.commit()?;
                return Ok(ContextEntry {
                    category: cat.to_string(),
                    key: old_key,
                    content: old_content,
                    updated_at: old_updated,
                    version: old_ver,
                    created_at,
                    content_hash: effective_old_hash,
                });
            }
            let new_total_bytes = (total_bytes.max(0) as usize)
                .saturating_sub(old_content.len())
                .saturating_add(trimmed_content.len());
            if new_total_bytes > MAX_WORKSPACE_CONTENT_BYTES {
                return Err(anyhow::anyhow!(
                    "WORKSPACE_CONTEXT_QUOTA_EXCEEDED: cota de {} bytes por workspace atingida.",
                    MAX_WORKSPACE_CONTENT_BYTES
                ));
            }
            archive_and_prune_history(
                &tx,
                &ws_key,
                cat,
                &key_norm,
                &old_key,
                old_ver,
                &old_content,
                &effective_old_hash,
                &old_updated,
            )?;
            let next_ver = old_ver + 1;
            tx.execute(
                "UPDATE project_context
                 SET entry_key = ?1, key_norm = ?2, content = ?3, version = ?4, content_hash = ?5, updated_at = ?6
                 WHERE id = ?7",
                params![&clean_key, &key_norm, trimmed_content, next_ver, &content_hash, &now, id],
            )?;
            ContextEntry {
                category: cat.to_string(),
                key: clean_key,
                content: trimmed_content.to_string(),
                updated_at: now,
                version: next_ver,
                created_at,
                content_hash,
            }
        } else {
            if let Some(exp) = expected_version {
                if exp > 0 {
                    return Err(anyhow::anyhow!(
                        "VERSION_CONFLICT: registro '{cat}/{clean_key}' ainda nao existe (esperado v{exp})."
                    ));
                }
            }
            if (entry_count.max(0) as usize) >= MAX_ENTRIES_PER_WORKSPACE {
                return Err(anyhow::anyhow!(
                    "WORKSPACE_CONTEXT_QUOTA_EXCEEDED: limite de {MAX_ENTRIES_PER_WORKSPACE} registros por workspace atingido."
                ));
            }
            if (total_bytes.max(0) as usize).saturating_add(trimmed_content.len()) > MAX_WORKSPACE_CONTENT_BYTES {
                return Err(anyhow::anyhow!(
                    "WORKSPACE_CONTEXT_QUOTA_EXCEEDED: cota de {} bytes por workspace atingida.",
                    MAX_WORKSPACE_CONTENT_BYTES
                ));
            }
            tx.execute(
                "INSERT INTO project_context
                    (workspace_key, category, key_norm, entry_key, content, version, created_at, updated_at, content_hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6, ?7)",
                params![&ws_key, cat, &key_norm, &clean_key, trimmed_content, &now, &content_hash],
            )?;
            ContextEntry {
                category: cat.to_string(),
                key: clean_key,
                content: trimmed_content.to_string(),
                updated_at: now.clone(),
                version: 1,
                created_at: now,
                content_hash,
            }
        };

        tx.commit()?;
        Ok(result_entry)
    })
}

pub fn append_entry(
    db: &Database,
    workspace_path: &str,
    category: &str,
    key: &str,
    addition: &str,
) -> anyhow::Result<ContextEntry> {
    let cat = validate_category(category)?;
    let (clean_key, key_norm) = validate_key(key)?;
    let trimmed_add = addition.trim();
    if trimmed_add.is_empty() {
        return Err(anyhow::anyhow!(
            "Conteudo para append nao pode ser vazio."
        ));
    }
    if trimmed_add.chars().count() > MAX_ENTRY_CHARS {
        return Err(anyhow::anyhow!(
            "ENTRY_SIZE_LIMIT_EXCEEDED: trecho para '{cat}/{clean_key}' excede {MAX_ENTRY_CHARS} caracteres."
        ));
    }
    let ws_key = normalize_workspace_key(workspace_path);
    let now = Utc::now().to_rfc3339();

    db.with_conn_mut(|conn| {
        let tx = conn.transaction()?;
        let existing: Option<(i64, String, String, i64, String, String, String)> = tx
            .query_row(
                "SELECT id, entry_key, content, COALESCE(version, 1), COALESCE(created_at, updated_at), COALESCE(content_hash, ''), updated_at
                 FROM project_context
                 WHERE workspace_key = ?1 AND category = ?2 AND COALESCE(key_norm, lower(trim(entry_key))) = ?3",
                params![&ws_key, cat, &key_norm],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get::<_, i64>(3)?.max(1),
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()?;

        let (entry_count, total_bytes): (i64, i64) = tx.query_row(
            "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(content AS BLOB))), 0)
             FROM project_context WHERE workspace_key = ?1",
            params![&ws_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;

        let result_entry = if let Some((id, old_key, old_content, old_ver, created_at, old_hash, old_updated)) = existing {
            let effective_old_hash = if old_hash.is_empty() {
                crate::snapshots::sha256_hex(old_content.as_bytes())
            } else {
                old_hash
            };
            // Deterministic duplicate-append prevention (exact content or exact line already present).
            let already_present = old_content.trim() == trimmed_add
                || (!trimmed_add.contains('\n')
                    && old_content.lines().any(|l| l.trim() == trimmed_add));
            if already_present {
                tx.commit()?;
                return Ok(ContextEntry {
                    category: cat.to_string(),
                    key: old_key,
                    content: old_content,
                    updated_at: old_updated,
                    version: old_ver,
                    created_at,
                    content_hash: effective_old_hash,
                });
            }

            let combined = if old_content.trim().is_empty() {
                trimmed_add.to_string()
            } else {
                format!("{}\n{}", old_content.trim_end(), trimmed_add)
            };
            if combined.chars().count() > MAX_ENTRY_CHARS {
                return Err(anyhow::anyhow!(
                    "ENTRY_SIZE_LIMIT_EXCEEDED: append em '{cat}/{clean_key}' excederia {MAX_ENTRY_CHARS} caracteres (use nova chave ou resuma manualmente)."
                ));
            }
            let new_total_bytes = (total_bytes.max(0) as usize)
                .saturating_sub(old_content.len())
                .saturating_add(combined.len());
            if new_total_bytes > MAX_WORKSPACE_CONTENT_BYTES {
                return Err(anyhow::anyhow!(
                    "WORKSPACE_CONTEXT_QUOTA_EXCEEDED: cota de {} bytes por workspace atingida.",
                    MAX_WORKSPACE_CONTENT_BYTES
                ));
            }
            let new_hash = crate::snapshots::sha256_hex(combined.as_bytes());
            archive_and_prune_history(
                &tx,
                &ws_key,
                cat,
                &key_norm,
                &old_key,
                old_ver,
                &old_content,
                &effective_old_hash,
                &old_updated,
            )?;
            let next_ver = old_ver + 1;
            tx.execute(
                "UPDATE project_context
                 SET entry_key = ?1, key_norm = ?2, content = ?3, version = ?4, content_hash = ?5, updated_at = ?6
                 WHERE id = ?7",
                params![&clean_key, &key_norm, &combined, next_ver, &new_hash, &now, id],
            )?;
            ContextEntry {
                category: cat.to_string(),
                key: clean_key,
                content: combined,
                updated_at: now,
                version: next_ver,
                created_at,
                content_hash: new_hash,
            }
        } else {
            if (entry_count.max(0) as usize) >= MAX_ENTRIES_PER_WORKSPACE {
                return Err(anyhow::anyhow!(
                    "WORKSPACE_CONTEXT_QUOTA_EXCEEDED: limite de {MAX_ENTRIES_PER_WORKSPACE} registros por workspace atingido."
                ));
            }
            if (total_bytes.max(0) as usize).saturating_add(trimmed_add.len()) > MAX_WORKSPACE_CONTENT_BYTES {
                return Err(anyhow::anyhow!(
                    "WORKSPACE_CONTEXT_QUOTA_EXCEEDED: cota de {} bytes por workspace atingida.",
                    MAX_WORKSPACE_CONTENT_BYTES
                ));
            }
            let content_hash = crate::snapshots::sha256_hex(trimmed_add.as_bytes());
            tx.execute(
                "INSERT INTO project_context
                    (workspace_key, category, key_norm, entry_key, content, version, created_at, updated_at, content_hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6, ?7)",
                params![&ws_key, cat, &key_norm, &clean_key, trimmed_add, &now, &content_hash],
            )?;
            ContextEntry {
                category: cat.to_string(),
                key: clean_key,
                content: trimmed_add.to_string(),
                updated_at: now.clone(),
                version: 1,
                created_at: now,
                content_hash,
            }
        };

        tx.commit()?;
        Ok(result_entry)
    })
}

pub fn get_history(
    db: &Database,
    workspace_path: &str,
    category: &str,
    key: &str,
    limit: usize,
) -> anyhow::Result<Vec<ContextHistoryEntry>> {
    let cat = validate_category(category)?;
    let (_, key_norm) = validate_key(key)?;
    let ws_key = normalize_workspace_key(workspace_path);
    let lim = limit.clamp(1, MAX_HISTORY_PER_KEY);
    db.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT category, entry_key, version, content, content_hash, updated_at
             FROM project_context_history
             WHERE workspace_key = ?1 AND category = ?2 AND key_norm = ?3
             ORDER BY version DESC, id DESC
             LIMIT ?4",
        )?;
        let rows = stmt
            .query_map(params![ws_key, cat, key_norm, lim as i64], |r| {
                Ok(ContextHistoryEntry {
                    category: r.get(0)?,
                    key: r.get(1)?,
                    version: r.get(2)?,
                    content: r.get(3)?,
                    content_hash: r.get(4)?,
                    updated_at: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
}

pub fn delete_entry(
    db: &Database,
    workspace_path: &str,
    category: &str,
    key: &str,
) -> anyhow::Result<bool> {
    let cat = validate_category(category)?;
    let (_, key_norm) = validate_key(key)?;
    let ws_key = normalize_workspace_key(workspace_path);
    let affected = db.with_conn_mut(|conn| {
        let tx = conn.transaction()?;
        let n = tx.execute(
            "DELETE FROM project_context
             WHERE workspace_key = ?1 AND category = ?2 AND COALESCE(key_norm, lower(trim(entry_key))) = ?3",
            params![&ws_key, cat, &key_norm],
        )?;
        tx.execute(
            "DELETE FROM project_context_history
             WHERE workspace_key = ?1 AND category = ?2 AND key_norm = ?3",
            params![&ws_key, cat, &key_norm],
        )?;
        tx.commit()?;
        Ok(n)
    })?;
    Ok(affected > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static DB_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDb(PathBuf, Option<Database>);
    impl TempDb {
        fn new() -> Self {
            let seq = DB_SEQ.fetch_add(1, Ordering::Relaxed);
            let mut rnd = [0u8; 4];
            let _ = getrandom::fill(&mut rnd);
            let tag = u32::from_le_bytes(rnd);
            let dir = std::env::temp_dir().join(format!(
                "gptc_ctx_test_{}_{}_{:08x}",
                std::process::id(),
                seq,
                tag
            ));
            let _ = std::fs::create_dir_all(&dir);
            let db = Database::open(&dir.join("ctx.db")).unwrap();
            Self(dir, Some(db))
        }
        fn db(&self) -> &Database {
            self.1.as_ref().expect("db present")
        }
    }
    impl Drop for TempDb {
        fn drop(&mut self) {
            drop(self.1.take());
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn context_engine_persists_isolates_workspaces_and_queries_selectively() {
        let dir = TempDb::new();
        let db_path = dir.0.join("persist.db");
        let db = Database::open(&db_path).unwrap();

        let e1 = set_entry(&db, "C:\\RepoA", "decisions", "db-choice", "SQLite WAL").unwrap();
        assert_eq!(e1.version, 1);
        set_entry(&db, "C:\\RepoB", "decisions", "db-choice", "PostgreSQL").unwrap();
        let e2 = append_entry(&db, "C:/RepoA", "decisions", "db-choice", "Com snapshots SHA-256").unwrap();
        assert_eq!(e2.version, 2);

        // Reload DB from disk to confirm persistence across restarts.
        drop(db);
        let db_reopened = Database::open(&db_path).unwrap();
        let repo_a = query_entries(&db_reopened, "c:/repoa", Some("decisions"), None, Some("WAL"), 10).unwrap();
        assert_eq!(repo_a.len(), 1);
        assert!(repo_a[0].content.contains("SQLite WAL"));
        assert!(repo_a[0].content.contains("SHA-256"));

        let repo_b = query_entries(&db_reopened, "C:\\RepoB", None, None, None, 10).unwrap();
        assert_eq!(repo_b.len(), 1);
        assert_eq!(repo_b[0].content, "PostgreSQL");

        assert!(delete_entry(&db_reopened, "C:\\RepoB", "decisions", "db-choice").unwrap());
        assert!(query_entries(&db_reopened, "C:\\RepoB", None, None, None, 10).unwrap().is_empty());
    }

    #[test]
    fn context_engine_deduplicates_keys_versions_history_prevents_silent_truncation_and_paginates() {
        let tmp = TempDb::new();
        let db = tmp.db();
        let ws = "C:\\RepoCtx";

        // 1. Case-insensitive key normalization updates same entry + archives version history (capped at 10)
        let v1 = set_entry(db, ws, "conventions", "Auth-Rule", "Always validate tokens").unwrap();
        assert_eq!(v1.version, 1);

        // Idempotent duplicate set does NOT bump version
        let v1_dup = set_entry(db, ws, "conventions", "auth-rule", "Always validate tokens").unwrap();
        assert_eq!(v1_dup.version, 1);

        // Optimistic VERSION_CONFLICT check
        let conflict = set_entry_with_version(db, ws, "conventions", "auth-rule", "Updated", Some(99)).unwrap_err();
        assert!(conflict.to_string().contains("VERSION_CONFLICT"), "{conflict}");

        for i in 2..=14 {
            let cur = set_entry(db, ws, "conventions", "AUTH-RULE", &format!("Rule v{i}")).unwrap();
            assert_eq!(cur.version, i);
        }
        let hist = get_history(db, ws, "conventions", "auth-rule", 20).unwrap();
        assert_eq!(hist.len(), MAX_HISTORY_PER_KEY, "history must retain last 10 prior versions");
        assert_eq!(hist[0].version, 13);

        // 2. append_entry deduplicates duplicate lines & rejects overflow instead of truncating!
        let a1 = append_entry(db, ws, "tasks", "checklist", "Step 1: cargo test").unwrap();
        let a2 = append_entry(db, ws, "tasks", "CHECKLIST", "Step 1: cargo test").unwrap();
        assert_eq!(a1.version, a2.version, "duplicate line append must be a no-op");

        let near_max = "x".repeat(MAX_ENTRY_CHARS - 10);
        set_entry(db, ws, "structure", "big-note", &near_max).unwrap();
        let overflow_err = append_entry(db, ws, "structure", "big-note", "this pushes past 16000 chars").unwrap_err();
        assert!(overflow_err.to_string().contains("ENTRY_SIZE_LIMIT_EXCEEDED"), "{overflow_err}");

        // 3. Deterministic multi-token ranking & pagination + keys_only + max_content_chars
        set_entry(db, ws, "decisions", "mcp-auth", "Bearer capability token and TLS").unwrap();
        set_entry(db, ws, "decisions", "unrelated", "CSS theme palette only").unwrap();
        set_entry(db, ws, "known_issues", "token-masking", "Fixed capability token leak in diagnostics").unwrap();

        let ranked = query_entries_paged(db, ws, None, None, Some("capability token"), 0, 10, false, Some(20)).unwrap();
        assert_eq!(ranked.total_count, 2);
        assert!(ranked.entries[0].content.ends_with("... [truncated]"));

        let page1 = query_entries_paged(db, ws, None, None, None, 0, 2, true, None).unwrap();
        assert_eq!(page1.returned, 2);
        assert!(page1.has_more);
        assert!(page1.total_count >= 5);
        assert!(page1.entries.iter().all(|e| e.content.is_empty()), "keys_only must omit content");
    }

    #[test]
    fn context_engine_enforces_workspace_quota_and_cleans_up_on_remove_workspace() {
        let tmp = TempDb::new();
        let db = tmp.db();
        let ws_path = tmp.0.join("ws_quota");
        std::fs::create_dir_all(&ws_path).unwrap();
        db.add_workspace(&ws_path.to_string_lossy(), "ws_quota").unwrap();
        let ws = db.list_workspaces().unwrap().into_iter().next().unwrap();

        // Populate 2 entries at 1.1 MiB? Single entry max is 16k, so insert 500 small entries cleanly and reject 501st!
        for i in 0..MAX_ENTRIES_PER_WORKSPACE {
            set_entry(db, &ws.path, "tasks", &format!("k-{i}"), "ok").unwrap();
        }
        let quota_err = set_entry(db, &ws.path, "tasks", "k-overflow", "nope").unwrap_err();
        assert!(quota_err.to_string().contains("WORKSPACE_CONTEXT_QUOTA_EXCEEDED"), "{quota_err}");

        // Removing workspace deletes associated context & history cleanly.
        set_entry(db, &ws.path, "tasks", "k-0", "updated").unwrap();
        db.remove_workspace(ws.id).unwrap();
        let left = query_entries(db, &ws.path, None, None, None, 10).unwrap();
        assert!(left.is_empty());
    }
}
