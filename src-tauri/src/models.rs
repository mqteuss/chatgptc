use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    RequestReview,
    Default,
    Auto,
    Turbo,
}

impl ApprovalMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::RequestReview => "request_review",
            Self::Default => "default",
            Self::Auto => "auto",
            Self::Turbo => "turbo",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "request_review" => Self::RequestReview,
            "auto" => Self::Auto,
            "turbo" => Self::Turbo,
            _ => Self::Default,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelStatus {
    Stopped,
    Starting,
    Connected,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TunnelState {
    pub status: TunnelStatus,
    pub public_base_url: Option<String>,
    pub mcp_url: Option<String>,
    pub local_mcp_url: String,
    pub error_message: Option<String>,
    pub started_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceFolder {
    pub id: i64,
    pub path: String,
    pub name: String,
    pub enabled: bool,
    pub is_active: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingApproval {
    pub id: i64,
    pub created_at: String,
    pub tool_name: String,
    pub summary: String,
    pub detail_json: String,
    pub risk_level: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSession {
    pub id: i64,
    pub title: String,
    pub workspace_path: Option<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub status: String,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatTurn {
    pub id: i64,
    pub chat_session_id: i64,
    pub message: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub status: String,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: i64,
    pub created_at: String,
    pub tool_name: String,
    pub workspace_path: Option<String>,
    pub summary: String,
    pub risk_level: String,
    pub decision: String,
    pub status: String,
    pub duration_ms: i64,
    pub request_preview: String,
    pub response_preview: String,
    pub chat_session_id: Option<i64>,
    pub chat_turn_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PtySessionInfo {
    pub session_id: u64,
    pub cmd: String,
    pub workdir: String,
    pub tty: bool,
    pub alive: bool,
    pub exit_code: Option<i32>,
    pub started_at: String,
    pub output_tail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolSpec {
    pub name: &'static str,
    pub category: &'static str,
    pub description: &'static str,
    pub read_only: bool,
    pub origin: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditLogPage {
    pub items: Vec<AuditEntry>,
    pub has_more: bool,
    pub total_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppSnapshot {
    pub armed: bool,
    pub approval_mode: ApprovalMode,
    pub mcp_port: u16,
    pub capability_token: String,
    pub tunnel: TunnelState,
    pub workspaces: Vec<WorkspaceFolder>,
    pub pending_approvals: Vec<PendingApproval>,
    pub chat_sessions: Vec<ChatSession>,
    pub chat_turns: Vec<ChatTurn>,
    pub audit_logs: Vec<AuditEntry>,
    pub audit_total_count: usize,
    pub audit_has_more: bool,
    pub sessions: Vec<PtySessionInfo>,
    pub computer_use_active: bool,
    pub computer_use_aborted: bool,
    pub computer_use_action: Option<String>,
    pub edge_available: bool,
    pub cloudflared_available: bool,
    pub approved_prefixes: Vec<String>,
    pub reversible_turn_ids: Vec<i64>,
    pub tools: Vec<ToolSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffFileEntry {
    pub path: String,
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
    pub diff_text: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceDiffSnapshot {
    pub workspace_name: String,
    pub workspace_path: String,
    pub is_git_repo: bool,
    pub total_additions: usize,
    pub total_deletions: usize,
    pub files: Vec<DiffFileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageStats {
    pub db_path: String,
    pub db_bytes: u64,
    pub audit_count: usize,
    pub chat_count: usize,
    pub completed_chat_count: usize,
    pub resolved_approvals_count: usize,
    pub temp_dir_count: usize,
    pub temp_bytes: u64,
    pub finished_pty_count: usize,
    #[serde(default)]
    pub context_entries_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct McpCredentials {
    pub capability_token: String,
    pub mcp_url: Option<String>,
    pub local_mcp_url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CleanStorageResult {
    pub stats: StorageStats,
    pub snapshot: AppSnapshot,
}
