use std::sync::Arc;

use crate::browser_tool::{PreviewStore, find_edge_executable};
use crate::db::Database;
use crate::desktop_tool::DesktopControlTracker;
use crate::models::{AppSnapshot, ApprovalMode, McpCredentials, ToolSpec, WorkspaceFolder};
use crate::pty_manager::PtyManager;
use crate::roblox_mcp::RobloxMcpBridge;
use crate::security::ApprovalHub;
use crate::tool_cache::ToolCache;
use crate::tunnel::{TunnelManager, find_cloudflared};

pub struct AppCore {
    pub db: Arc<Database>,
    pub approvals: Arc<ApprovalHub>,
    pub pty: Arc<PtyManager>,
    pub tunnel: Arc<TunnelManager>,
    pub previews: Arc<PreviewStore>,
    pub desktop: Arc<DesktopControlTracker>,
    pub cache: Arc<ToolCache>,
    pub diagnostics: Arc<crate::diagnostics::DiagnosticsTracker>,
    pub roblox: Arc<RobloxMcpBridge>,
    pub tx_lock: Arc<std::sync::Mutex<()>>,
    pub mcp_port: u16,
    pub emit_change: Arc<dyn Fn() + Send + Sync>,
}

const LIVE_AUDIT_SNAPSHOT_LIMIT: usize = 80;

impl AppCore {
    pub fn notify_ui(&self) {
        (self.emit_change)();
    }

    pub fn list_workspaces(&self) -> anyhow::Result<Vec<WorkspaceFolder>> {
        self.cache
            .list_workspaces_cached(self.db.meta_version(), || self.db.list_workspaces())
    }

    pub fn approval_mode(&self) -> anyhow::Result<ApprovalMode> {
        self.cache
            .approval_mode_cached(self.db.meta_version(), || self.db.approval_mode())
    }

    pub fn approved_prefixes(&self) -> anyhow::Result<Vec<String>> {
        self.cache
            .list_approved_prefixes_cached(self.db.meta_version(), || self.db.list_approved_prefixes())
    }

    pub fn auth_state(&self) -> anyhow::Result<(String, bool)> {
        self.cache.auth_state_cached(self.db.meta_version(), || {
            Ok((self.db.capability_token()?, self.db.is_armed()?))
        })
    }

    pub fn revert_turn_changes(&self, turn_id: i64) -> anyhow::Result<usize> {
        let _tx_guard = self
            .tx_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Falha ao adquirir lock transacional."))?;
        let backups = self.db.list_turn_file_backups_with_after(turn_id)?;
        if backups.is_empty() {
            return Err(anyhow::anyhow!(
                "Nenhuma alteracao reversivel encontrada para o turno #{turn_id}."
            ));
        }
        let workspaces = self.list_workspaces()?;
        let count = backups.len();
        let mut resolved_items = Vec::with_capacity(count);
        for (backup_id, file_path, existed, old_content, expected_after_sha) in backups {
            let (target, _) =
                crate::security::resolve_in_workspaces(&workspaces, Some(&file_path), true)?;
            if let Ok(meta) = std::fs::symlink_metadata(&target) {
                if crate::security::is_windows_reparse_junction_or_symlink(&meta) {
                    return Err(anyhow::anyhow!(
                        "Reversao bloqueada por symlink/junction no destino: {}",
                        target.display()
                    ));
                }
            }
            if let Some(expected_sha) = expected_after_sha.as_deref() {
                let disk_sha = crate::snapshots::hash_file_if_exists(&target)?;
                if disk_sha.as_deref() != Some(expected_sha) {
                    return Err(anyhow::anyhow!(
                        "Conflito ao reverter turno #{turn_id}: '{}' foi alterado posteriormente pelo usuario.",
                        target.display()
                    ));
                }
            }
            resolved_items.push((backup_id, file_path, target, existed, old_content));
        }

        let ws_path = self.db.get_turn_workspace_path(turn_id).ok().flatten();
        if let Some(ws_str) = ws_path.as_deref() {
            let pre_entries: Vec<(std::path::PathBuf, &'static str)> = resolved_items
                .iter()
                .map(|(_, _, t, _, _)| (t.clone(), "revert_turn_backup"))
                .collect();
            if let Ok(pre) = crate::snapshots::capture_pre_states(&pre_entries, ws_str) {
                let _ = crate::snapshots::finalize_snapshot(
                    &self.db,
                    ws_str,
                    "revert_turn",
                    &format!("Backup antes de reverter turno #{turn_id}"),
                    &pre,
                );
            }
        }

        let mut undo_stack: Vec<(std::path::PathBuf, Option<Vec<u8>>)> = Vec::new();
        let mut preview_lines = Vec::with_capacity(count);
        let apply_res: anyhow::Result<()> = (|| {
            for (_backup_id, file_path, target, existed, old_content) in &resolved_items {
                let prev = match std::fs::symlink_metadata(target) {
                    Ok(m) if m.is_file() => Some(std::fs::read(target)?),
                    _ => None,
                };
                undo_stack.push((target.clone(), prev));
                if *existed {
                    crate::snapshots::write_atomic_with_retry(
                        target,
                        &old_content.clone().unwrap_or_default(),
                    )?;
                    preview_lines.push(format!("RESTORE {file_path}"));
                } else {
                    if std::fs::symlink_metadata(target).is_ok() {
                        crate::snapshots::remove_file_with_retry(target)?;
                    }
                    preview_lines.push(format!("REMOVE {file_path}"));
                }
            }
            Ok(())
        })();

        if let Err(e) = apply_res {
            let mut rollback_errs = Vec::new();
            for (p, prev) in undo_stack.into_iter().rev() {
                let r = match prev {
                    Some(bytes) => crate::snapshots::write_atomic_with_retry(&p, &bytes),
                    None => crate::snapshots::remove_file_with_retry(&p),
                };
                if let Err(re) = r {
                    rollback_errs.push(format!("{}: {re}", p.display()));
                }
            }
            if rollback_errs.is_empty() {
                return Err(anyhow::anyhow!("Reversao abortada e desfeita com seguranca: {e}"));
            }
            return Err(anyhow::anyhow!(
                "Falha na reversao ({e}) E erro parcial ao desfazer: {}",
                rollback_errs.join("; ")
            ));
        }

        self.db.delete_turn_file_backups_for_turn(turn_id)?;
        self.cache.bump_workspace(None);
        let summary = format!("Reverter {count} arquivo(s) do turno #{turn_id}");
        let _ = self.db.record_audit(
            "revert_turn",
            ws_path.as_deref(),
            &summary,
            "low",
            "user_action",
            "ok",
            0,
            &preview_lines.join("\n"),
            "Alteracoes do turno revertidas com sucesso.",
        );
        self.notify_ui();
        Ok(count)
    }

    pub async fn credentials(&self) -> anyhow::Result<McpCredentials> {
        let capability_token = self.db.capability_token()?;
        let tunnel = self.tunnel.get_state().await;
        Ok(McpCredentials {
            capability_token,
            mcp_url: tunnel.mcp_url,
            local_mcp_url: tunnel.local_mcp_url,
        })
    }

    pub async fn snapshot(&self) -> anyhow::Result<AppSnapshot> {
        let armed = self.db.is_armed()?;
        let approval_mode = self.approval_mode()?;
        let raw_token = self.db.capability_token()?;
        let capability_token = crate::security::mask_token(&raw_token);
        let mut tunnel = self.tunnel.get_state().await;
        tunnel.mcp_url = tunnel
            .mcp_url
            .as_deref()
            .map(crate::security::mask_mcp_url);
        tunnel.local_mcp_url = crate::security::mask_mcp_url(&tunnel.local_mcp_url);
        let workspaces = self.list_workspaces()?;
        let pending_approvals = self.db.list_pending_approvals()?;
        let chat_sessions = self.db.list_chat_sessions(60)?;
        let chat_turns = self.db.list_chat_turns(250)?;
        let mut audit_logs = self.db.list_audit_logs(LIVE_AUDIT_SNAPSHOT_LIMIT + 1)?;
        let audit_has_more = audit_logs.len() > LIVE_AUDIT_SNAPSHOT_LIMIT;
        if audit_has_more {
            audit_logs.truncate(LIVE_AUDIT_SNAPSHOT_LIMIT);
        }
        let audit_total_count = self.db.count_audit_logs()?;
        let sessions = self.pty.list_sessions().await;
        let desktop_status = self.desktop.status();
        let approved_prefixes = self.approved_prefixes()?;
        let reversible_turn_ids = self.db.list_reversible_turn_ids()?;

        Ok(AppSnapshot {
            armed,
            approval_mode,
            mcp_port: self.mcp_port,
            capability_token,
            tunnel,
            workspaces,
            pending_approvals,
            chat_sessions,
            chat_turns,
            audit_logs,
            audit_total_count,
            audit_has_more,
            sessions,
            edge_available: find_edge_executable().is_some(),
            cloudflared_available: find_cloudflared().is_some(),
            computer_use_active: desktop_status.active,
            computer_use_aborted: desktop_status.aborted,
            computer_use_action: desktop_status.last_action,
            approved_prefixes,
            reversible_turn_ids,
            tools: tool_specs(),
        })
    }
}

pub fn tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "exec_command",
            category: "Terminal",
            description: "Executa comandos no shell Windows (PowerShell/CMD/ConPTY) dentro de uma pasta autorizada; retorna saída ou session_id.",
            read_only: false,
            origin: "Codex CLI (shell/exec_command)",
        },
        ToolSpec {
            name: "write_stdin",
            category: "Terminal",
            description: "Envia entrada ou consulta nova saída de uma sessão de terminal ativa via session_id.",
            read_only: false,
            origin: "Codex CLI (write_stdin)",
        },
        ToolSpec {
            name: "apply_patch",
            category: "Arquivos",
            description: "Aplica criações, edições, movimentações e exclusões usando o formato estruturado de patch do Codex.",
            read_only: false,
            origin: "Codex CLI (apply_patch)",
        },
        ToolSpec {
            name: "read_file",
            category: "Arquivos",
            description: "Lê trechos numerados de arquivos dentro das pastas autorizadas sem estourar o contexto.",
            read_only: true,
            origin: "Codex / leitura local",
        },
        ToolSpec {
            name: "view_image",
            category: "Arquivos",
            description: "Carrega imagens locais do workspace (.png, .jpg, .webp, .gif) para inspeção visual no modelo.",
            read_only: true,
            origin: "Codex CLI (view_image)",
        },
        ToolSpec {
            name: "list_dir",
            category: "Arquivos",
            description: "Lista diretórios e arquivos respeitando .gitignore dentro das pastas autorizadas.",
            read_only: true,
            origin: "Codex CLI (list_dir)",
        },
        ToolSpec {
            name: "grep_files",
            category: "Busca",
            description: "Busca padrões regex no código dentro das pastas autorizadas.",
            read_only: true,
            origin: "Codex CLI (grep_files)",
        },
        ToolSpec {
            name: "find_files",
            category: "Busca",
            description: "Localiza arquivos por nome ou glob respeitando .gitignore.",
            read_only: true,
            origin: "Descoberta de arquivos",
        },
        ToolSpec {
            name: "browser_inspect",
            category: "Visão Web",
            description: "Inspeciona e interage com páginas web via Edge headless (click, fill, type, scroll, eval, console e screenshot).",
            read_only: false,
            origin: "CDP nativo (Edge Windows)",
        },
        ToolSpec {
            name: "computer_use",
            category: "Automação Desktop",
            description: "Interage com programas e interfaces gráficas do Windows (screenshot, listar/focar janelas, mouse, clique, arrasto, rolagem e teclado).",
            read_only: false,
            origin: "Desktop Automation MCP (Codex Computer Use)",
        },
        ToolSpec {
            name: "start_chat",
            category: "Sessão",
            description: "Cria um novo chat nomeado na sidebar e abre o 1º turno na timeline com a descrição do pedido.",
            read_only: false,
            origin: "Gerenciador de chat ChatGPT Code",
        },
        ToolSpec {
            name: "start_turn",
            category: "Sessão",
            description: "Abre um novo turno/mensagem dentro do chat atual sem criar outro chat na sidebar.",
            read_only: false,
            origin: "Gerenciador de chat ChatGPT Code",
        },
        ToolSpec {
            name: "finish_turn",
            category: "Sessão",
            description: "Conclui o turno atual mantendo o chat pronto para novas mensagens na mesma timeline.",
            read_only: false,
            origin: "Gerenciador de chat ChatGPT Code",
        },
        ToolSpec {
            name: "check_approval",
            category: "Segurança",
            description: "Consulta ou aguarda uma aprovação pendente no app desktop e executa a ação após confirmação.",
            read_only: false,
            origin: "Controle de aprovação local",
        },
        ToolSpec {
            name: "roblox_list_tools",
            category: "Roblox Studio",
            description: "Lista ou consulta o schema das ferramentas oficiais do Roblox Studio MCP (Luau, cenas, modelos 3D, materiais e scripts).",
            read_only: true,
            origin: "Roblox Studio MCP Bridge",
        },
        ToolSpec {
            name: "roblox_call_tool",
            category: "Roblox Studio",
            description: "Executa qualquer ferramenta oficial do Roblox Studio MCP via StudioMCP.exe (criar scripts, modelos, cenas, executar Luau e testar).",
            read_only: false,
            origin: "Roblox Studio MCP Bridge",
        },
        ToolSpec {
            name: "process_manage",
            category: "Terminal",
            description: "Lista processos e daemons, consulta status/PID, lê logs paginados, encerra árvores de processos e limpa órfãos.",
            read_only: false,
            origin: "Unified Process Manager",
        },
    ]
}
