export type ApprovalMode = "request_review" | "default" | "auto" | "turbo";

export type TunnelStatus = "stopped" | "starting" | "connected" | "error";

export interface TunnelState {
  status: TunnelStatus;
  public_base_url: string | null;
  mcp_url: string | null;
  local_mcp_url: string;
  error_message: string | null;
  started_at: string | null;
}

export interface WorkspaceFolder {
  id: number;
  path: string;
  name: string;
  enabled: boolean;
  is_active: boolean;
  created_at: string;
}

export interface PendingApproval {
  id: number;
  created_at: string;
  tool_name: string;
  summary: string;
  detail_json: string;
  risk_level: string;
  status: string;
}

export interface ChatSession {
  id: number;
  title: string;
  workspace_path: string | null;
  started_at: string;
  ended_at: string | null;
  status: "active" | "completed" | string;
  summary: string | null;
}

export interface ChatTurn {
  id: number;
  chat_session_id: number;
  message: string;
  started_at: string;
  ended_at: string | null;
  status: "active" | "completed" | string;
  summary: string | null;
}

export interface AuditEntry {
  id: number;
  created_at: string;
  tool_name: string;
  workspace_path: string | null;
  summary: string;
  risk_level: string;
  decision: string;
  status: string;
  duration_ms: number;
  request_preview: string;
  response_preview: string;
  chat_session_id?: number | null;
  chat_turn_id?: number | null;
}

export interface PtySessionInfo {
  session_id: number;
  cmd: string;
  workdir: string;
  tty: boolean;
  alive: boolean;
  exit_code: number | null;
  started_at: string;
  output_tail: string;
}

export interface ToolSpec {
  name: string;
  category: string;
  description: string;
  read_only: boolean;
  origin: string;
}

export interface AuditLogPage {
  items: AuditEntry[];
  has_more: boolean;
  total_count: number;
}

export interface AppSnapshot {
  armed: boolean;
  approval_mode: ApprovalMode;
  mcp_port: number;
  capability_token: string;
  tunnel: TunnelState;
  workspaces: WorkspaceFolder[];
  pending_approvals: PendingApproval[];
  chat_sessions: ChatSession[];
  chat_turns: ChatTurn[];
  audit_logs: AuditEntry[];
  audit_total_count: number;
  audit_has_more: boolean;
  sessions: PtySessionInfo[];
  edge_available: boolean;
  cloudflared_available: boolean;
  computer_use_active: boolean;
  computer_use_aborted: boolean;
  computer_use_action: string | null;
  tools: ToolSpec[];
  reversible_turn_ids?: number[];
  approved_prefixes?: string[];
}

export interface DiffFileEntry {
  path: string;
  status: string;
  additions: number;
  deletions: number;
  diff_text: string;
  source: string;
}

export interface WorkspaceDiffSnapshot {
  workspace_name: string;
  workspace_path: string;
  is_git_repo: boolean;
  total_additions: number;
  total_deletions: number;
  files: DiffFileEntry[];
}

export type StorageCleanScope =
  | "cache_and_temp"
  | "completed_chats"
  | "all_history";

export interface StorageStats {
  db_path?: string;
  db_bytes: number;
  audit_count: number;
  chat_count: number;
  completed_chat_count: number;
  resolved_approvals_count: number;
  temp_dir_count: number;
  temp_bytes: number;
  finished_pty_count: number;
  context_entries_count?: number;
}

export interface McpCredentials {
  capability_token: string;
  mcp_url: string | null;
  local_mcp_url: string;
}

export interface CleanStorageResult {
  stats: StorageStats;
  snapshot: AppSnapshot;
}

export type NavSection = "connection" | "approvals" | "activity" | "tools";
