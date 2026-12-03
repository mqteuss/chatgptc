import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type PointerEvent as ReactPointerEvent,
} from "react";
import { Folder, Monitor, Terminal, X } from "lucide-react";
import { ActivityTimeline } from "./components/ActivityTimeline";
import { BrandLogoMark, SplashBrandLockup } from "./components/BrandMark";
import { ConfirmDialog } from "./components/ConfirmDialog";
import { DiffSidebar, type RightSidebarTab } from "./components/DiffSidebar";
import { ModeSelectorPopover } from "./components/ModeSelectorPopover";
import { SettingsSheet } from "./components/SettingsSheet";
import { Sidebar } from "./components/Sidebar";
import { ToolsSheet } from "./components/ToolsSheet";
import { WindowTitlebar } from "./components/WindowTitlebar";
import { installPressScaleListener } from "./lib/pressScale";
import { EMPTY_WORKSPACE_DIFF,
  clearAuditHistory,
  cleanAppStorage,
  getStorageStats,
  clearFinishedPtySessions,
  deleteChatSession,
  fetchSnapshot,
  fetchWorkspaceDiff,
  isTauriRuntime,
  killPtySession,
  loadOlderAuditLogs,
  pickAndAddFolder,
  regenerateToken,
  removeWorkspace,
  renameChatSession,
  resolveApproval,
  resumeComputerUse,
  revertTurnChanges,
  setActiveWorkspace,
  setApprovalMode,
  setArmed,
  startTunnel,
  stopComputerUse,
  stopTunnel,
  subscribeSnapshotChanges,
  toggleWorkspace,
} from "./lib/bridge";
import { groupAuditTurns, mergeWorkspaceDiffs } from "./lib/timelineUtils";
import {
  DIFF_WIDTH_DEFAULT,
  DIFF_WIDTH_MAX,
  DIFF_WIDTH_MIN,
  SIDEBAR_WIDTH_DEFAULT,
  SIDEBAR_WIDTH_MAX,
  SIDEBAR_WIDTH_MIN,
  applyUiSettingsToDom,
  clampDiffSidebarWidth,
  clampSidebarWidth,
  loadUiSettings,
  saveUiSettings,
  type UiSettings,
} from "./lib/uiSettings";
import type {
  AppSnapshot,
  ApprovalMode,
  AuditEntry,
  ChatSession,
  ChatTurn,
  PendingApproval,
  PtySessionInfo,
  StorageCleanScope,
  StorageStats,
  WorkspaceDiffSnapshot,
} from "./types";

interface ToastState {
  message: string;
  tone: "info" | "err";
}

function sameAuditIds(a: AuditEntry[], b: AuditEntry[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (
      a[i].id !== b[i].id ||
      a[i].status !== b[i].status ||
      a[i].duration_ms !== b[i].duration_ms
    ) {
      return false;
    }
  }
  return true;
}

function sameChatSessions(a: ChatSession[], b: ChatSession[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (
      a[i].id !== b[i].id ||
      a[i].status !== b[i].status ||
      a[i].title !== b[i].title ||
      a[i].workspace_path !== b[i].workspace_path ||
      a[i].ended_at !== b[i].ended_at ||
      a[i].summary !== b[i].summary
    ) {
      return false;
    }
  }
  return true;
}

function sameChatTurns(a: ChatTurn[], b: ChatTurn[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (
      a[i].id !== b[i].id ||
      a[i].status !== b[i].status ||
      a[i].message !== b[i].message ||
      a[i].ended_at !== b[i].ended_at ||
      a[i].summary !== b[i].summary
    ) {
      return false;
    }
  }
  return true;
}

function samePendingApprovals(a: PendingApproval[], b: PendingApproval[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i].id !== b[i].id || a[i].status !== b[i].status) return false;
  }
  return true;
}

function samePtySessions(a: PtySessionInfo[], b: PtySessionInfo[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (
      a[i].session_id !== b[i].session_id ||
      a[i].alive !== b[i].alive ||
      a[i].exit_code !== b[i].exit_code ||
      a[i].output_tail.length !== b[i].output_tail.length ||
      a[i].output_tail !== b[i].output_tail
    ) {
      return false;
    }
  }
  return true;
}

function sameNumberArray(a?: number[], b?: number[]): boolean {
  if (a === b) return true;
  if (!a || !b || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function reconcileSnapshot(prev: AppSnapshot, next: AppSnapshot): AppSnapshot {
  const auditUnchanged = sameAuditIds(prev.audit_logs, next.audit_logs);
  const chatsUnchanged = sameChatSessions(prev.chat_sessions, next.chat_sessions);
  const turnsUnchanged = sameChatTurns(prev.chat_turns, next.chat_turns);
  const approvalsUnchanged = samePendingApprovals(
    prev.pending_approvals,
    next.pending_approvals,
  );
  const ptyUnchanged = samePtySessions(prev.sessions, next.sessions);
  const toolsUnchanged =
    prev.tools === next.tools ||
    (prev.tools.length === next.tools.length &&
      prev.tools[0]?.name === next.tools[0]?.name &&
      prev.tools[prev.tools.length - 1]?.name ===
        next.tools[next.tools.length - 1]?.name);
  const reversibleTurnsUnchanged = sameNumberArray(
    prev.reversible_turn_ids,
    next.reversible_turn_ids,
  );
  if (
    !auditUnchanged &&
    !chatsUnchanged &&
    !turnsUnchanged &&
    !approvalsUnchanged &&
    !ptyUnchanged &&
    !toolsUnchanged &&
    !reversibleTurnsUnchanged
  ) {
    return next;
  }
  return {
    ...next,
    audit_logs: auditUnchanged ? prev.audit_logs : next.audit_logs,
    chat_sessions: chatsUnchanged ? prev.chat_sessions : next.chat_sessions,
    chat_turns: turnsUnchanged ? prev.chat_turns : next.chat_turns,
    pending_approvals: approvalsUnchanged
      ? prev.pending_approvals
      : next.pending_approvals,
    sessions: ptyUnchanged ? prev.sessions : next.sessions,
    tools: toolsUnchanged ? prev.tools : next.tools,
    reversible_turn_ids: reversibleTurnsUnchanged
      ? prev.reversible_turn_ids
      : next.reversible_turn_ids,
  };
}

function mergeAuditEntries(
  liveLogs: AuditEntry[],
  olderLogs: AuditEntry[],
): AuditEntry[] {
  if (olderLogs.length === 0) return liveLogs;
  if (liveLogs.length === 0) return olderLogs;
  const seen = new Set<number>();
  const merged: AuditEntry[] = [];
  for (const entry of liveLogs) {
    if (!seen.has(entry.id)) {
      seen.add(entry.id);
      merged.push(entry);
    }
  }
  for (const entry of olderLogs) {
    if (!seen.has(entry.id)) {
      seen.add(entry.id);
      merged.push(entry);
    }
  }
  merged.sort((a, b) => b.id - a.id);
  return merged;
}

const INITIAL_SNAPSHOT: AppSnapshot = {
  armed: true,
  approval_mode: "default",
  mcp_port: 47921,
  capability_token: "",
  tunnel: {
    status: "stopped",
    public_base_url: null,
    mcp_url: null,
    local_mcp_url: "",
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
  tools: [],
  reversible_turn_ids: [],
  approved_prefixes: [],
};

function ComputerUseHudView() {
  const [snapshot, setSnapshot] = useState<AppSnapshot>(INITIAL_SNAPSHOT);
  const [stopping, setStopping] = useState(false);

  useEffect(() => {
    const syncTheme = () => applyUiSettingsToDom(loadUiSettings());
    syncTheme();
    window.addEventListener("storage", syncTheme);
    return () => window.removeEventListener("storage", syncTheme);
  }, []);

  useEffect(() => {
    let mounted = true;
    const sync = () => {
      void fetchSnapshot()
        .then((next) => {
          if (mounted) setSnapshot(next);
        })
        .catch(() => {});
    };
    sync();

    let unlisten: (() => void) | null = null;
    subscribeSnapshotChanges(sync)
      .then((fn) => {
        if (!mounted) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {});

    const timer = window.setInterval(() => {
      if (typeof document !== "undefined" && document.hidden) return;
      sync();
    }, 1200);
    return () => {
      mounted = false;
      window.clearInterval(timer);
      if (unlisten) unlisten();
    };
  }, []);

  const handleStop = useCallback(async () => {
    if (stopping || !isTauriRuntime()) return;
    setStopping(true);
    try {
      const next = await stopComputerUse();
      setSnapshot(next);
    } finally {
      setStopping(false);
    }
  }, [stopping]);

  return (
    <div
      className="cu-hud-frame"
      onKeyDown={(e) => {
        if (e.key === "Escape") {
          void handleStop();
        }
      }}
    >
      <div className="cu-hud" role="status" aria-live="polite">
        <div className="cu-hud__drag" data-tauri-drag-region>
          {snapshot.computer_use_aborted ? (
            <span className="status-dot status-dot--warn" aria-hidden="true" />
          ) : (
            <span className="cg-spinner cg-spinner--xs" aria-hidden="true" />
          )}
          <Monitor size={14} strokeWidth={1.85} aria-hidden="true" />
          <span className="cu-hud__label">
            {snapshot.computer_use_aborted
              ? "Computer Use pausado"
              : "Computer Use ativo"}
          </span>
          {snapshot.computer_use_action && !snapshot.computer_use_aborted && (
            <span className="cu-hud__action">
              {snapshot.computer_use_action}
            </span>
          )}
        </div>
        <div className="cu-hud__controls">
          <span className="cu-hud__hint">
            <kbd className="cu-kbd">Esc</kbd>
          </span>
          <button
            type="button"
            className="pill-btn pill-btn--ghost pill-btn--xs"
            disabled={stopping}
            onClick={() => void handleStop()}
          >
            Pausar
          </button>
        </div>
      </div>
    </div>
  );
}

export default function App() {
  const isHudView =
    typeof window !== "undefined" &&
    new URLSearchParams(window.location.search).get("view") === "computer-hud";
  return isHudView ? <ComputerUseHudView /> : <MainApp />;
}

function MainApp() {
  const [snapshot, setSnapshot] = useState<AppSnapshot>(INITIAL_SNAPSHOT);
  const [initialLoaded, setInitialLoaded] = useState(false);
  const [tunnelUnlocked, setTunnelUnlocked] = useState(false);
  const [splashMinReady, setSplashMinReady] = useState(false);
  const [offlineBypass, setOfflineBypass] = useState(false);
  const bootTunnelTriggeredRef = useRef(false);

  useEffect(() => {
    const timer = window.setTimeout(() => setSplashMinReady(true), 1850);
    return () => window.clearTimeout(timer);
  }, []);
  const [busy, setBusy] = useState(false);
  const [leftSidebarOpen, setLeftSidebarOpen] = useState(true);
  const [mobileSidebarOpen, setMobileSidebarOpen] = useState(false);
  const [diffOpen, setDiffOpen] = useState(false);
  const [rightTab, setRightTab] = useState<RightSidebarTab>("diff");
  const [workspaceDiff, setWorkspaceDiff] = useState<WorkspaceDiffSnapshot>(
    EMPTY_WORKSPACE_DIFF,
  );
  const [diffLoading, setDiffLoading] = useState(false);
  const [toolsOpen, setToolsOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [clearConfirmOpen, setClearConfirmOpen] = useState(false);
  const [pendingStorageScope, setPendingStorageScope] =
    useState<StorageCleanScope | null>(null);
  const [storageStats, setStorageStats] = useState<StorageStats | null>(null);
  const [storageBusy, setStorageBusy] = useState(false);
  const [uiSettings, setUiSettings] = useState<UiSettings>(() =>
    loadUiSettings(),
  );
  const [resizeDrag, setResizeDrag] = useState<{
    side: "left" | "right";
    width: number;
  } | null>(null);
  const resizeDragRef = useRef<{
    side: "left" | "right";
    startX: number;
    startWidth: number;
    currentWidth: number;
  } | null>(null);
  const [olderLogs, setOlderLogs] = useState<AuditEntry[]>([]);
  const [olderHasMore, setOlderHasMore] = useState<boolean | null>(null);
  const [loadingOlderLogs, setLoadingOlderLogs] = useState(false);
  const [toast, setToast] = useState<ToastState | null>(null);
  const [selectedChatId, setSelectedChatId] = useState<number | null>(null);
  const [scrollToTurnRequest, _setScrollToTurnRequest] = useState<{
    turnId: string;
    nonce: number;
  } | null>(null);
  const [diffRequestedPath, setDiffRequestedPath] = useState<{
    path: string;
    nonce: number;
  } | null>(null);
  const [requestedSessionId, setRequestedSessionId] = useState<{
    sessionId: number;
    nonce: number;
  } | null>(null);
  const prevAliveCountRef = useRef(0);
  const prevLatestAuditIdRef = useRef<number | null>(null);
  const prevLatestChatIdRef = useRef<number | null>(null);
  const refreshInFlightRef = useRef(false);
  const refreshQueuedRef = useRef(false);
  const loadingOlderRef = useRef(false);
  const busyCountRef = useRef(0);
  const prevPatchLogsRef = useRef<AuditEntry[]>([]);

  const isTauri = isTauriRuntime();

  const updateUiSettings = useCallback((patch: Partial<UiSettings>) => {
    setUiSettings((prev) => {
      const next = { ...prev, ...patch };
      saveUiSettings(next);
      applyUiSettingsToDom(next);
      return next;
    });
  }, []);

  const effectiveLeftWidth =
    resizeDrag?.side === "left" ? resizeDrag.width : uiSettings.sidebarWidth;
  const effectiveDiffWidth =
    resizeDrag?.side === "right"
      ? resizeDrag.width
      : uiSettings.diffSidebarWidth;

  const clampDragWidthForSide = useCallback(
    (side: "left" | "right", rawWidth: number) => {
      const viewportW =
        typeof window === "undefined" ? 1280 : window.innerWidth;
      const minCenter = 260;
      if (side === "left") {
        const rightReserved = diffOpen ? uiSettings.diffSidebarWidth : 0;
        const dynamicMax = Math.max(
          SIDEBAR_WIDTH_MIN,
          Math.min(SIDEBAR_WIDTH_MAX, viewportW - rightReserved - minCenter),
        );
        return Math.round(
          Math.min(dynamicMax, Math.max(SIDEBAR_WIDTH_MIN, rawWidth)),
        );
      }
      const leftReserved = leftSidebarOpen ? uiSettings.sidebarWidth : 0;
      const dynamicMax = Math.max(
        DIFF_WIDTH_MIN,
        Math.min(DIFF_WIDTH_MAX, viewportW - leftReserved - minCenter),
      );
      return Math.round(
        Math.min(dynamicMax, Math.max(DIFF_WIDTH_MIN, rawWidth)),
      );
    },
    [
      diffOpen,
      leftSidebarOpen,
      uiSettings.diffSidebarWidth,
      uiSettings.sidebarWidth,
    ],
  );

  const handleStartResize = useCallback(
    (side: "left" | "right", event: ReactPointerEvent<HTMLDivElement>) => {
      if (event.button !== 0) return;
      event.preventDefault();
      const startWidth =
        side === "left"
          ? uiSettings.sidebarWidth
          : uiSettings.diffSidebarWidth;
      resizeDragRef.current = {
        side,
        startX: event.clientX,
        startWidth,
        currentWidth: startWidth,
      };
      setResizeDrag({ side, width: startWidth });
    },
    [uiSettings.diffSidebarWidth, uiSettings.sidebarWidth],
  );

  useEffect(() => {
    if (!resizeDrag) return;
    document.body.style.userSelect = "none";
    document.body.style.cursor = "col-resize";

    const onPointerMove = (e: PointerEvent) => {
      const active = resizeDragRef.current;
      if (!active) return;
      const delta = e.clientX - active.startX;
      const raw =
        active.side === "left"
          ? active.startWidth + delta
          : active.startWidth - delta;
      const clamped = clampDragWidthForSide(active.side, raw);
      active.currentWidth = clamped;
      setResizeDrag({ side: active.side, width: clamped });
    };

    const finishDrag = () => {
      const active = resizeDragRef.current;
      resizeDragRef.current = null;
      setResizeDrag(null);
      if (!active) return;
      if (active.side === "left") {
        updateUiSettings({
          sidebarWidth: clampSidebarWidth(active.currentWidth),
        });
      } else {
        updateUiSettings({
          diffSidebarWidth: clampDiffSidebarWidth(active.currentWidth),
        });
      }
    };

    window.addEventListener("pointermove", onPointerMove);
    window.addEventListener("pointerup", finishDrag);
    window.addEventListener("pointercancel", finishDrag);
    return () => {
      document.body.style.userSelect = "";
      document.body.style.cursor = "";
      window.removeEventListener("pointermove", onPointerMove);
      window.removeEventListener("pointerup", finishDrag);
      window.removeEventListener("pointercancel", finishDrag);
    };
  }, [Boolean(resizeDrag), clampDragWidthForSide, updateUiSettings]);

  useEffect(() => {
    applyUiSettingsToDom(uiSettings);
    if (uiSettings.theme !== "system") return;
    const mq = window.matchMedia("(prefers-color-scheme: light)");
    const onSchemeChange = () => applyUiSettingsToDom(uiSettings);
    mq.addEventListener("change", onSchemeChange);
    return () => mq.removeEventListener("change", onSchemeChange);
  }, [uiSettings]);

  const showToast = useCallback(
    (message: string, tone: ToastState["tone"] = "info") => {
      setToast({ message, tone });
    },
    [],
  );

  useEffect(() => {
    if (!toast) return;
    const timer = window.setTimeout(() => setToast(null), 3200);
    return () => window.clearTimeout(timer);
  }, [toast]);

  const applyIncomingSnapshot = useCallback((next: AppSnapshot) => {
    if (next.audit_total_count === 0) {
      setOlderLogs((prev) => (prev.length === 0 ? prev : []));
      setOlderHasMore(null);
    }
    setSnapshot((prev) => reconcileSnapshot(prev, next));
  }, []);

  const refresh = useCallback(async () => {
    if (refreshInFlightRef.current) {
      refreshQueuedRef.current = true;
      return;
    }
    refreshInFlightRef.current = true;
    let succeeded = false;
    try {
      const next = await fetchSnapshot();
      applyIncomingSnapshot(next);
      setInitialLoaded(true);
      succeeded = true;
    } catch (err) {
      setInitialLoaded(true);
      showToast(err instanceof Error ? err.message : String(err), "err");
    } finally {
      refreshInFlightRef.current = false;
      if (refreshQueuedRef.current) {
        refreshQueuedRef.current = false;
        if (succeeded) {
          void refresh();
        }
      }
    }
  }, [applyIncomingSnapshot, showToast]);

  const refreshDiff = useCallback(async () => {
    setDiffLoading(true);
    try {
      const next = await fetchWorkspaceDiff();
      setWorkspaceDiff(next);
    } catch {
      // Preserve prior diff snapshot on transient errors.
    } finally {
      setDiffLoading(false);
    }
  }, []);

  const refreshStorageStats = useCallback(async () => {
    if (!isTauri) return;
    setStorageBusy(true);
    try {
      const stats = await getStorageStats();
      setStorageStats(stats);
    } catch (err) {
      showToast(err instanceof Error ? err.message : String(err), "err");
    } finally {
      setStorageBusy(false);
    }
  }, [isTauri, showToast]);

  const executeCleanStorage = useCallback(
    async (scope: StorageCleanScope) => {
      if (!isTauri) {
        showToast("Disponível quando executado pela janela desktop Tauri.");
        return;
      }
      const prevStats = storageStats;
      setStorageBusy(true);
      try {
        const result = await cleanAppStorage(scope);
        setStorageStats(result.stats);
        if (scope === "completed_chats" || scope === "all_history") {
          setOlderLogs([]);
          setOlderHasMore(null);
          if (scope === "all_history") {
            setSelectedChatId(null);
          }
        }
        applyIncomingSnapshot(result.snapshot);
        if (scope === "cache_and_temp") {
          const removedTemps = Math.max(
            0,
            (prevStats?.temp_dir_count ?? 0) - result.stats.temp_dir_count,
          );
          showToast(
            removedTemps > 0
              ? `Resíduos limpos (${removedTemps} temp removida(s)).`
              : "Cache e banco local otimizados.",
          );
        } else if (scope === "completed_chats") {
          const removedChats = Math.max(
            0,
            (prevStats?.chat_count ?? 0) - result.stats.chat_count,
          );
          showToast(`${removedChats} chat(s) concluído(s) removido(s).`);
        } else {
          showToast("Histórico e resíduos locais zerados.");
        }
      } catch (err) {
        showToast(err instanceof Error ? err.message : String(err), "err");
      } finally {
        setStorageBusy(false);
      }
    },
    [applyIncomingSnapshot, isTauri, showToast, storageStats],
  );

  useEffect(() => {
    if (!settingsOpen || !isTauri) return;
    void refreshStorageStats();
  }, [settingsOpen, isTauri, refreshStorageStats]);

  useEffect(() => {
    let mounted = true;
    void refresh();
    let unlisten: (() => void) | null = null;
    subscribeSnapshotChanges(() => {
      void refresh();
    })
      .then((fn) => {
        if (!mounted) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {});

    const interval = window.setInterval(() => {
      if (typeof document !== "undefined" && document.hidden) return;
      void refresh();
    }, 4000);

    return () => {
      mounted = false;
      window.clearInterval(interval);
      if (unlisten) unlisten();
    };
  }, [refresh]);

  useEffect(() => {
    if (!isTauri || !initialLoaded || tunnelUnlocked || offlineBypass) return;
    if (
      splashMinReady &&
      snapshot.tunnel.status === "connected" &&
      Boolean(snapshot.tunnel.mcp_url)
    ) {
      setTunnelUnlocked(true);
      return;
    }
    if (
      snapshot.tunnel.status === "stopped" &&
      !bootTunnelTriggeredRef.current
    ) {
      bootTunnelTriggeredRef.current = true;
      void startTunnel()
        .then((next) => applyIncomingSnapshot(next))
        .catch(() => {});
    }
  }, [
    isTauri,
    initialLoaded,
    tunnelUnlocked,
    offlineBypass,
    splashMinReady,
    snapshot.tunnel.status,
    snapshot.tunnel.mcp_url,
    applyIncomingSnapshot,
  ]);

  useEffect(() => {
    if (
      !isTauri ||
      tunnelUnlocked ||
      offlineBypass ||
      snapshot.tunnel.status === "error"
    ) {
      return;
    }
    const fastPoll = window.setInterval(() => {
      void refresh();
    }, 500);
    return () => window.clearInterval(fastPoll);
  }, [isTauri, tunnelUnlocked, offlineBypass, snapshot.tunnel.status, refresh]);

  useEffect(() => {
    if (!snapshot.computer_use_active) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (isTauri) {
        void runAction(() => stopComputerUse());
      } else {
        setSnapshot((prev) => ({
          ...prev,
          computer_use_active: false,
          computer_use_aborted: true,
        }));
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [isTauri, snapshot.computer_use_active]);

  useEffect(() => installPressScaleListener(), []);

  const aliveSessions = useMemo(
    () => snapshot.sessions.filter((s) => s.alive).length,
    [snapshot.sessions],
  );

  useEffect(() => {
    if (
      uiSettings.autoOpenTerminal &&
      prevAliveCountRef.current === 0 &&
      aliveSessions > 0
    ) {
      setRightTab("terminal");
      setDiffOpen(true);
    }
    prevAliveCountRef.current = aliveSessions;
  }, [aliveSessions, uiSettings.autoOpenTerminal]);

  const runAction = useCallback(
    async (fn: () => Promise<AppSnapshot | null>) => {
      busyCountRef.current += 1;
      setBusy(true);
      try {
        const next = await fn();
        if (next) {
          applyIncomingSnapshot(next);
        } else {
          await refresh();
        }
      } catch (err) {
        showToast(err instanceof Error ? err.message : String(err), "err");
      } finally {
        busyCountRef.current = Math.max(0, busyCountRef.current - 1);
        if (busyCountRef.current === 0) {
          setBusy(false);
        }
      }
    },
    [applyIncomingSnapshot, refresh, showToast],
  );

  const handleSetMode = (mode: ApprovalMode) => {
    if (!isTauri) {
      setSnapshot((prev) => ({ ...prev, approval_mode: mode }));
      return;
    }
    void runAction(() => setApprovalMode(mode));
  };

  const handleSetArmed = (armed: boolean) => {
    if (!isTauri) {
      setSnapshot((prev) => ({ ...prev, armed }));
      return;
    }
    void runAction(() => setArmed(armed));
  };

  const handleOpenTerminalSession = (sessionId: number) => {
    setRequestedSessionId((prev) => ({
      sessionId,
      nonce: (prev?.nonce ?? 0) + 1,
    }));
    setRightTab("terminal");
    setDiffOpen(true);
  };

  const requireDesktop = (fn: () => Promise<AppSnapshot | null>) => {
    if (!isTauri) {
      showToast("Disponível quando executado pela janela desktop Tauri.");
      return;
    }
    void runAction(fn);
  };

  const handleResolveApproval = useCallback(
    (id: number, approved: boolean, rememberPrefix?: boolean) => {
      if (!isTauri) {
        showToast("Disponível quando executado pela janela desktop Tauri.");
        return;
      }
      void (async () => {
        setBusy(true);
        try {
          const next = await resolveApproval(id, approved, rememberPrefix);
          applyIncomingSnapshot(next);
          if (approved && rememberPrefix) {
            showToast("Aprovado e prefixo salvo para execuções futuras.");
          }
        } catch (err) {
          showToast(err instanceof Error ? err.message : String(err), "err");
        } finally {
          setBusy(false);
        }
      })();
    },
    [applyIncomingSnapshot, isTauri, showToast],
  );

  const handleRevertTurn = useCallback(
    async (turnId: number) => {
      if (!isTauri) {
        showToast("Disponível quando executado pela janela desktop Tauri.");
        return;
      }
      setBusy(true);
      try {
        const next = await revertTurnChanges(turnId);
        applyIncomingSnapshot(next);
        await refreshDiff();
        showToast("Alterações do turno revertidas.");
      } catch (err) {
        showToast(err instanceof Error ? err.message : String(err), "err");
      } finally {
        setBusy(false);
      }
    },
    [applyIncomingSnapshot, isTauri, refreshDiff, showToast],
  );

  const [isMobile, setIsMobile] = useState(() =>
    typeof window !== "undefined"
      ? window.matchMedia("(max-width: 767px)").matches
      : false,
  );

  useEffect(() => {
    const mq = window.matchMedia("(max-width: 767px)");
    const update = () => setIsMobile(mq.matches);
    update();
    mq.addEventListener("change", update);
    return () => mq.removeEventListener("change", update);
  }, []);

  const activeWorkspace = useMemo(
    () =>
      snapshot.workspaces.find((w) => w.is_active && w.enabled) ??
      snapshot.workspaces.find((w) => w.enabled) ??
      null,
    [snapshot.workspaces],
  );

  const maxAuditId = useMemo(
    () =>
      snapshot.audit_logs.reduce((max, item) => (item.id > max ? item.id : max), 0),
    [snapshot.audit_logs],
  );

  useEffect(() => {
    if (!initialLoaded) return;
    if (prevLatestAuditIdRef.current === null) {
      prevLatestAuditIdRef.current = maxAuditId;
      return;
    }
    if (maxAuditId > prevLatestAuditIdRef.current) {
      const hasNewEdit = snapshot.audit_logs.some(
        (item) =>
          item.id > (prevLatestAuditIdRef.current ?? 0) &&
          item.tool_name === "apply_patch" &&
          item.status === "ok",
      );
      if (hasNewEdit && uiSettings.autoOpenDiffOnEdit) {
        setRightTab("diff");
        setDiffOpen(true);
      }
      prevLatestAuditIdRef.current = maxAuditId;
    }
  }, [initialLoaded, maxAuditId, snapshot.audit_logs, uiSettings.autoOpenDiffOnEdit]);

  useEffect(() => {
    if (!diffOpen && maxAuditId === 0 && !activeWorkspace) return;
    void refreshDiff();
  }, [diffOpen, activeWorkspace?.path, maxAuditId, refreshDiff]);

  const allAuditLogs = useMemo(
    () => mergeAuditEntries(snapshot.audit_logs, olderLogs),
    [snapshot.audit_logs, olderLogs],
  );

  const hasMoreServerLogs =
    olderHasMore !== null ? olderHasMore : snapshot.audit_has_more;

  const unloadedAuditCount = Math.max(
    0,
    snapshot.audit_total_count - allAuditLogs.length,
  );

  const handleLoadOlderLogs = useCallback(async () => {
    if (!isTauri || loadingOlderRef.current) return;
    let oldestId = Number.POSITIVE_INFINITY;
    for (const item of allAuditLogs) {
      if (item.id < oldestId) oldestId = item.id;
    }
    if (!Number.isFinite(oldestId) || oldestId <= 0) return;

    loadingOlderRef.current = true;
    setLoadingOlderLogs(true);
    try {
      const page = await loadOlderAuditLogs(oldestId, 80);
      if (page.items.length > 0) {
        setOlderLogs((prev) => mergeAuditEntries(prev, page.items));
      }
      setOlderHasMore(page.has_more);
    } catch (err) {
      showToast(err instanceof Error ? err.message : String(err), "err");
    } finally {
      loadingOlderRef.current = false;
      setLoadingOlderLogs(false);
    }
  }, [allAuditLogs, isTauri, showToast]);

  const stablePatchLogs = useMemo(() => {
    const normWs = (p?: string | null) =>
      (p ?? "").trim().replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
    const activeWsKey = normWs(activeWorkspace?.path);
    const nextPatches = allAuditLogs.filter((entry) => {
      if (entry.tool_name !== "apply_patch") return false;
      if (!activeWsKey) return true;
      const entryKey = normWs(entry.workspace_path);
      return !entryKey || entryKey === activeWsKey;
    });
    if (sameAuditIds(prevPatchLogsRef.current, nextPatches)) {
      return prevPatchLogsRef.current;
    }
    prevPatchLogsRef.current = nextPatches;
    return nextPatches;
  }, [activeWorkspace?.path, allAuditLogs]);

  const mergedDiff = useMemo(
    () => mergeWorkspaceDiffs(workspaceDiff, stablePatchLogs),
    [workspaceDiff, stablePatchLogs],
  );

  const maxChatId = useMemo(
    () =>
      snapshot.chat_sessions.reduce(
        (max, chat) => (chat.id > max ? chat.id : max),
        0,
      ),
    [snapshot.chat_sessions],
  );

  useEffect(() => {
    if (!initialLoaded) return;
    if (prevLatestChatIdRef.current === null) {
      prevLatestChatIdRef.current = maxChatId;
      return;
    }
    if (maxChatId > prevLatestChatIdRef.current) {
      setSelectedChatId(maxChatId);
      prevLatestChatIdRef.current = maxChatId;
    }
  }, [initialLoaded, maxChatId]);

  const selectedChat = useMemo(() => {
    if (snapshot.chat_sessions.length === 0) return null;
    if (selectedChatId !== null) {
      const explicit = snapshot.chat_sessions.find(
        (c) => c.id === selectedChatId,
      );
      if (explicit) return explicit;
    }
    return (
      snapshot.chat_sessions.find((c) => c.status === "active") ??
      snapshot.chat_sessions[0] ??
      null
    );
  }, [snapshot.chat_sessions, selectedChatId]);

  const scopedAuditLogs = useMemo(() => {
    if (!selectedChat) {
      return allAuditLogs.filter((entry) => entry.chat_session_id == null);
    }
    return allAuditLogs.filter(
      (entry) => entry.chat_session_id === selectedChat.id,
    );
  }, [allAuditLogs, selectedChat]);

  const scopedChatTurns = useMemo(() => {
    if (!selectedChat) return [];
    return snapshot.chat_turns.filter(
      (ct) => ct.chat_session_id === selectedChat.id,
    );
  }, [snapshot.chat_turns, selectedChat]);

  const chatTimelineTurns = useMemo(
    () =>
      groupAuditTurns(
        scopedAuditLogs,
        selectedChat ? [selectedChat] : [],
        scopedChatTurns,
      ),
    [scopedAuditLogs, selectedChat, scopedChatTurns],
  );

  const handleSelectChat = useCallback(
    (chatId: number, workspaceId: number) => {
      setSelectedChatId(chatId);
      if (isTauri && activeWorkspace?.id !== workspaceId) {
        void runAction(() => setActiveWorkspace(workspaceId));
      }
    },
    [activeWorkspace?.id, isTauri],
  );

  const handleRenameChat = useCallback(
    (chatId: number, title: string) => {
      if (!isTauri) {
        setSnapshot((prev) => ({
          ...prev,
          chat_sessions: prev.chat_sessions.map((c) =>
            c.id === chatId ? { ...c, title } : c,
          ),
        }));
        return;
      }
      void runAction(() => renameChatSession(chatId, title));
    },
    [isTauri],
  );

  const handleDeleteChat = useCallback(
    (chatId: number) => {
      if (selectedChatId === chatId) {
        setSelectedChatId(null);
      }
      setOlderLogs((prev) =>
        prev.filter((entry) => entry.chat_session_id !== chatId),
      );
      if (!isTauri) {
        setSnapshot((prev) => ({
          ...prev,
          chat_sessions: prev.chat_sessions.filter((c) => c.id !== chatId),
          chat_turns: prev.chat_turns.filter(
            (ct) => ct.chat_session_id !== chatId,
          ),
          audit_logs: prev.audit_logs.filter(
            (entry) => entry.chat_session_id !== chatId,
          ),
        }));
        return;
      }
      void runAction(() => deleteChatSession(chatId));
    },
    [isTauri, selectedChatId],
  );

  const handleToggleRightTab = useCallback(
    (tab: RightSidebarTab) => {
      setDiffOpen((prevOpen) => {
        if (prevOpen && rightTab === tab) {
          return false;
        }
        return true;
      });
      setRightTab(tab);
    },
    [rightTab],
  );

  const handleToggleSidebar = () => {
    if (isMobile) {
      setMobileSidebarOpen((prev) => !prev);
    } else {
      setLeftSidebarOpen((prev) => !prev);
    }
  };

  const showTunnelSplash =
    isTauri &&
    !offlineBypass &&
    !tunnelUnlocked;

  if (showTunnelSplash) {
    const tunnelError =
      initialLoaded && snapshot.tunnel.status === "error"
        ? snapshot.tunnel.error_message || "Falha ao abrir túnel Cloudflare."
        : null;

    return (
      <div className="app-frame">
        <div
          className="app-splash"
          aria-busy={!tunnelError}
          aria-label="Iniciando túnel Cloudflare"
        >
          <div className="app-splash__drag" data-tauri-drag-region />
          <div className="app-splash__center">
            <div
              className={
                tunnelError
                  ? "app-splash__lockup app-splash__lockup--error"
                  : "app-splash__lockup"
              }
              aria-hidden="true"
            >
              {tunnelError ? (
                <div className="app-splash__logo app-splash__logo--error">
                  <BrandLogoMark size={62} shimmer={false} />
                </div>
              ) : (
                <SplashBrandLockup />
              )}
            </div>

            {tunnelError && (
              <div className="app-splash__error">
                <p className="app-splash__error-text">{tunnelError}</p>
                <div className="app-splash__error-actions">
                  <button
                    type="button"
                    className="pill-btn pill-btn--primary pill-btn--sm"
                    disabled={busy}
                    onClick={() => requireDesktop(() => startTunnel())}
                  >
                    Tentar novamente
                  </button>
                  <button
                    type="button"
                    className="pill-btn pill-btn--ghost pill-btn--sm"
                    onClick={() => setOfflineBypass(true)}
                  >
                    Continuar offline
                  </button>
                </div>
              </div>
            )}
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="app-frame app-frame--unlocked">
      <a href="#main-content" className="skip-link">
        Ir para o conteúdo principal
      </a>

      <WindowTitlebar
        isTauri={isTauri}
        snapshot={snapshot}
        sidebarOpen={isMobile ? mobileSidebarOpen : leftSidebarOpen}
        diffOpen={diffOpen && rightTab === "diff"}
        terminalOpen={diffOpen && rightTab === "terminal"}
        uiSettings={uiSettings}
        onToggleArmed={() => handleSetArmed(!snapshot.armed)}
        onOpenTools={() => setToolsOpen(true)}
        onOpenSettings={() => setSettingsOpen(true)}
        onAddFolder={() => requireDesktop(() => pickAndAddFolder())}
        onSetActiveFolder={(id) =>
          requireDesktop(() => setActiveWorkspace(id))
        }
        onToggleSidebar={handleToggleSidebar}
        onToggleDiff={() => handleToggleRightTab("diff")}
        onToggleTerminal={() => handleToggleRightTab("terminal")}
        onCollapsePanels={() => {
          setLeftSidebarOpen(false);
          setMobileSidebarOpen(false);
          setDiffOpen(false);
        }}
        onUpdateUiSettings={updateUiSettings}
      />

      <div
        className={resizeDrag ? "app-shell app-shell--resizing" : "app-shell"}
        style={
          {
            "--sidebar-w": `${effectiveLeftWidth}px`,
            "--diff-w": `${effectiveDiffWidth}px`,
          } as CSSProperties
        }
      >
        <Sidebar
          snapshot={snapshot}
          selectedChatId={selectedChat?.id ?? null}
          busy={busy}
          desktopOpen={leftSidebarOpen}
          mobileOpen={mobileSidebarOpen}
          sidebarWidth={effectiveLeftWidth}
          resizing={resizeDrag?.side === "left"}
          onStartResize={(e) => handleStartResize("left", e)}
          onResetWidth={() =>
            updateUiSettings({ sidebarWidth: SIDEBAR_WIDTH_DEFAULT })
          }
          onStepResize={(delta) =>
            updateUiSettings({
              sidebarWidth: clampDragWidthForSide(
                "left",
                uiSettings.sidebarWidth + delta,
              ),
            })
          }
          onCloseMobile={() => setMobileSidebarOpen(false)}
          onToggleArmed={handleSetArmed}
          onAddFolder={() => requireDesktop(() => pickAndAddFolder())}
          onToggleFolder={(id, enabled) =>
            requireDesktop(() => toggleWorkspace(id, enabled))
          }
          onSetActiveFolder={(id) =>
            requireDesktop(() => setActiveWorkspace(id))
          }
          onRemoveFolder={(id) => requireDesktop(() => removeWorkspace(id))}
          onSelectChat={handleSelectChat}
          onRenameChat={handleRenameChat}
          onDeleteChat={handleDeleteChat}
          onOpenDiff={() => {
            setRightTab("diff");
            setDiffOpen(true);
          }}
          onOpenSettings={() => setSettingsOpen(true)}
        />

      <main id="main-content" className="workspace-main">
        {toast && (
          <div
            className={
              toast.tone === "err"
                ? "toast-banner toast-banner--err"
                : "toast-banner"
            }
            role="status"
          >
            <span>{toast.message}</span>
            <button
              type="button"
              className="icon-btn icon-btn--xs"
              aria-label="Fechar aviso"
              onClick={() => setToast(null)}
            >
              <X size={12} strokeWidth={2} />
            </button>
          </div>
        )}

        <ActivityTimeline
          snapshot={snapshot}
          selectedChat={selectedChat}
          auditLogs={scopedAuditLogs}
          allTurns={chatTimelineTurns}
          hasMoreServerLogs={hasMoreServerLogs}
          unloadedAuditCount={unloadedAuditCount}
          loadingOlderLogs={loadingOlderLogs}
          scrollToTurnRequest={scrollToTurnRequest}
          busy={busy}
          sidebarOpen={isMobile ? mobileSidebarOpen : leftSidebarOpen}
          diffOpen={diffOpen}
          diffCount={mergedDiff.files.length}
          diffAdditions={mergedDiff.totalAdditions}
          diffDeletions={mergedDiff.totalDeletions}
          groupReadSteps={uiSettings.groupReadSteps}
          aliveSessions={aliveSessions}
          onToggleSidebar={handleToggleSidebar}
          onToggleDiff={() => handleToggleRightTab("diff")}
          onOpenDiff={(filePath) => {
            if (filePath) {
              setDiffRequestedPath((prev) => ({
                path: filePath,
                nonce: (prev?.nonce ?? 0) + 1,
              }));
            }
            setRightTab("diff");
            setDiffOpen(true);
          }}
          onOpenTools={() => setToolsOpen(true)}
          onResolveApproval={handleResolveApproval}
          onRevertTurn={handleRevertTurn}
          onStopComputerUse={() => requireDesktop(() => stopComputerUse())}
          onResumeComputerUse={() => requireDesktop(() => resumeComputerUse())}
          onKillSession={(sessionId) =>
            requireDesktop(() => killPtySession(sessionId))
          }
          onOpenTerminalSession={handleOpenTerminalSession}
          onClearHistory={() => setClearConfirmOpen(true)}
          onLoadOlderLogs={() => {
            void handleLoadOlderLogs();
          }}
        />

        <div className="control-dock-wrap">
          <div className="control-dock" role="toolbar" aria-label="Controles da sessão">
            <div className="control-dock__group">
              <ModeSelectorPopover
                mode={snapshot.approval_mode}
                busy={busy}
                onSelectMode={handleSetMode}
              />

              <button
                type="button"
                className="dock-pill dock-pill--workspace"
                disabled={busy}
                onClick={() => requireDesktop(() => pickAndAddFolder())}
                title={
                  activeWorkspace
                    ? activeWorkspace.path
                    : "Autorizar pasta de projeto"
                }
              >
                <Folder size={14} strokeWidth={1.7} aria-hidden="true" />
                <span className="dock-pill__truncate">
                  {activeWorkspace ? activeWorkspace.name : "Sem pasta"}
                </span>
              </button>
            </div>

            <div className="control-dock__group">
              <button
                type="button"
                className={
                  diffOpen && rightTab === "terminal"
                    ? "dock-pill dock-pill--active"
                    : "dock-pill"
                }
                aria-expanded={diffOpen && rightTab === "terminal"}
                onClick={() => handleToggleRightTab("terminal")}
              >
                <Terminal size={14} strokeWidth={1.7} aria-hidden="true" />
                <span className="dock-pill__label">Terminal</span>
                {snapshot.sessions.length > 0 && (
                  <span className="dock-pill__count">
                    {snapshot.sessions.length}
                  </span>
                )}
              </button>
            </div>
          </div>
        </div>
      </main>

      <DiffSidebar
        open={diffOpen}
        activeTab={rightTab}
        workspaceName={activeWorkspace?.name ?? workspaceDiff.workspace_name}
        isGitRepo={workspaceDiff.is_git_repo}
        files={mergedDiff.files}
        totalAdditions={mergedDiff.totalAdditions}
        totalDeletions={mergedDiff.totalDeletions}
        loading={diffLoading}
        sessions={snapshot.sessions}
        aliveSessions={aliveSessions}
        busy={busy}
        diffWidth={effectiveDiffWidth}
        resizing={resizeDrag?.side === "right"}
        requestedPath={diffRequestedPath}
        requestedSessionId={requestedSessionId}
        onChangeTab={setRightTab}
        onStartResize={(e) => handleStartResize("right", e)}
        onResetWidth={() =>
          updateUiSettings({ diffSidebarWidth: DIFF_WIDTH_DEFAULT })
        }
        onStepResize={(delta) =>
          updateUiSettings({
            diffSidebarWidth: clampDragWidthForSide(
              "right",
              uiSettings.diffSidebarWidth + delta,
            ),
          })
        }
        onEnsureSplitWidth={() => {
          const target = clampDragWidthForSide("right", 520);
          if (target > uiSettings.diffSidebarWidth) {
            updateUiSettings({ diffSidebarWidth: target });
          }
        }}
        onClose={() => setDiffOpen(false)}
        onRefresh={() => void refreshDiff()}
        onKillSession={(sessionId) =>
          requireDesktop(() => killPtySession(sessionId))
        }
        onClearFinishedSessions={() =>
          requireDesktop(() => clearFinishedPtySessions())
        }
      />

      <ToolsSheet
        open={toolsOpen}
        snapshot={snapshot}
        onClose={() => setToolsOpen(false)}
      />

      <SettingsSheet
        open={settingsOpen}
        isTauri={isTauri}
        busy={busy}
        snapshot={snapshot}
        uiSettings={uiSettings}
        storageStats={storageStats}
        storageBusy={storageBusy}
        onUpdateUiSettings={updateUiSettings}
        onToggleArmed={handleSetArmed}
        onSelectMode={handleSetMode}
        onStartTunnel={() => requireDesktop(() => startTunnel())}
        onStopTunnel={() => requireDesktop(() => stopTunnel())}
        onRegenerateToken={() => requireDesktop(() => regenerateToken())}
        onRefreshStorage={() => void refreshStorageStats()}
        onCleanStorage={(scope) => {
          if (scope === "cache_and_temp") {
            void executeCleanStorage("cache_and_temp");
          } else {
            setPendingStorageScope(scope);
          }
        }}
        onClose={() => setSettingsOpen(false)}
      />

      <ConfirmDialog
        open={clearConfirmOpen}
        title="Limpar histórico de atividades?"
        description="Todos os logs de auditoria desta linha do tempo serão removidos permanentemente. Os arquivos e conversas do workspace permanecem intactos."
        confirmLabel="Limpar histórico"
        cancelLabel="Cancelar"
        danger
        busy={busy}
        onCancel={() => setClearConfirmOpen(false)}
        onConfirm={() => {
          setClearConfirmOpen(false);
          requireDesktop(() => clearAuditHistory());
        }}
      />

      <ConfirmDialog
        open={pendingStorageScope !== null}
        title={
          pendingStorageScope === "all_history"
            ? "Zerar todo o histórico e resíduos locais?"
            : "Remover todos os chats concluídos?"
        }
        description={
          pendingStorageScope === "all_history"
            ? "Todos os logs, chats, aprovações resolvidas e diretórios temporários serão apagados e o banco SQLite será compactado. Suas pastas e configurações permanecem intactas."
            : "Todos os chats já concluídos e seus respectivos registros de auditoria serão excluídos permanentemente. Chats em execução e pastas permanecem intactos."
        }
        confirmLabel={
          pendingStorageScope === "all_history"
            ? "Zerar tudo"
            : "Remover concluídos"
        }
        cancelLabel="Cancelar"
        danger={pendingStorageScope === "all_history"}
        busy={storageBusy}
        onCancel={() => setPendingStorageScope(null)}
        onConfirm={() => {
          const scope = pendingStorageScope;
          setPendingStorageScope(null);
          if (scope) {
            void executeCleanStorage(scope);
          }
        }}
      />
      </div>
    </div>
  );
}
