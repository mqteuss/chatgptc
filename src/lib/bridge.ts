import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import type {
  AppSnapshot,
  ApprovalMode,
  AuditLogPage,
  CleanStorageResult,
  McpCredentials,
  StorageCleanScope,
  StorageStats,
  WorkspaceDiffSnapshot,
} from "../types";

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

const FALLBACK_SNAPSHOT: AppSnapshot = {
  armed: true,
  approval_mode: "default",
  mcp_port: 47921,
  capability_token: "",
  tunnel: {
    status: "stopped",
    public_base_url: null,
    mcp_url: null,
    local_mcp_url: "http://127.0.0.1:47921/mcp",
    error_message: null,
    started_at: null,
  },
  workspaces: [],
  pending_approvals: [],
  chat_sessions: [],
  chat_turns: [],
  audit_logs: [],
  audit_total_count: 0,
  audit_has_more: false,
  sessions: [],
  edge_available: false,
  cloudflared_available: false,
  computer_use_active: false,
  computer_use_aborted: false,
  computer_use_action: null,
  reversible_turn_ids: [],
  approved_prefixes: [],
  tools: [
    {
      name: "exec_command",
      category: "Terminal",
      description:
        "Executa comandos no shell Windows (PowerShell/CMD/ConPTY) dentro de uma pasta autorizada; retorna saída ou session_id.",
      read_only: false,
      origin: "Codex CLI (shell/exec_command)",
    },
    {
      name: "write_stdin",
      category: "Terminal",
      description:
        "Envia entrada ou consulta nova saída de uma sessão de terminal ativa via session_id.",
      read_only: false,
      origin: "Codex CLI (write_stdin)",
    },
    {
      name: "apply_patch",
      category: "Arquivos",
      description:
        "Aplica criações, edições, movimentações e exclusões usando o formato estruturado de patch do Codex.",
      read_only: false,
      origin: "Codex CLI (apply_patch)",
    },
    {
      name: "read_file",
      category: "Arquivos",
      description:
        "Lê trechos numerados de arquivos dentro das pastas autorizadas sem estourar o contexto.",
      read_only: true,
      origin: "Codex / leitura local",
    },
    {
      name: "view_image",
      category: "Arquivos",
      description:
        "Carrega imagens locais do workspace (.png, .jpg, .webp, .gif) para inspeção visual no modelo.",
      read_only: true,
      origin: "Codex CLI (view_image)",
    },
    {
      name: "list_dir",
      category: "Arquivos",
      description:
        "Lista diretórios e arquivos respeitando .gitignore dentro das pastas autorizadas.",
      read_only: true,
      origin: "Codex CLI (list_dir)",
    },
    {
      name: "grep_files",
      category: "Busca",
      description: "Busca padrões regex no código dentro das pastas autorizadas.",
      read_only: true,
      origin: "Codex CLI (grep_files)",
    },
    {
      name: "find_files",
      category: "Busca",
      description: "Localiza arquivos por nome ou glob respeitando .gitignore.",
      read_only: true,
      origin: "Descoberta de arquivos",
    },
    {
      name: "browser_inspect",
      category: "Visão Web",
      description:
        "Inspeciona e interage com páginas web via Edge headless (click, fill, type, scroll, eval, console e screenshot).",
      read_only: false,
      origin: "CDP nativo (Edge Windows)",
    },
    {
      name: "computer_use",
      category: "Automação Desktop",
      description:
        "Interage com programas e interfaces gráficas do Windows (screenshot, listar/focar janelas, mouse, clique, arrasto, rolagem e teclado).",
      read_only: false,
      origin: "Desktop Automation MCP (Codex Computer Use)",
    },
    {
      name: "start_chat",
      category: "Sessão",
      description:
        "Cria um novo chat nomeado na sidebar e abre o 1º turno na timeline com a descrição do pedido.",
      read_only: false,
      origin: "Gerenciador de chat ChatGPT Code",
    },
    {
      name: "start_turn",
      category: "Sessão",
      description:
        "Abre um novo turno/mensagem dentro do chat atual sem criar outro chat na sidebar.",
      read_only: false,
      origin: "Gerenciador de chat ChatGPT Code",
    },
    {
      name: "finish_turn",
      category: "Sessão",
      description:
        "Conclui o turno atual mantendo o chat pronto para novas mensagens na mesma timeline.",
      read_only: false,
      origin: "Gerenciador de chat ChatGPT Code",
    },
    {
      name: "check_approval",
      category: "Segurança",
      description:
        "Consulta ou aguarda uma aprovação pendente no app desktop e executa a ação após confirmação.",
      read_only: false,
      origin: "Controle de aprovação local",
    },
    {
      name: "roblox_list_tools",
      category: "Roblox Studio",
      description:
        "Lista ou consulta o schema das ferramentas oficiais do Roblox Studio MCP (Luau, cenas, modelos 3D, materiais e scripts).",
      read_only: true,
      origin: "Roblox Studio MCP Bridge",
    },
    {
      name: "roblox_call_tool",
      category: "Roblox Studio",
      description:
        "Executa qualquer ferramenta oficial do Roblox Studio MCP via StudioMCP.exe (criar scripts, modelos, cenas, executar Luau e testar).",
      read_only: false,
      origin: "Roblox Studio MCP Bridge",
    },
    {
      name: "process_manage",
      category: "Terminal",
      description:
        "Lista processos e daemons, consulta status/PID, lê logs paginados, encerra árvores de processos e limpa órfãos.",
      read_only: false,
      origin: "Unified Process Manager",
    },
  ],
};

export const EMPTY_WORKSPACE_DIFF: WorkspaceDiffSnapshot = {
  workspace_name: "Workspace",
  workspace_path: "",
  is_git_repo: false,
  total_additions: 0,
  total_deletions: 0,
  files: [],
};

export async function fetchSnapshot(): Promise<AppSnapshot> {
  if (!isTauriRuntime()) {
    return FALLBACK_SNAPSHOT;
  }
  return invoke<AppSnapshot>("get_app_snapshot");
}

export async function getMcpCredentials(): Promise<McpCredentials> {
  if (!isTauriRuntime()) {
    return {
      capability_token: FALLBACK_SNAPSHOT.capability_token,
      mcp_url: FALLBACK_SNAPSHOT.tunnel.mcp_url,
      local_mcp_url: FALLBACK_SNAPSHOT.tunnel.local_mcp_url,
    };
  }
  return invoke<McpCredentials>("get_mcp_credentials");
}

export async function subscribeSnapshotChanges(
  onChange: () => void,
): Promise<() => void> {
  if (!isTauriRuntime()) {
    return () => {};
  }
  const unlisten = await listen("app-state-changed", () => {
    onChange();
  });
  return unlisten;
}

export async function pickAndAddFolder(): Promise<AppSnapshot | null> {
  if (!isTauriRuntime()) return null;
  const selected = await open({
    directory: true,
    multiple: false,
    title: "Autorizar pasta para o ChatGPT Code",
  });
  if (typeof selected === "string" && selected.length > 0) {
    return invoke<AppSnapshot>("add_workspace_folder", { path: selected });
  }
  return null;
}

export async function toggleWorkspace(
  id: number,
  enabled: boolean,
): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("toggle_workspace_folder", { id, enabled });
}

export async function setActiveWorkspace(id: number): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("set_active_workspace_folder", { id });
}

export async function removeWorkspace(id: number): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("remove_workspace_folder", { id });
}

export async function setApprovalMode(mode: ApprovalMode): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("set_approval_mode", { mode });
}

export async function setArmed(armed: boolean): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("set_armed", { armed });
}

export async function startTunnel(): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("start_tunnel");
}

export async function stopTunnel(): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("stop_tunnel");
}

export async function regenerateToken(): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("regenerate_capability_token");
}

export async function resolveApproval(
  id: number,
  approved: boolean,
  rememberPrefix?: boolean,
): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("resolve_approval", {
    id,
    approved,
    rememberPrefix: Boolean(rememberPrefix),
  });
}

export async function revertTurnChanges(turnId: number): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("revert_turn_changes", { turnId });
}

export async function killPtySession(sessionId: number): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("kill_pty_session", { sessionId });
}

export async function clearAuditHistory(): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("clear_audit_history");
}

export async function loadOlderAuditLogs(
  beforeId: number,
  limit = 80,
): Promise<AuditLogPage> {
  if (!isTauriRuntime()) {
    return { items: [], has_more: false, total_count: 0 };
  }
  return invoke<AuditLogPage>("load_older_audit_logs", { beforeId, limit });
}

export async function fetchWorkspaceDiff(): Promise<WorkspaceDiffSnapshot> {
  if (!isTauriRuntime()) {
    return EMPTY_WORKSPACE_DIFF;
  }
  return invoke<WorkspaceDiffSnapshot>("get_workspace_diff");
}

export async function stopComputerUse(): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("stop_computer_use");
}

export async function resumeComputerUse(): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("resume_computer_use");
}

export async function renameChatSession(
  chatId: number,
  title: string,
): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("rename_chat_session", { chatId, title });
}

export async function deleteChatSession(chatId: number): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("delete_chat_session", { chatId });
}

export async function clearFinishedPtySessions(): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("clear_finished_pty_sessions");
}

export async function getStorageStats(): Promise<StorageStats> {
  if (!isTauriRuntime()) {
    return {
      db_bytes: 0,
      audit_count: 0,
      chat_count: 0,
      completed_chat_count: 0,
      resolved_approvals_count: 0,
      temp_dir_count: 0,
      temp_bytes: 0,
      finished_pty_count: 0,
    };
  }
  return invoke<StorageStats>("get_storage_stats");
}

export async function cleanAppStorage(
  scope: StorageCleanScope,
): Promise<CleanStorageResult> {
  if (!isTauriRuntime()) {
    return {
      stats: await getStorageStats(),
      snapshot: FALLBACK_SNAPSHOT,
    };
  }
  return invoke<CleanStorageResult>("clean_app_storage", { scope });
}
