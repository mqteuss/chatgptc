use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const LIST_TOOLS_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(60);
const LONG_CALL_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_TOOL_OUTPUT_CHARS: usize = 32_000;

#[derive(Debug, Clone, Deserialize)]
pub struct RobloxRemoteTool {
    pub name: String,
    pub description: Option<String>,
    #[serde(rename = "inputSchema")]
    pub input_schema: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RobloxImageBlock {
    pub data: String,
    pub mime_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RobloxToolCallOutput {
    pub text: String,
    pub images: Vec<RobloxImageBlock>,
    pub is_error: bool,
}

struct RobloxMcpSession {
    exe_path: PathBuf,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    cached_tools: Option<Vec<RobloxRemoteTool>>,
}

pub struct RobloxMcpBridge {
    session: Mutex<Option<RobloxMcpSession>>,
}

impl Default for RobloxMcpBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl RobloxMcpBridge {
    pub fn new() -> Self {
        Self {
            session: Mutex::new(None),
        }
    }

    pub async fn shutdown(&self) {
        let mut guard = self.session.lock().await;
        if let Some(mut sess) = guard.take() {
            let _ = sess.child.start_kill();
            let _ = sess.child.wait().await;
        }
    }

    pub async fn list_tools(
        &self,
        query: Option<&str>,
        tool_name: Option<&str>,
        refresh: bool,
    ) -> anyhow::Result<String> {
        let mut guard = self.session.lock().await;
        ensure_session(&mut guard).await?;

        let need_fetch = refresh
            || guard
                .as_ref()
                .and_then(|s| s.cached_tools.as_ref())
                .is_none();

        if need_fetch {
            let sess = guard.as_mut().expect("session checked");
            let res = match request_json(
                sess,
                "tools/list",
                serde_json::json!({}),
                LIST_TOOLS_TIMEOUT,
            )
            .await
            {
                Ok(v) => v,
                Err(err) => {
                    drop_broken_session(&mut guard).await;
                    return Err(err);
                }
            };

            let tools_val = res.get("tools").cloned().unwrap_or(serde_json::Value::Array(vec![]));
            let parsed: Vec<RobloxRemoteTool> = serde_json::from_value(tools_val)
                .map_err(|e| anyhow::anyhow!("Falha ao interpretar lista de tools do StudioMCP: {e}"))?;
            if let Some(s) = guard.as_mut() {
                s.cached_tools = Some(parsed);
            }
        }

        let tools = guard
            .as_ref()
            .and_then(|s| s.cached_tools.as_deref())
            .unwrap_or(&[]);

        if let Some(name) = tool_name.map(str::trim).filter(|s| !s.is_empty()) {
            Ok(format_tool_schema(tools, name))
        } else {
            Ok(format_tools_summary(tools, query))
        }
    }

    pub async fn call_tool(
        &self,
        tool_name: &str,
        arguments: serde_json::Value,
    ) -> anyhow::Result<RobloxToolCallOutput> {
        let name = tool_name.trim();
        if name.is_empty() {
            return Err(anyhow::anyhow!(
                "Informe 'tool_name' nao vazio para chamar uma ferramenta do Roblox Studio."
            ));
        }

        let normalized_args = match arguments {
            serde_json::Value::Null => serde_json::json!({}),
            serde_json::Value::Object(_) => arguments,
            _ => {
                return Err(anyhow::anyhow!(
                    "'arguments' deve ser um objeto JSON com os parametros da tool do Roblox."
                ));
            }
        };

        let mut guard = self.session.lock().await;
        ensure_session(&mut guard).await?;

        let timeout = if is_long_running_tool(name) {
            LONG_CALL_TIMEOUT
        } else {
            DEFAULT_CALL_TIMEOUT
        };

        let sess = guard.as_mut().expect("session checked");
        let result = match request_json(
            sess,
            "tools/call",
            serde_json::json!({
                "name": name,
                "arguments": normalized_args,
            }),
            timeout,
        )
        .await
        {
            Ok(v) => v,
            Err(err) => {
                drop_broken_session(&mut guard).await;
                return Err(err);
            }
        };

        Ok(parse_mcp_call_result(&result))
    }
}

pub fn find_roblox_studio_mcp_exe() -> Option<PathBuf> {
    if let Some(override_path) = std::env::var_os("ROBLOX_STUDIO_MCP_PATH") {
        let candidate = PathBuf::from(override_path);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(local_app_data).join("Roblox").join("Versions"));
    }
    #[cfg(windows)]
    {
        roots.push(PathBuf::from(r"C:\Program Files (x86)\Roblox\Versions"));
        roots.push(PathBuf::from(r"C:\Program Files\Roblox\Versions"));
    }

    let mut best: Option<(SystemTime, PathBuf)> = None;
    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let candidate = entry.path().join("StudioMCP.exe");
            if !candidate.is_file() {
                continue;
            }
            let modified = std::fs::metadata(&candidate)
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            match &best {
                Some((best_time, _)) if modified <= *best_time => {}
                _ => best = Some((modified, candidate)),
            }
        }
    }

    best.map(|(_, path)| path)
}

fn is_long_running_tool(tool_name: &str) -> bool {
    tool_name.starts_with("generate_")
        || matches!(
            tool_name,
            "wait_job_finished"
                | "segment_mesh"
                | "auto_setup_avatar"
                | "video_capture"
                | "subagent"
        )
}

async fn drop_broken_session(guard: &mut Option<RobloxMcpSession>) {
    if let Some(mut sess) = guard.take() {
        let _ = sess.child.start_kill();
        let _ = sess.child.wait().await;
    }
}

async fn ensure_session(guard: &mut Option<RobloxMcpSession>) -> anyhow::Result<()> {
    let exe_path = find_roblox_studio_mcp_exe().ok_or_else(|| {
        anyhow::anyhow!(
            "StudioMCP.exe do Roblox Studio nao encontrado neste PC. Instale/abra o Roblox Studio ou defina ROBLOX_STUDIO_MCP_PATH."
        )
    })?;

    if let Some(sess) = guard.as_mut() {
        let still_running = matches!(sess.child.try_wait(), Ok(None));
        if still_running && sess.exe_path == exe_path {
            return Ok(());
        }
        drop_broken_session(guard).await;
    }

    let created = spawn_session(exe_path).await?;
    *guard = Some(created);
    Ok(())
}

async fn spawn_session(exe_path: PathBuf) -> anyhow::Result<RobloxMcpSession> {
    let mut cmd = Command::new(&exe_path);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().map_err(|e| {
        anyhow::anyhow!(
            "Falha ao iniciar StudioMCP.exe em '{}': {e}",
            exe_path.display()
        )
    })?;

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("Falha ao abrir stdin do StudioMCP.exe"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("Falha ao abrir stdout do StudioMCP.exe"))?;

    let mut sess = RobloxMcpSession {
        exe_path,
        child,
        stdin,
        stdout: BufReader::new(stdout),
        next_id: 1,
        cached_tools: None,
    };

    let init_params = serde_json::json!({
        "protocolVersion": "2024-11-05",
        "capabilities": {},
        "clientInfo": {
            "name": "chatgpt-code",
            "version": env!("CARGO_PKG_VERSION")
        }
    });
    if let Err(err) = request_json(&mut sess, "initialize", init_params, HANDSHAKE_TIMEOUT).await {
        let _ = sess.child.start_kill();
        let _ = sess.child.wait().await;
        return Err(err);
    }

    let notif = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    });
    if let Err(err) = write_json_line(&mut sess.stdin, &notif).await {
        let _ = sess.child.start_kill();
        let _ = sess.child.wait().await;
        return Err(err);
    }

    Ok(sess)
}

async fn write_json_line(stdin: &mut ChildStdin, payload: &serde_json::Value) -> anyhow::Result<()> {
    let mut line = serde_json::to_string(payload)?;
    line.push('\n');
    stdin.write_all(line.as_bytes()).await?;
    stdin.flush().await?;
    Ok(())
}

async fn request_json(
    sess: &mut RobloxMcpSession,
    method: &str,
    params: serde_json::Value,
    timeout: Duration,
) -> anyhow::Result<serde_json::Value> {
    let req_id = sess.next_id;
    sess.next_id = sess.next_id.saturating_add(1);

    let payload = serde_json::json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "method": method,
        "params": params,
    });
    write_json_line(&mut sess.stdin, &payload).await?;

    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let mut line = String::new();
        let read_res = tokio::time::timeout_at(deadline, sess.stdout.read_line(&mut line)).await;
        let bytes = match read_res {
            Ok(Ok(n)) => n,
            Ok(Err(e)) => return Err(anyhow::anyhow!("Erro de I/O lendo resposta de StudioMCP.exe: {e}")),
            Err(_) => {
                return Err(anyhow::anyhow!(
                    "Timeout ({}s) aguardando resposta do StudioMCP.exe em '{method}'.",
                    timeout.as_secs()
                ));
            }
        };
        if bytes == 0 {
            return Err(anyhow::anyhow!(
                "StudioMCP.exe encerrou a conexao inesperadamente (EOF) durante '{method}'."
            ));
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };

        let msg_id_matches = msg.get("id").and_then(|v| v.as_u64()) == Some(req_id);
        if !msg_id_matches {
            if msg.get("method").and_then(|v| v.as_str()) == Some("notifications/tools/list_changed") {
                sess.cached_tools = None;
            }
            if let (Some(server_req_id), Some(_)) = (msg.get("id"), msg.get("method")) {
                let reply = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": server_req_id,
                    "error": {
                        "code": -32601,
                        "message": "Method not found"
                    }
                });
                let _ = write_json_line(&mut sess.stdin, &reply).await;
            }
            continue;
        }

        if let Some(err_obj) = msg.get("error") {
            let err_msg = err_obj
                .get("message")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| err_obj.to_string());
            return Err(anyhow::anyhow!("Erro MCP do Roblox Studio: {err_msg}"));
        }

        return Ok(msg.get("result").cloned().unwrap_or(serde_json::Value::Null));
    }
}

fn clamp_chars_utf8(s: &str, max_chars: usize) -> String {
    let mut end = s.len();
    if let Some((idx, _)) = s.char_indices().nth(max_chars) {
        end = idx;
        return format!("{}...", &s[..end]);
    }
    s[..end].to_string()
}

pub fn format_tools_summary(tools: &[RobloxRemoteTool], query: Option<&str>) -> String {
    let q = query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let mut matched = Vec::new();
    for tool in tools {
        let desc_clean = tool
            .description
            .as_deref()
            .unwrap_or("")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if let Some(ref q_lower) = q {
            let in_name = tool.name.to_ascii_lowercase().contains(q_lower);
            let in_desc = desc_clean.to_ascii_lowercase().contains(q_lower);
            if !in_name && !in_desc {
                continue;
            }
        }
        let desc_clipped = clamp_chars_utf8(&desc_clean, 140);
        if desc_clipped.is_empty() {
            matched.push(format!("- {}", tool.name));
        } else {
            matched.push(format!("- {}: {}", tool.name, desc_clipped));
        }
    }

    if matched.is_empty() {
        return format!(
            "Nenhuma ferramenta Roblox encontrada para o filtro {:?} (total disponivel: {}).",
            query.unwrap_or(""),
            tools.len()
        );
    }

    let filter_note = match query.map(str::trim).filter(|s| !s.is_empty()) {
        Some(f) => format!(" (filtro: '{f}')"),
        None => String::new(),
    };
    format!(
        "Ferramentas Roblox Studio MCP{} — {} de {}:\n{}\n\nUse roblox_list_tools(tool_name='<nome>') para ver o inputSchema completo antes de chamar roblox_call_tool.",
        filter_note,
        matched.len(),
        tools.len(),
        matched.join("\n")
    )
}

pub fn format_tool_schema(tools: &[RobloxRemoteTool], tool_name: &str) -> String {
    let needle = tool_name.trim();
    let found = tools
        .iter()
        .find(|t| t.name == needle)
        .or_else(|| tools.iter().find(|t| t.name.eq_ignore_ascii_case(needle)));

    let Some(tool) = found else {
        let lower = needle.to_ascii_lowercase();
        let suggestions: Vec<&str> = tools
            .iter()
            .filter(|t| t.name.to_ascii_lowercase().contains(&lower))
            .take(8)
            .map(|t| t.name.as_str())
            .collect();
        if suggestions.is_empty() {
            return format!(
                "Ferramenta Roblox '{}' nao encontrada (total: {}). Chame roblox_list_tools() para listar as disponiveis.",
                needle,
                tools.len()
            );
        }
        return format!(
            "Ferramenta Roblox '{}' nao encontrada. Sugestoes parecidas: {}",
            needle,
            suggestions.join(", ")
        );
    };

    let desc = tool
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("(sem descricao)");
    let schema_pretty = tool
        .input_schema
        .as_ref()
        .and_then(|s| serde_json::to_string_pretty(s).ok())
        .unwrap_or_else(|| "{}".to_string());

    format!(
        "Tool: {}\nDescricao: {}\n\ninputSchema:\n{}",
        tool.name, desc, schema_pretty
    )
}

pub fn parse_mcp_call_result(result: &serde_json::Value) -> RobloxToolCallOutput {
    let is_error = result
        .get("isError")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let mut text_parts: Vec<String> = Vec::new();
    let mut images: Vec<RobloxImageBlock> = Vec::new();

    if let Some(items) = result.get("content").and_then(|v| v.as_array()) {
        for item in items {
            let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            match kind {
                "text" => {
                    if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                        text_parts.push(t.to_string());
                    }
                }
                "image" => {
                    if let Some(data) = item.get("data").and_then(|v| v.as_str()) {
                        let mime_type = item
                            .get("mimeType")
                            .and_then(|v| v.as_str())
                            .unwrap_or("image/png")
                            .to_string();
                        images.push(RobloxImageBlock {
                            data: data.to_string(),
                            mime_type,
                        });
                    }
                }
                _ => {
                    text_parts.push(item.to_string());
                }
            }
        }
    }

    let mut text = if text_parts.is_empty() {
        if images.is_empty() {
            serde_json::to_string_pretty(result).unwrap_or_default()
        } else {
            format!("{} imagem(ns) recebida(s) do Roblox Studio.", images.len())
        }
    } else {
        text_parts.join("\n")
    };

    text = clamp_chars_utf8(&text, MAX_TOOL_OUTPUT_CHARS);

    if is_error {
        let lower = text.to_ascii_lowercase();
        let studio_missing = lower.contains("no studio")
            || lower.contains("not connected")
            || lower.contains("no active studio")
            || lower.contains("connection refused")
            || lower.contains("timed out");
        if studio_missing {
            text.push_str(
                "\n\nDica: Abra o Roblox Studio com um place/projeto carregado e certifique-se de que a integracao MCP do Studio esteja ativa (chame list_roblox_studios para diagnosticar).",
            );
        }
    }

    RobloxToolCallOutput {
        text,
        images,
        is_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ApprovalMode;
    use crate::security::{PolicyDecision, RiskLevel, decide_roblox_policy};

    #[test]
    fn roblox_policy_and_formatting_helpers_work_cleanly() {
        assert_eq!(
            decide_roblox_policy(ApprovalMode::Default, "search_game_tree"),
            (RiskLevel::Low, PolicyDecision::Allow)
        );
        assert_eq!(
            decide_roblox_policy(ApprovalMode::RequestReview, "search_game_tree"),
            (RiskLevel::Low, PolicyDecision::RequireApproval)
        );
        assert_eq!(
            decide_roblox_policy(ApprovalMode::Default, "execute_luau"),
            (RiskLevel::Medium, PolicyDecision::RequireApproval)
        );
        assert_eq!(
            decide_roblox_policy(ApprovalMode::Auto, "execute_luau"),
            (RiskLevel::Medium, PolicyDecision::Allow)
        );
        assert_eq!(
            decide_roblox_policy(ApprovalMode::Auto, "open_cloud_invoke"),
            (RiskLevel::High, PolicyDecision::RequireApproval)
        );
        assert_eq!(
            decide_roblox_policy(ApprovalMode::Turbo, "open_cloud_invoke"),
            (RiskLevel::High, PolicyDecision::Allow)
        );

        let tools = vec![
            RobloxRemoteTool {
                name: "execute_luau".into(),
                description: Some(format!("Executa   Luau\nno   Studio {}", "x".repeat(200))),
                input_schema: Some(serde_json::json!({
                    "type": "object",
                    "properties": { "code": { "type": "string" } }
                })),
            },
            RobloxRemoteTool {
                name: "generate_scene".into(),
                description: Some("Gera cena 3D completa".into()),
                input_schema: None,
            },
        ];

        let summary_all = format_tools_summary(&tools, None);
        assert!(summary_all.contains("execute_luau"));
        assert!(summary_all.contains("generate_scene"));
        assert!(summary_all.contains("..."));

        let summary_filtered = format_tools_summary(&tools, Some("cena"));
        assert!(!summary_filtered.contains("execute_luau"));
        assert!(summary_filtered.contains("generate_scene"));

        let schema_txt = format_tool_schema(&tools, "execute_luau");
        assert!(schema_txt.contains("Tool: execute_luau"));
        assert!(schema_txt.contains("\"code\""));

        let raw_result = serde_json::json!({
            "isError": true,
            "content": [
                { "type": "text", "text": format!("No studio connected! {}", "á".repeat(33_000)) },
                { "type": "image", "data": "QUJD", "mimeType": "image/png" }
            ]
        });
        let parsed = parse_mcp_call_result(&raw_result);
        assert!(parsed.is_error);
        assert_eq!(parsed.images.len(), 1);
        assert_eq!(parsed.images[0].data, "QUJD");
        assert_eq!(parsed.images[0].mime_type, "image/png");
        assert!(parsed.text.contains("Dica: Abra o Roblox Studio"));
    }

    #[tokio::test]
    async fn bridge_discovers_and_lists_studio_mcp_tools_compactly() {
        let Some(_exe) = find_roblox_studio_mcp_exe() else {
            return;
        };

        let bridge = RobloxMcpBridge::new();
        let summary = bridge
            .list_tools(None, None, false)
            .await
            .expect("list_tools should connect to StudioMCP.exe");
        assert!(summary.contains("execute_luau"), "summary missing execute_luau: {summary}");
        assert!(summary.contains("generate_scene"), "summary missing generate_scene: {summary}");
        assert!(
            summary.len() < 8_000,
            "summary should stay compact (< 8000 chars), got {} chars",
            summary.len()
        );

        let schema = bridge
            .list_tools(None, Some("execute_luau"), false)
            .await
            .expect("schema lookup should succeed");
        assert!(schema.contains("inputSchema") || schema.contains("properties"), "{schema}");

        bridge.shutdown().await;
    }
}
