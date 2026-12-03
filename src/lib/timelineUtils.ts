import type {
  ApprovalMode,
  AuditEntry,
  ChatSession,
  ChatTurn,
  DiffFileEntry,
  PendingApproval,
  WorkspaceDiffSnapshot,
} from "../types";

export interface ParsedPayload {
  kind: "diff" | "command" | "json";
  command?: string;
  workdir?: string;
  diffText?: string;
  prettyJson: string;
}

export interface TimelineTurn {
  id: string;
  startedAt: string;
  workspaceName: string;
  workspacePath: string | null;
  items: AuditEntry[];
  chatSessionId?: number;
  chatTurnId?: number;
  title?: string;
  prompt?: string;
  status?: "active" | "completed";
  endedAt?: string | null;
  summary?: string | null;
}

export function isSessionLifecycleTool(toolName: string): boolean {
  return (
    toolName === "start_chat" ||
    toolName === "finish_chat" ||
    toolName === "start_turn" ||
    toolName === "finish_turn"
  );
}

export interface ToolCategoryMeta {
  kind: "read" | "edit" | "shell" | "web" | "desktop";
  label: string;
}

export function parseJsonSafe(raw: string): Record<string, unknown> | null {
  try {
    const parsed = JSON.parse(raw);
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      return parsed as Record<string, unknown>;
    }
    return null;
  } catch {
    return null;
  }
}

function getNestedRecord(
  obj: Record<string, unknown> | null,
  key: string,
): Record<string, unknown> | null {
  if (!obj) return null;
  const val = obj[key];
  if (val && typeof val === "object" && !Array.isArray(val)) {
    return val as Record<string, unknown>;
  }
  return null;
}

function getStringField(
  obj: Record<string, unknown> | null,
  ...keys: string[]
): string | undefined {
  if (!obj) return undefined;
  for (const key of keys) {
    const value = obj[key];
    if (typeof value === "string" && value.trim().length > 0) {
      return value;
    }
  }
  return undefined;
}

function getNumberField(
  obj: Record<string, unknown> | null,
  ...keys: string[]
): number | undefined {
  if (!obj) return undefined;
  for (const key of keys) {
    const value = obj[key];
    if (typeof value === "number" && Number.isFinite(value)) {
      return value;
    }
  }
  return undefined;
}

export function extractPayloadView(toolName: string, rawText: string): ParsedPayload {
  const parsed = parseJsonSafe(rawText);
  if (!parsed) {
    if (
      toolName === "apply_patch" ||
      rawText.includes("*** Begin Patch") ||
      rawText.includes("\n@@ ")
    ) {
      return { kind: "diff", diffText: rawText, prettyJson: rawText };
    }
    return { kind: "json", prettyJson: rawText };
  }

  const prettyJson = JSON.stringify(parsed, null, 2);
  const params = getNestedRecord(parsed, "params");

  const diffText =
    getStringField(parsed, "diff_preview", "patch") ??
    getStringField(params, "patch", "diff");
  if (diffText) {
    return { kind: "diff", diffText, prettyJson };
  }

  const command =
    getStringField(params, "cmd", "command", "chars") ??
    getStringField(parsed, "cmd", "command");
  const workdir =
    getStringField(parsed, "resolved_workdir", "workdir") ??
    getStringField(params, "workdir");

  if (command) {
    return { kind: "command", command, workdir, prettyJson };
  }

  const outputText = getStringField(parsed, "output", "stdout", "stderr");
  const isShellOutput =
    outputText !== undefined &&
    Object.keys(parsed).every((k) =>
      ["session_id", "output", "stdout", "stderr", "exit_code", "ok", "alive"].includes(
        k,
      ),
    );
  if (isShellOutput && outputText) {
    return { kind: "json", prettyJson: outputText.trimEnd() };
  }

  return { kind: "json", prettyJson };
}

export function extractApprovalPreview(item: PendingApproval): ParsedPayload {
  return extractPayloadView(item.tool_name, item.detail_json);
}

export function extractInlineHint(entry: AuditEntry): string | null {
  const parsed = parseJsonSafe(entry.request_preview);
  if (!parsed) return null;

  const params = getNestedRecord(parsed, "params");
  const cmd = getStringField(params, "cmd") ?? getStringField(parsed, "cmd");
  if (cmd) return `$ ${cmd}`;

  const path =
    getStringField(params, "path", "file_path", "pattern", "query", "url") ??
    getStringField(parsed, "path", "pattern", "query", "url");
  if (path) return path;

  return null;
}

export function classifyToolStep(toolName: string): ToolCategoryMeta {
  switch (toolName) {
    case "exec_command":
    case "write_stdin":
    case "kill_session":
      return { kind: "shell", label: "Terminal" };
    case "apply_patch":
      return { kind: "edit", label: "Edição" };
    case "view_image":
      return { kind: "read", label: "Imagem" };
    case "browser_inspect":
    case "web_search":
    case "web_browse":
    case "screenshot":
      return { kind: "web", label: "Web" };
    case "computer_use":
      return { kind: "desktop", label: "Desktop" };
    default:
      return { kind: "read", label: "Leitura" };
  }
}

export function formatShortTime(iso: string): string {
  try {
    return new Date(iso).toLocaleTimeString("pt-BR", {
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
    });
  } catch {
    return iso;
  }
}

export function formatCompactClock(iso: string): string {
  try {
    return new Date(iso).toLocaleTimeString("pt-BR", {
      hour: "2-digit",
      minute: "2-digit",
    });
  } catch {
    return iso;
  }
}

export function extractFolderName(path: string | null): string {
  if (!path) return "Workspace";
  const parts = path.split(/[\\/]+/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

export function groupAuditTurns(
  entries: AuditEntry[],
  chatSessions: ChatSession[] = [],
  chatTurns: ChatTurn[] = [],
): TimelineTurn[] {
  const sessionMap = new Map<number, ChatSession>();
  for (const session of chatSessions) {
    sessionMap.set(session.id, session);
  }

  const chatTurnMap = new Map<number, ChatTurn>();
  for (const ct of chatTurns) {
    chatTurnMap.set(ct.id, ct);
  }

  const chronological = [...entries].sort((a, b) => {
    const ta = Date.parse(a.created_at) || 0;
    const tb = Date.parse(b.created_at) || 0;
    if (ta !== tb) return ta - tb;
    return a.id - b.id;
  });

  const turns: TimelineTurn[] = [];
  const keyedTurns = new Map<number, TimelineTurn>();
  const legacySessionTurns = new Map<number, TimelineTurn>();
  const sessionsWithRealTurns = new Set<number>();
  let currentLegacy: TimelineTurn | null = null;
  const TURN_GAP_MS = 120_000;

  const ensureChatTurnBucket = (
    chatTurnId: number,
    fallbackChatId: number | null,
    fallbackWs: string | null,
    fallbackStartedAt: string,
  ): TimelineTurn => {
    const existing = keyedTurns.get(chatTurnId);
    if (existing) return existing;

    const turnMeta = chatTurnMap.get(chatTurnId);
    const chatId = turnMeta?.chat_session_id ?? fallbackChatId ?? undefined;
    const sessionMeta = chatId != null ? sessionMap.get(chatId) : undefined;
    const wsPath = sessionMeta?.workspace_path ?? fallbackWs;
    if (chatId != null) {
      sessionsWithRealTurns.add(chatId);
    }

    const turn: TimelineTurn = {
      id: `ct-${chatTurnId}`,
      startedAt: turnMeta?.started_at ?? fallbackStartedAt,
      workspacePath: wsPath,
      workspaceName: extractFolderName(wsPath),
      items: [],
      chatSessionId: chatId,
      chatTurnId,
      title: sessionMeta?.title ?? (chatId != null ? `Chat #${chatId}` : undefined),
      prompt: turnMeta?.message?.trim() ?? "",
      status: turnMeta?.status === "active" ? "active" : "completed",
      endedAt: turnMeta?.ended_at ?? null,
      summary: turnMeta?.summary ?? null,
    };
    keyedTurns.set(chatTurnId, turn);
    turns.push(turn);
    return turn;
  };

  const ensureLegacySessionTurn = (
    chatId: number,
    fallbackWs: string | null,
    fallbackStartedAt: string,
  ): TimelineTurn => {
    const existing = legacySessionTurns.get(chatId);
    if (existing) return existing;

    const meta = sessionMap.get(chatId);
    const wsPath = meta?.workspace_path ?? fallbackWs;
    const turn: TimelineTurn = {
      id: `chat-${chatId}`,
      startedAt: meta?.started_at ?? fallbackStartedAt,
      workspacePath: wsPath,
      workspaceName: extractFolderName(wsPath),
      items: [],
      chatSessionId: chatId,
      title: meta?.title ?? `Chat #${chatId}`,
      prompt: "",
      status: meta?.status === "active" ? "active" : "completed",
      endedAt: meta?.ended_at ?? null,
      summary: meta?.summary ?? null,
    };
    legacySessionTurns.set(chatId, turn);
    turns.push(turn);
    return turn;
  };

  for (const entry of chronological) {
    if (entry.chat_turn_id != null) {
      currentLegacy = null;
      const bucket = ensureChatTurnBucket(
        entry.chat_turn_id,
        entry.chat_session_id ?? null,
        entry.workspace_path,
        entry.created_at,
      );
      bucket.items.push(entry);
      if (!bucket.workspacePath && entry.workspace_path) {
        bucket.workspacePath = entry.workspace_path;
        bucket.workspaceName = extractFolderName(entry.workspace_path);
      }
      continue;
    }

    if (entry.chat_session_id != null) {
      currentLegacy = null;
      sessionsWithRealTurns.add(entry.chat_session_id);
      const bucket = ensureLegacySessionTurn(
        entry.chat_session_id,
        entry.workspace_path,
        entry.created_at,
      );
      bucket.items.push(entry);
      if (!bucket.workspacePath && entry.workspace_path) {
        bucket.workspacePath = entry.workspace_path;
        bucket.workspaceName = extractFolderName(entry.workspace_path);
      }
      continue;
    }

    const entryTs = Date.parse(entry.created_at) || 0;
    if (currentLegacy) {
      const prev = currentLegacy.items[currentLegacy.items.length - 1];
      const prevTs = Date.parse(prev.created_at) || 0;
      const sameWorkspace = currentLegacy.workspacePath === entry.workspace_path;
      const closeInTime = Math.abs(entryTs - prevTs) <= TURN_GAP_MS;

      if (sameWorkspace && closeInTime) {
        currentLegacy.items.push(entry);
        continue;
      }
    }

    currentLegacy = {
      id: `turn-${entry.id}`,
      startedAt: entry.created_at,
      workspacePath: entry.workspace_path,
      workspaceName: extractFolderName(entry.workspace_path),
      items: [entry],
    };
    turns.push(currentLegacy);
  }

  const oldestEntryTs =
    chronological.length > 0 ? Date.parse(chronological[0].created_at) || 0 : 0;

  for (const ct of chatTurns) {
    sessionsWithRealTurns.add(ct.chat_session_id);
    if (keyedTurns.has(ct.id)) continue;
    const ctTs = Date.parse(ct.started_at) || 0;
    const parent = sessionMap.get(ct.chat_session_id);
    if (
      ct.status === "active" ||
      chronological.length === 0 ||
      ctTs >= oldestEntryTs ||
      parent != null
    ) {
      ensureChatTurnBucket(
        ct.id,
        ct.chat_session_id,
        parent?.workspace_path ?? null,
        ct.started_at,
      );
    }
  }

  for (const session of chatSessions) {
    if (sessionsWithRealTurns.has(session.id) || legacySessionTurns.has(session.id)) {
      continue;
    }
    const sessionTs = Date.parse(session.started_at) || 0;
    if (
      session.status === "active" ||
      chronological.length === 0 ||
      sessionTs >= oldestEntryTs
    ) {
      ensureLegacySessionTurn(session.id, session.workspace_path, session.started_at);
    }
  }

  turns.sort((a, b) => {
    const ta = Date.parse(a.startedAt) || 0;
    const tb = Date.parse(b.startedAt) || 0;
    if (ta !== tb) return ta - tb;
    return a.id.localeCompare(b.id);
  });

  return turns;
}

export function getApprovalModeLabel(mode: ApprovalMode): string {
  switch (mode) {
    case "request_review":
      return "Solicitar revisão";
    case "default":
      return "Padrão";
    case "auto":
      return "Automático";
    case "turbo":
      return "Turbo";
  }
}

export function formatRiskLevel(risk: string): string {
  switch (risk) {
    case "high":
      return "alto";
    case "medium":
      return "médio";
    case "low":
      return "baixo";
    default:
      return risk;
  }
}

export function formatDecisionLabel(decision: string): string {
  switch (decision) {
    case "auto_allow":
      return "automático";
    case "approved_by_user":
    case "manual_approved":
      return "aprovado";
    case "denied_by_user":
    case "manual_denied":
      return "recusado";
    case "pending_approval":
      return "aguardando";
    case "aborted":
      return "interrompido";
    case "blocked":
      return "bloqueado";
    case "user_action":
      return "usuário";
    case "paused_denied":
      return "pausado";
    default:
      return decision;
  }
}

export function formatStatusLabel(status: string): string {
  switch (status) {
    case "ok":
      return "concluído";
    case "denied":
    case "rejected":
      return "recusado";
    case "error":
      return "erro";
    case "timeout":
      return "tempo esgotado";
    case "pending":
      return "pendente";
    default:
      return status;
  }
}

export type TurnSegment =
  | { kind: "step"; entry: AuditEntry }
  | { kind: "read_group"; id: string; items: AuditEntry[]; preview: string };

export function summarizeTurn(items: AuditEntry[]): {
  headline: string;
  chips: string[];
} {
  let reads = 0;
  let edits = 0;
  let shells = 0;
  let webs = 0;
  let totalMs = 0;

  for (const item of items) {
    totalMs += item.duration_ms || 0;
    const { kind } = classifyToolStep(item.tool_name);
    if (kind === "edit") edits += 1;
    else if (kind === "shell") shells += 1;
    else if (kind === "web") webs += 1;
    else reads += 1;
  }

  let headline = "Atividade no workspace";
  if (edits > 0 && shells > 0) {
    headline = `Editou ${edits} ${edits === 1 ? "arquivo" : "arquivos"} e executou terminal`;
  } else if (edits > 0) {
    headline = `Editou ${edits} ${edits === 1 ? "arquivo" : "arquivos"} no workspace`;
  } else if (shells > 0 && webs > 0) {
    headline = "Executou terminal e validou no navegador";
  } else if (shells > 0) {
    headline = `Executou ${shells} ${shells === 1 ? "comando" : "comandos"} no terminal`;
  } else if (webs > 0) {
    headline = `Inspecionou ${webs === 1 ? "página web" : `${webs} páginas web`} via Edge`;
  } else if (reads > 0) {
    headline = `Analisou ${reads} ${reads === 1 ? "item" : "itens"} do projeto`;
  }

  const chips: string[] = [];
  if (reads > 0) chips.push(`${reads} ${reads === 1 ? "leitura" : "leituras"}`);
  if (edits > 0) chips.push(`${edits} ${edits === 1 ? "edição" : "edições"}`);
  if (shells > 0) chips.push(`${shells} ${shells === 1 ? "comando" : "comandos"}`);
  if (webs > 0) chips.push(`${webs} web`);
  chips.push(totalMs >= 1000 ? `${(totalMs / 1000).toFixed(1)}s` : `${totalMs}ms`);

  return { headline, chips };
}

export function segmentTurnSteps(
  items: AuditEntry[],
  groupReads: boolean,
): TurnSegment[] {
  if (!groupReads) {
    return items.map((entry) => ({ kind: "step", entry }));
  }

  const segments: TurnSegment[] = [];
  let readBuffer: AuditEntry[] = [];

  const flushReads = () => {
    if (readBuffer.length === 0) return;
    if (readBuffer.length === 1) {
      segments.push({ kind: "step", entry: readBuffer[0] });
    } else {
      const hints = readBuffer
        .map((e) => extractInlineHint(e))
        .filter((h): h is string => Boolean(h))
        .map((h) => {
          const clean = h.replace(/\\/g, "/");
          const idx = clean.lastIndexOf("/");
          return idx >= 0 ? clean.slice(idx + 1) : clean;
        });
      const uniqueHints = Array.from(new Set(hints)).slice(0, 3);
      const preview =
        uniqueHints.length > 0
          ? uniqueHints.join(", ")
          : `${readBuffer.length} leituras`;
      segments.push({
        kind: "read_group",
        id: `grp-${readBuffer[0].id}-${readBuffer[readBuffer.length - 1].id}`,
        items: readBuffer,
        preview,
      });
    }
    readBuffer = [];
  };

  for (const entry of items) {
    if (classifyToolStep(entry.tool_name).kind === "read") {
      readBuffer.push(entry);
    } else {
      flushReads();
      segments.push({ kind: "step", entry });
    }
  }
  flushReads();

  return segments;
}

function normalizeDiffPath(raw: string, workspacePath?: string | null): string {
  let clean = raw
    .trim()
    .replace(/^[ab]\//, "")
    .replace(/\\/g, "/")
    .replace(/\t.*$/, "")
    .replace(/^\.\//, "");
  if (workspacePath) {
    const wsNorm = workspacePath.trim().replace(/\\/g, "/").replace(/\/+$/, "");
    if (wsNorm && clean.toLowerCase().startsWith(wsNorm.toLowerCase() + "/")) {
      clean = clean.slice(wsNorm.length + 1);
    }
  }
  return clean;
}

function countUnifiedLineStats(lines: string[]): { additions: number; deletions: number } {
  let additions = 0;
  let deletions = 0;
  for (const line of lines) {
    if (line.startsWith("+") && !line.startsWith("+++")) {
      additions += 1;
    } else if (line.startsWith("-") && !line.startsWith("---")) {
      deletions += 1;
    }
  }
  return { additions, deletions };
}

export function extractPatchDiffFiles(entries: AuditEntry[]): DiffFileEntry[] {
  const chronological = [...entries].sort((a, b) => {
    const ta = Date.parse(a.created_at) || 0;
    const tb = Date.parse(b.created_at) || 0;
    if (ta !== tb) return ta - tb;
    return a.id - b.id;
  });

  const excludedStatuses = new Set(["denied", "rejected", "error", "timeout", "pending"]);
  const fileMap = new Map<string, DiffFileEntry>();

  for (const entry of chronological) {
    if (entry.tool_name !== "apply_patch") continue;
    if (excludedStatuses.has(entry.status)) continue;

    const payload = extractPayloadView(entry.tool_name, entry.request_preview);
    const diffText = payload.diffText;
    if (!diffText) continue;

    const lines = diffText.split(/\r?\n/);
    const sections: Array<{ path: string; status: string; lines: string[]; sawBody: boolean }> = [];
    let current: { path: string; status: string; lines: string[]; sawBody: boolean } | null = null;

    const entryWs = entry.workspace_path;

    const flush = () => {
      if (current && current.path && current.lines.length > 0) {
        sections.push(current);
      }
      current = null;
    };

    for (let i = 0; i < lines.length; i += 1) {
      const line = lines[i];
      if (line.startsWith("*** Begin Patch") || line.startsWith("*** End Patch")) {
        continue;
      }

      const codexHeader = /^\*\*\* (Update|Add|Delete) File:\s*(.+)$/.exec(line);
      if (codexHeader) {
        flush();
        const op = codexHeader[1];
        current = {
          path: normalizeDiffPath(codexHeader[2], entryWs),
          status: op === "Add" ? "A" : op === "Delete" ? "D" : "M",
          lines: [line],
          sawBody: false,
        };
        continue;
      }

      const gitHeader = /^diff --git a\/(.+?) b\/(.+)$/.exec(line);
      if (gitHeader) {
        flush();
        current = {
          path: normalizeDiffPath(gitHeader[2], entryWs),
          status: "M",
          lines: [line],
          sawBody: false,
        };
        continue;
      }

      const bannerHeader = /^=== (.+?) ===$/.exec(line);
      if (bannerHeader) {
        flush();
        current = {
          path: normalizeDiffPath(bannerHeader[1], entryWs),
          status: "M",
          lines: [line],
          sawBody: false,
        };
        continue;
      }

      if (line.startsWith("--- ")) {
        const nextLine = lines[i + 1] ?? "";
        if (nextLine.startsWith("+++ ")) {
          const oldPath = line.slice(4).trim();
          const newPath = nextLine.slice(4).trim();
          if (!current || current.sawBody) {
            flush();
            const inferredPath =
              newPath !== "/dev/null"
                ? normalizeDiffPath(newPath, entryWs)
                : normalizeDiffPath(oldPath, entryWs);
            current = {
              path: inferredPath,
              status: oldPath === "/dev/null" ? "A" : newPath === "/dev/null" ? "D" : "M",
              lines: [line],
              sawBody: false,
            };
            continue;
          }
          if (oldPath === "/dev/null") current.status = "A";
          if (newPath === "/dev/null") current.status = "D";
        }
      }

      if (!current) {
        current = {
          path: extractInlineHint(entry) ?? `patch-${entry.id}`,
          status: "M",
          lines: [],
          sawBody: false,
        };
      }

      if (
        line.startsWith("@@") ||
        (line.startsWith("+") && !line.startsWith("+++")) ||
        (line.startsWith("-") && !line.startsWith("---"))
      ) {
        current.sawBody = true;
      }
      current.lines.push(line);
    }
    flush();

    for (const sec of sections) {
      const key = sec.path.toLowerCase();
      const stats = countUnifiedLineStats(sec.lines);
      const prev = fileMap.get(key);
      const chunkDiff = sec.lines.join("\n");
      fileMap.set(key, {
        path: sec.path,
        status: prev?.status ?? sec.status,
        additions: (prev?.additions ?? 0) + stats.additions,
        deletions: (prev?.deletions ?? 0) + stats.deletions,
        diff_text: prev ? `${prev.diff_text}\n${chunkDiff}` : chunkDiff,
        source: "session",
      });
    }
  }

  return Array.from(fileMap.values());
}

export function mergeWorkspaceDiffs(
  gitDiff: WorkspaceDiffSnapshot,
  logs: AuditEntry[],
): {
  files: DiffFileEntry[];
  totalAdditions: number;
  totalDeletions: number;
} {
  const merged = [...gitDiff.files];
  const seen = new Set(
    merged.map((f) => normalizeDiffPath(f.path, gitDiff.workspace_path).toLowerCase()),
  );

  for (const sessionFile of extractPatchDiffFiles(logs)) {
    const key = normalizeDiffPath(sessionFile.path, gitDiff.workspace_path).toLowerCase();
    if (!seen.has(key)) {
      seen.add(key);
      merged.push(sessionFile);
    }
  }

  let totalAdditions = 0;
  let totalDeletions = 0;
  for (const f of merged) {
    totalAdditions += f.additions;
    totalDeletions += f.deletions;
  }

  return { files: merged, totalAdditions, totalDeletions };
}

export interface AgyPathDisplay {
  fileName: string;
  dirPath: string;
  ext: string;
}

export interface AgyStepLine {
  key: string;
  verb: string;
  primaryText: string;
  lineRange: string | null;
  secondaryHint: string | null;
  glyphKind: "file" | "image" | "dir" | "search" | "command" | "web" | "desktop";
  ext: string;
  hasChevron: boolean;
  diffStats: { additions: number; deletions: number } | null;
  isError: boolean;
  isPending?: boolean;
  isPollOnly?: boolean;
  ptySessionId?: number;
  ptyExitCode?: number | null;
}

export function splitPathDisplay(
  rawPath: string,
  workspacePath?: string | null,
): AgyPathDisplay {
  let clean = rawPath.trim().replace(/\\/g, "/");
  if (workspacePath) {
    const wsNorm = workspacePath.trim().replace(/\\/g, "/").replace(/\/+$/, "");
    if (
      wsNorm &&
      clean.toLowerCase().startsWith(wsNorm.toLowerCase() + "/")
    ) {
      clean = clean.slice(wsNorm.length + 1);
    }
  }
  clean = clean.replace(/^\.\//, "");
  const lastSlash = clean.lastIndexOf("/");
  const fileName = lastSlash >= 0 ? clean.slice(lastSlash + 1) : clean;
  const dirPath = lastSlash > 0 ? clean.slice(0, lastSlash) : "";
  const dot = fileName.lastIndexOf(".");
  const ext = dot >= 0 ? fileName.slice(dot + 1).toLowerCase() : "";
  return { fileName: fileName || clean, dirPath, ext };
}

export function formatDurationFriendly(totalMs: number): string {
  if (!Number.isFinite(totalMs) || totalMs <= 0) return "<1s";
  const totalSec = Math.floor(totalMs / 1000);
  if (totalSec >= 3600) {
    const hrs = Math.floor(totalSec / 3600);
    const mins = Math.floor((totalSec % 3600) / 60);
    return mins > 0 ? `${hrs}h ${mins}m` : `${hrs}h`;
  }
  if (totalSec >= 60) {
    const mins = Math.floor(totalSec / 60);
    const secs = totalSec % 60;
    return secs > 0 ? `${mins}m ${secs}s` : `${mins}m`;
  }
  if (totalMs >= 1000) {
    const secs = totalMs / 1000;
    return `${secs.toFixed(1).replace(".", ",")}s`;
  }
  return `${Math.round(totalMs)}ms`;
}

export function formatRelativeTurnTime(iso: string): string {
  const ts = Date.parse(iso);
  if (!Number.isFinite(ts)) return formatCompactClock(iso);
  const diffSec = Math.max(0, Math.round((Date.now() - ts) / 1000));
  if (diffSec < 60) return "agora";
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return `há ${mins}m`;
  return formatCompactClock(iso);
}

function stripLeadingPrefix(
  text: string | null | undefined,
  prefixes: RegExp[],
): string {
  const safe = (text ?? "").trim();
  for (const rx of prefixes) {
    const m = rx.exec(safe);
    if (m) return safe.slice(m[0].length).trim();
  }
  return safe;
}

function parsePtyResponseMeta(rawResponse: string): {
  sessionId?: number;
  exitCode?: number | null;
  alive: boolean;
} {
  if (!rawResponse) return { alive: false };
  const sidMatch = /\bsession_id:\s*(\d+)/i.exec(rawResponse);
  const exitMatch = /\bexit_code:\s*(-?\d+)/i.exec(rawResponse);
  const alive = /\bEM EXECUCAO\b/i.test(rawResponse);
  return {
    sessionId: sidMatch ? Number(sidMatch[1]) : undefined,
    exitCode: exitMatch ? Number(exitMatch[1]) : null,
    alive,
  };
}

export function extractStepLines(entry: AuditEntry): AgyStepLine[] {
  if (isSessionLifecycleTool(entry.tool_name)) {
    return [];
  }
  const parsed = parseJsonSafe(entry.request_preview);
  const params = getNestedRecord(parsed, "params");
  const isPending = entry.status === "pending" || entry.status === "running";
  const isError = entry.status !== "ok" && !isPending;

  if (entry.tool_name === "apply_patch") {
    const touched = extractPatchDiffFiles([entry]);
    if (touched.length > 0) {
      return touched.map((f, idx) => {
        const display = splitPathDisplay(f.path, entry.workspace_path);
        const verb =
          f.status === "A"
            ? "Criou"
            : f.status === "D"
              ? "Excluiu"
              : "Editou";
        return {
          key: `${entry.id}-${idx}`,
          verb,
          primaryText: display.fileName,
          lineRange: null,
          secondaryHint: null,
          glyphKind: "file",
          ext: display.ext,
          hasChevron: false,
          diffStats:
            f.additions > 0 || f.deletions > 0
              ? { additions: f.additions, deletions: f.deletions }
              : null,
          isError,
          isPending,
        };
      });
    }
    const cleanSummary = stripLeadingPrefix(entry.summary, [
      /^Aplicar patch em\s+/i,
      /^Atualizou\s+/i,
      /^Editou\s+/i,
    ]);
    const display = splitPathDisplay(cleanSummary, entry.workspace_path);
    return [
      {
        key: `${entry.id}-0`,
        verb: "Editou",
        primaryText: display.fileName,
        lineRange: null,
        secondaryHint: null,
        glyphKind: "file",
        ext: display.ext,
        hasChevron: true,
        diffStats: null,
        isError,
        isPending,
      },
    ];
  }

  if (entry.tool_name === "read_file" || entry.tool_name === "view_image") {
    const rawPath =
      getStringField(params, "path", "file_path") ??
      getStringField(parsed, "path") ??
      stripLeadingPrefix(entry.summary, [
        /^Ler arquivo:\s*/i,
        /^Leu\s+/i,
        /^Visualizar imagem:\s*/i,
        /^Inspecionou mockup\s+/i,
      ]).replace(/\s*\(linhas?\s+[\d\-–]+\)\s*$/i, "");

    const display = splitPathDisplay(rawPath, entry.workspace_path);
    const startLine =
      getNumberField(params, "start_line") ?? getNumberField(parsed, "start_line");
    const endLine =
      getNumberField(params, "end_line") ?? getNumberField(parsed, "end_line");

    let lineRange: string | null = null;
    if (startLine !== undefined && endLine !== undefined) {
      lineRange = `#L${startLine}-${endLine}`;
    } else if (startLine !== undefined) {
      lineRange = `#L${startLine}`;
    } else {
      const m = /\(linhas?\s*(\d+)(?:\s*[-–]\s*(\d+))?\)/i.exec(entry.summary);
      if (m) {
        lineRange = m[2] ? `#L${m[1]}-${m[2]}` : `#L${m[1]}`;
      }
    }

    return [
      {
        key: `${entry.id}-0`,
        verb: "Analisou",
        primaryText: display.fileName,
        lineRange,
        secondaryHint: null,
        glyphKind: entry.tool_name === "view_image" ? "image" : "file",
        ext: display.ext,
        hasChevron: false,
        diffStats: null,
        isError,
        isPending,
      },
    ];
  }

  if (entry.tool_name === "list_dir") {
    const rawPath =
      getStringField(params, "path") ??
      getStringField(parsed, "path") ??
      stripLeadingPrefix(entry.summary, [/^Listar diretorio:\s*/i, /^Listou\s+/i]);
    const clean = rawPath.trim().replace(/\\/g, "/").replace(/\/+$/, "");
    const isRootPlaceholder =
      !clean || clean === "." || clean.toLowerCase() === "(pasta ativa)";
    const targetName = isRootPlaceholder
      ? extractFolderName(entry.workspace_path)
      : splitPathDisplay(clean, entry.workspace_path).dirPath
        ? clean
        : splitPathDisplay(clean, entry.workspace_path).fileName;
    return [
      {
        key: `${entry.id}-0`,
        verb: "Listou",
        primaryText: targetName,
        lineRange: null,
        secondaryHint: null,
        glyphKind: "dir",
        ext: "",
        hasChevron: false,
        diffStats: null,
        isError,
        isPending,
      },
    ];
  }

  if (entry.tool_name === "grep_files" || entry.tool_name === "find_files") {
    const pattern =
      getStringField(params, "pattern") ??
      getStringField(parsed, "pattern") ??
      stripLeadingPrefix(entry.summary, [
        /^Buscar regex\s*/i,
        /^Buscou\s+/i,
        /^Localizar arquivos\s*/i,
        /^Localizou\s+/i,
      ]).replace(/^['"]|['"]$/g, "");
    const targetPath =
      getStringField(params, "path") ?? getStringField(parsed, "path");
    return [
      {
        key: `${entry.id}-0`,
        verb: entry.tool_name === "find_files" ? "Localizou" : "Buscou",
        primaryText: pattern || entry.summary,
        lineRange: null,
        secondaryHint: targetPath ? `em ${targetPath}` : null,
        glyphKind: "search",
        ext: "",
        hasChevron: true,
        diffStats: null,
        isError,
        isPending,
      },
    ];
  }

  if (
    entry.tool_name === "exec_command" ||
    entry.tool_name === "write_stdin" ||
    entry.tool_name === "kill_session"
  ) {
    const respMeta = parsePtyResponseMeta(entry.response_preview);
    if (entry.tool_name === "write_stdin") {
      const chars =
        getStringField(params, "chars") ?? getStringField(parsed, "chars");
      const ptySessionId =
        getNumberField(params, "session_id") ??
        getNumberField(parsed, "session_id") ??
        respMeta.sessionId;
      const exitHint =
        respMeta.exitCode !== undefined &&
        respMeta.exitCode !== null &&
        respMeta.exitCode !== 0
          ? `Código de saída ${respMeta.exitCode}`
          : null;
      if (!chars) {
        return [
          {
            key: `${entry.id}-0`,
            verb: "Aguardou",
            primaryText:
              ptySessionId !== undefined
                ? `saída do terminal #${ptySessionId}`
                : "saída do terminal",
            lineRange: null,
            secondaryHint: exitHint,
            glyphKind: "command",
            ext: "",
            hasChevron: true,
            diffStats: null,
            isError,
            isPending: isPending || (entry.status === "ok" && respMeta.alive),
            isPollOnly: true,
            ptySessionId,
            ptyExitCode: respMeta.exitCode,
          },
        ];
      }
      return [
        {
          key: `${entry.id}-0`,
          verb: "Enviou",
          primaryText: chars.replace(/\s+/g, " ").trim(),
          lineRange: null,
          secondaryHint:
            exitHint ?? (ptySessionId !== undefined ? `terminal #${ptySessionId}` : null),
          glyphKind: "command",
          ext: "",
          hasChevron: true,
          diffStats: null,
          isError,
          isPending,
          ptySessionId,
          ptyExitCode: respMeta.exitCode,
        },
      ];
    }

    const explicitDesc =
      getStringField(params, "description") ?? getStringField(parsed, "description");
    const rawCmd =
      explicitDesc ??
      getStringField(params, "cmd", "command") ??
      getStringField(parsed, "cmd", "command") ??
      stripLeadingPrefix(entry.summary, [
        /^Executar comando:\s*/i,
        /^Executou\s+/i,
        /^Encerrar sessao de terminal\s*/i,
      ]);
    const cleanCmd = rawCmd.replace(/\s+/g, " ").trim();
    const exitHint =
      entry.tool_name === "exec_command" &&
      respMeta.exitCode !== undefined &&
      respMeta.exitCode !== null &&
      respMeta.exitCode !== 0
        ? `Código de saída ${respMeta.exitCode}`
        : null;
    return [
      {
        key: `${entry.id}-0`,
        verb: entry.tool_name === "kill_session" ? "Encerrou" : "Executou",
        primaryText: cleanCmd || entry.summary,
        lineRange: null,
        secondaryHint: exitHint,
        glyphKind: "command",
        ext: "",
        hasChevron: true,
        diffStats: null,
        isError,
        isPending,
        ptySessionId: respMeta.sessionId,
        ptyExitCode: respMeta.exitCode,
      },
    ];
  }

  if (entry.tool_name === "browser_inspect") {
    const url =
      getStringField(params, "url") ??
      getStringField(parsed, "url") ??
      stripLeadingPrefix(entry.summary, [
        /^Inspecionar pagina:\s*/i,
        /^Verificou layout em\s+/i,
      ]);
    return [
      {
        key: `${entry.id}-0`,
        verb: "Verificou",
        primaryText: url || entry.summary,
        lineRange: null,
        secondaryHint: null,
        glyphKind: "web",
        ext: "",
        hasChevron: true,
        diffStats: null,
        isError,
        isPending,
      },
    ];
  }

  if (entry.tool_name === "computer_use") {
    const action =
      getStringField(params, "action") ?? getStringField(parsed, "action") ?? "";
    const detail =
      getStringField(params, "window_query", "text") ??
      getStringField(parsed, "window_query", "text") ??
      entry.summary;
    return [
      {
        key: `${entry.id}-0`,
        verb: action ? `Desktop (${action})` : "Desktop",
        primaryText: detail || "Automação Windows",
        lineRange: null,
        secondaryHint: null,
        glyphKind: "desktop",
        ext: "",
        hasChevron: true,
        diffStats: null,
        isError,
        isPending,
      },
    ];
  }

  return [
    {
      key: `${entry.id}-0`,
      verb: classifyToolStep(entry.tool_name).label,
      primaryText: entry.summary,
      lineRange: null,
      secondaryHint: null,
      glyphKind: "command",
      ext: "",
      hasChevron: true,
      diffStats: null,
      isError,
      isPending,
    },
  ];
}

export interface RenderedStepItem {
  entry: AuditEntry;
  line: AgyStepLine;
}

export function collapseStepRows(entries: AuditEntry[]): RenderedStepItem[] {
  const raw = entries.flatMap((entry) =>
    extractStepLines(entry).map((line) => ({ entry, line })),
  );
  const result: RenderedStepItem[] = [];
  const commandBySession = new Map<number, number>();
  let pollRunCount = 0;

  for (const item of raw) {
    if (
      item.line.isPollOnly &&
      item.line.ptySessionId !== undefined &&
      commandBySession.has(item.line.ptySessionId)
    ) {
      const parentIdx = commandBySession.get(item.line.ptySessionId)!;
      const parent = result[parentIdx];
      const pollExit = item.line.ptyExitCode;
      const pollMeta =
        pollExit !== undefined && pollExit !== null && pollExit !== 0
          ? `Código de saída ${pollExit}`
          : parent.line.secondaryHint;
      result[parentIdx] = {
        entry: parent.entry,
        line: {
          ...parent.line,
          ptyExitCode: pollExit ?? parent.line.ptyExitCode,
          secondaryHint: pollMeta,
          isError: parent.line.isError || item.line.isError,
        },
      };
      continue;
    }

    const prev = result[result.length - 1];
    if (
      item.line.isPollOnly &&
      prev &&
      prev.line.isPollOnly &&
      prev.line.ptySessionId === item.line.ptySessionId
    ) {
      pollRunCount += 1;
      result[result.length - 1] = {
        entry: item.entry,
        line: {
          ...item.line,
          key: prev.line.key,
          secondaryHint: `×${pollRunCount}`,
        },
      };
      continue;
    }
    pollRunCount = item.line.isPollOnly ? 1 : 0;
    const pushedIdx = result.length;
    result.push(item);
    if (!item.line.isPollOnly && item.line.ptySessionId !== undefined) {
      commandBySession.set(item.line.ptySessionId, pushedIdx);
    }
  }

  return result;
}

export function summarizeTurnDisclosure(
  turnOrItems: TimelineTurn | AuditEntry[],
  nowMs?: number,
): {
  durationLabel: string;
  summaryLine: string;
} {
  const turn = Array.isArray(turnOrItems) ? null : turnOrItems;
  const items = Array.isArray(turnOrItems) ? turnOrItems : turnOrItems.items;

  let toolsDurationMs = 0;
  const verbs: string[] = [];
  const pushVerb = (phrase: string) => {
    if (!verbs.includes(phrase)) verbs.push(phrase);
  };

  for (const item of items) {
    toolsDurationMs += item.duration_ms || 0;
    if (isSessionLifecycleTool(item.tool_name)) {
      continue;
    }
    const { kind } = classifyToolStep(item.tool_name);
    if (kind === "read") pushVerb("explorou arquivos");
    else if (kind === "shell") pushVerb("executou comandos");
    else if (kind === "edit") pushVerb("editou arquivos");
    else if (kind === "web") pushVerb("verificou navegador");
    else if (kind === "desktop") pushVerb("automatizou desktop");
  }

  const rawSummary =
    verbs.length > 0
      ? verbs.join(", ")
      : turn?.status === "active"
        ? "sessão ativa aguardando ações"
        : "sessão registrada";
  const summaryLine =
    rawSummary.charAt(0).toUpperCase() + rawSummary.slice(1);

  if (turn && turn.chatSessionId != null) {
    const startTs = Date.parse(turn.startedAt) || 0;
    if (turn.status === "active") {
      const elapsed = Math.max(0, (nowMs ?? Date.now()) - startTs);
      return {
        durationLabel: `Trabalhando há ${formatDurationFriendly(elapsed)}`,
        summaryLine,
      };
    }
    const endTs = turn.endedAt ? Date.parse(turn.endedAt) || startTs : startTs;
    const wallMs = Math.max(toolsDurationMs, Math.max(0, endTs - startTs));
    return {
      durationLabel: `Trabalhou por ${formatDurationFriendly(wallMs)}`,
      summaryLine,
    };
  }

  return {
    durationLabel: `Trabalhou por ${formatDurationFriendly(toolsDurationMs)}`,
    summaryLine,
  };
}

export function normalizeWorkspacePath(path: string | null): string {
  if (!path) return "";
  return path.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
}

export function summarizeTurnTitle(turn: TimelineTurn): string {
  if (turn.title && turn.title.trim().length > 0) {
    return turn.title.trim();
  }
  const editedFiles = extractPatchDiffFiles(turn.items);
  if (editedFiles.length === 1) {
    const name = splitPathDisplay(editedFiles[0].path, turn.workspacePath).fileName;
    return `Editou ${name}`;
  }
  if (editedFiles.length > 1) {
    const name = splitPathDisplay(editedFiles[0].path, turn.workspacePath).fileName;
    return `Editou ${name} +${editedFiles.length - 1}`;
  }

  for (let i = turn.items.length - 1; i >= 0; i--) {
    const item = turn.items[i];
    if (item.tool_name === "exec_command" || item.tool_name === "write_stdin") {
      const cmd = extractInlineHint(item);
      if (cmd) return `Executou ${cmd}`;
    }
  }

  const webItem = turn.items.find((i) => i.tool_name === "browser_inspect");
  if (webItem) {
    const url = extractInlineHint(webItem);
    return url ? `Navegou ${url.replace(/^https?:\/\//, "")}` : "Verificou navegador";
  }

  const readTargets = new Set<string>();
  for (const item of turn.items) {
    if (classifyToolStep(item.tool_name).kind === "read") {
      const hint = extractInlineHint(item);
      if (hint) readTargets.add(hint);
    }
  }
  if (readTargets.size === 1) {
    const only = Array.from(readTargets)[0];
    return `Analisou ${splitPathDisplay(only, turn.workspacePath).fileName}`;
  }
  if (readTargets.size > 1) {
    return `Explorou ${readTargets.size} arquivos`;
  }

  return turn.items[0]?.summary ?? `Sessão em ${turn.workspaceName}`;
}
