import {
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  ArrowDown,
  Check,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  FileDiff,
  Folder,
  Monitor,
  PanelLeft,
  PanelLeftClose,
  PanelRight,
  PanelRightClose,
  RotateCcw,
  ShieldAlert,
  StopCircle,
  Trash2,
  Wrench,
  X,
} from "lucide-react";
import {
  collapseStepRows,
  extractApprovalPreview,
  extractPatchDiffFiles,
  extractPayloadView,
  formatDecisionLabel,
  formatRelativeTurnTime,
  formatRiskLevel,
  formatShortTime,
  formatStatusLabel,
  splitPathDisplay,
  summarizeTurnDisclosure,
  summarizeTurnTitle,
  type AgyStepLine,
  type RenderedStepItem,
  type TimelineTurn,
} from "../lib/timelineUtils";
import type { AppSnapshot, AuditEntry, ChatSession } from "../types";
import { DiffPreview } from "./DiffPreview";
import { FileGlyph } from "./FileGlyph";
import { BackgroundTasksPopover } from "./BackgroundTasksPopover";
import { MarkdownSummary } from "./MarkdownSummary";

const VISIBLE_TURNS_INITIAL = 6;
const TURN_PAGE_SIZE = 8;
const INITIAL_STEPS_PER_TURN = 30;
const STEP_PAGE_SIZE = 40;
const EMPTY_STEP_ROWS: RenderedStepItem[] = [];

interface ActivityTimelineProps {
  snapshot: AppSnapshot;
  selectedChat: ChatSession | null;
  auditLogs: AuditEntry[];
  allTurns: TimelineTurn[];
  hasMoreServerLogs: boolean;
  unloadedAuditCount: number;
  loadingOlderLogs: boolean;
  scrollToTurnRequest: { turnId: string; nonce: number } | null;
  busy: boolean;
  sidebarOpen: boolean;
  diffOpen: boolean;
  diffCount: number;
  diffAdditions: number;
  diffDeletions: number;
  groupReadSteps: boolean;
  aliveSessions: number;
  onToggleSidebar: () => void;
  onToggleDiff: () => void;
  onOpenDiff: (filePath?: string) => void;
  onOpenTools: () => void;
  onResolveApproval: (
    id: number,
    approved: boolean,
    rememberPrefix?: boolean,
  ) => void;
  onRevertTurn?: (turnId: number) => void;
  reversibleTurnIds?: ReadonlySet<number>;
  onStopComputerUse: () => void;
  onResumeComputerUse: () => void;
  onClearHistory: () => void;
  onKillSession?: (sessionId: number) => void;
  onOpenTerminalSession?: (sessionId: number) => void;
  onLoadOlderLogs: () => void;
}

const AgyStepRow = memo(function AgyStepRow({
  entry,
  line,
  expanded,
  live = false,
  isRunningSession = false,
  onKillSession,
  onOpenTerminalSession,
  onToggle,
}: {
  entry: AuditEntry;
  line: AgyStepLine;
  expanded: boolean;
  live?: boolean;
  isRunningSession?: boolean;
  onKillSession?: (sessionId: number) => void;
  onOpenTerminalSession?: (sessionId: number) => void;
  onToggle: (key: string) => void;
}) {
  const requestPayload = useMemo(
    () =>
      expanded
        ? extractPayloadView(entry.tool_name, entry.request_preview)
        : null,
    [expanded, entry.tool_name, entry.request_preview],
  );
  const responsePayload = useMemo(
    () =>
      expanded
        ? extractPayloadView(entry.tool_name, entry.response_preview)
        : null,
    [expanded, entry.tool_name, entry.response_preview],
  );

  const rowClasses = [
    "agy-step",
    expanded ? "agy-step--open" : "",
    live ? "agy-step--live" : "",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <div className={rowClasses}>
      <div className="agy-step__line-wrap">
        <button
          type="button"
          className="agy-step__row"
          aria-expanded={expanded}
          onClick={() => onToggle(line.key)}
        >
          <span
            className={
              line.isPending || isRunningSession
                ? "agy-step__verb cg-shimmer-text"
                : "agy-step__verb"
            }
          >
            {line.verb}
          </span>
          <FileGlyph kind={line.glyphKind} ext={line.ext} />
          <span
            className={
              line.isError
                ? "agy-step__target agy-step__target--err"
                : line.isPending || isRunningSession
                  ? "agy-step__target cg-shimmer-text"
                  : "agy-step__target"
            }
            title={line.primaryText}
          >
            {line.primaryText}
          </span>

          {line.lineRange && (
            <span className="agy-step__range">{line.lineRange}</span>
          )}
          {!line.lineRange && line.secondaryHint && (
            <span className="agy-step__meta">
              {line.secondaryHint.startsWith("×")
                ? line.secondaryHint
                : `· ${line.secondaryHint}`}
            </span>
          )}

          {line.diffStats && (
            <span className="agy-step__delta">
              <span className="diff-stat-add">+{line.diffStats.additions}</span>
              <span className="diff-stat-del">-{line.diffStats.deletions}</span>
            </span>
          )}

          {line.isError && (
            <span
              className="status-dot status-dot--err"
              title={formatStatusLabel(entry.status)}
            />
          )}

          {line.hasChevron && (
            <ChevronRight
              size={13}
              strokeWidth={1.8}
              className="agy-step__chev"
              aria-hidden="true"
            />
          )}
        </button>

        {isRunningSession && line.ptySessionId !== undefined && onKillSession && (
          <div className="agy-step__live-actions">
            {onOpenTerminalSession && (
              <button
                type="button"
                className="agy-step__action-btn"
                onClick={() => onOpenTerminalSession(line.ptySessionId!)}
                title="Abrir saída no Terminal"
                aria-label="Abrir saída no Terminal"
              >
                Terminal
              </button>
            )}
            <button
              type="button"
              className="agy-step__stop-btn"
              onClick={() => onKillSession(line.ptySessionId!)}
              title={`Encerrar comando #${line.ptySessionId}`}
              aria-label={`Encerrar comando ${line.primaryText}`}
            >
              <StopCircle size={14} strokeWidth={1.85} />
            </button>
          </div>
        )}
      </div>

      <div
        className={
          expanded ? "step-collapse step-collapse--open" : "step-collapse"
        }
        aria-hidden={!expanded}
      >
        <div className="step-collapse__inner">
          {expanded && requestPayload && responsePayload && (
            <div className="agy-step__details">
              <div className="step-card__meta">
                <span>{entry.tool_name}</span>
                <span>·</span>
                <span>{entry.duration_ms}ms</span>
                <span>·</span>
                <span>{formatShortTime(entry.created_at)}</span>
                {entry.decision !== "auto_allow" && (
                  <>
                    <span>·</span>
                    <span>{formatDecisionLabel(entry.decision)}</span>
                  </>
                )}
                {entry.status !== "ok" && (
                  <>
                    <span>·</span>
                    <span>{formatStatusLabel(entry.status)}</span>
                  </>
                )}
              </div>
              {requestPayload.kind === "command" ? (
                <>
                  <DiffPreview payload={requestPayload} />
                  <DiffPreview payload={responsePayload} label="Saída" />
                </>
              ) : (
                <>
                  <DiffPreview payload={requestPayload} label="Entrada / Diff" />
                  <DiffPreview payload={responsePayload} label="Saída" />
                </>
              )}
            </div>
          )}
        </div>
      </div>
    </div>
  );
});

const AgyChangedFilesCard = memo(function AgyChangedFilesCard({
  files,
  workspacePath,
  defaultOpen,
  canRevert = false,
  busy = false,
  onOpenDiff,
  onRevertTurn,
}: {
  files: ReturnType<typeof extractPatchDiffFiles>;
  workspacePath: string | null;
  defaultOpen: boolean;
  canRevert?: boolean;
  busy?: boolean;
  onOpenDiff: (filePath?: string) => void;
  onRevertTurn?: () => void;
}) {
  const [open, setOpen] = useState(defaultOpen);
  const [confirmingRevert, setConfirmingRevert] = useState(false);
  const manualToggleRef = useRef(false);

  useEffect(() => {
    if (!manualToggleRef.current) {
      setOpen(defaultOpen);
    }
  }, [defaultOpen]);

  useEffect(() => {
    if (!canRevert) {
      setConfirmingRevert(false);
    }
  }, [canRevert]);

  const totals = useMemo(() => {
    let add = 0;
    let del = 0;
    for (const f of files) {
      add += f.additions;
      del += f.deletions;
    }
    return { add, del };
  }, [files]);

  if (files.length === 0) return null;

  return (
    <div className="agy-files-card">
      <div className="agy-files-card__head">
        <button
          type="button"
          className="agy-files-card__toggle"
          aria-expanded={open}
          onClick={() => {
            manualToggleRef.current = true;
            setOpen((prev) => !prev);
          }}
        >
          <span>
            {files.length}{" "}
            {files.length === 1 ? "arquivo alterado" : "arquivos alterados"}
          </span>
          {(totals.add > 0 || totals.del > 0) && (
            <span className="agy-files-card__totals">
              <span className="diff-stat-add">+{totals.add}</span>
              <span className="diff-stat-del">-{totals.del}</span>
            </span>
          )}
          <ChevronDown
            size={13}
            strokeWidth={1.8}
            className={
              open ? "agy-disclosure__chev agy-disclosure__chev--open" : "agy-disclosure__chev"
            }
            aria-hidden="true"
          />
        </button>

        <div className="agy-files-card__actions">
          {canRevert &&
            onRevertTurn &&
            (confirmingRevert ? (
              <div
                className="agy-revert-confirm"
                role="group"
                aria-label="Confirmar reversão do turno"
              >
                <span className="agy-revert-confirm__label">
                  Reverter este turno?
                </span>
                <button
                  type="button"
                  className="agy-revert-confirm__btn agy-revert-confirm__btn--danger"
                  disabled={busy}
                  onClick={() => {
                    setConfirmingRevert(false);
                    onRevertTurn();
                  }}
                >
                  Confirmar
                </button>
                <button
                  type="button"
                  className="agy-revert-confirm__btn"
                  disabled={busy}
                  onClick={() => setConfirmingRevert(false)}
                >
                  Cancelar
                </button>
              </div>
            ) : (
              <button
                type="button"
                className="agy-revert-btn"
                disabled={busy}
                onClick={() => setConfirmingRevert(true)}
                title="Desfazer alterações deste turno"
              >
                <RotateCcw size={13} strokeWidth={1.75} aria-hidden="true" />
                <span>Desfazer</span>
              </button>
            ))}

          <button
            type="button"
            className="agy-review-btn"
            onClick={() => onOpenDiff()}
            title="Abrir revisão no Diff Viewer"
          >
            <FileDiff size={13} strokeWidth={1.75} aria-hidden="true" />
            <span>Revisar</span>
          </button>
        </div>
      </div>

      <div
        className={open ? "cg-collapse cg-collapse--open" : "cg-collapse"}
        aria-hidden={!open}
      >
        <div className="cg-collapse__inner">
          <div className="agy-files-card__list">
            {files.map((f) => {
              const display = splitPathDisplay(f.path, workspacePath);
              return (
                <button
                  key={f.path}
                  type="button"
                  className="agy-files-card__row"
                  onClick={() => onOpenDiff(f.path)}
                  title={`Abrir ${f.path} no Diff Viewer`}
                >
                  <span className="agy-files-card__file-left">
                    <FileGlyph kind="file" ext={display.ext} />
                    <span className="agy-files-card__name">
                      {display.fileName}
                    </span>
                    {display.dirPath && (
                      <span className="agy-files-card__dir">
                        {display.dirPath}
                      </span>
                    )}
                  </span>
                  {(f.additions > 0 || f.deletions > 0) && (
                    <span className="agy-files-card__stats">
                      <span className="diff-stat-add">+{f.additions}</span>
                      <span className="diff-stat-del">-{f.deletions}</span>
                    </span>
                  )}
                </button>
              );
            })}
          </div>
        </div>
      </div>
    </div>
  );
});

const AgyTurnSection = memo(function AgyTurnSection({
  turn,
  chatTitle,
  isLatest,
  groupReadSteps,
  expandedStepKey,
  liveNowMs,
  aliveSessionIds,
  reversibleTurnIds,
  busy = false,
  onKillSession,
  onOpenTerminalSession,
  onToggleStep,
  onOpenDiff,
  onRevertTurn,
}: {
  turn: TimelineTurn;
  chatTitle: string | null;
  isLatest: boolean;
  groupReadSteps: boolean;
  expandedStepKey: string | null;
  liveNowMs?: number;
  aliveSessionIds?: ReadonlySet<number>;
  reversibleTurnIds?: ReadonlySet<number>;
  busy?: boolean;
  onKillSession?: (sessionId: number) => void;
  onOpenTerminalSession?: (sessionId: number) => void;
  onToggleStep: (turnId: string, key: string) => void;
  onOpenDiff: (filePath?: string) => void;
  onRevertTurn?: (turnId: number) => void;
}) {
  const touchedFiles = useMemo(
    () => extractPatchDiffFiles(turn.items),
    [turn.items],
  );
  const canRevert = Boolean(
    turn.chatTurnId != null && reversibleTurnIds?.has(turn.chatTurnId),
  );
  const handleRevertTurnForSection = useMemo(
    () =>
      turn.chatTurnId != null && onRevertTurn
        ? () => onRevertTurn(turn.chatTurnId!)
        : undefined,
    [onRevertTurn, turn.chatTurnId],
  );
  const isActiveSession = turn.status === "active";
  const [workedOpen, setWorkedOpen] = useState(
    () => !groupReadSteps || isActiveSession,
  );
  const [visibleStepsLimit, setVisibleStepsLimit] = useState(
    INITIAL_STEPS_PER_TURN,
  );
  const manualToggleRef = useRef(false);
  const prevStatusRef = useRef(turn.status);

  // Expand while active; when work finishes (or groupReadSteps toggles),
  // collapse back automatically like AGY so only summary + diffs stay prominent.
  useEffect(() => {
    const prevStatus = prevStatusRef.current;
    prevStatusRef.current = turn.status;

    if (!groupReadSteps) {
      setWorkedOpen(true);
      return;
    }

    if (turn.status === "active") {
      if (!manualToggleRef.current) {
        setWorkedOpen(true);
      }
      return;
    }

    if (prevStatus === "active") {
      manualToggleRef.current = false;
      setWorkedOpen(false);
    }
  }, [turn.status, groupReadSteps]);

  const disclosure = useMemo(
    () => summarizeTurnDisclosure(turn, liveNowMs),
    [turn, liveNowMs],
  );
  const [stepsMounted, setStepsMounted] = useState(() => workedOpen);
  useEffect(() => {
    if (workedOpen) {
      setStepsMounted(true);
    }
  }, [workedOpen]);
  const shouldComputeRows = stepsMounted;
  const renderedRows = useMemo(
    () =>
      shouldComputeRows ? collapseStepRows(turn.items) : EMPTY_STEP_ROWS,
    [shouldComputeRows, turn.items],
  );

  // Keep all streamed rows mounted while active so top-row eviction never shifts scroll.
  const effectiveStepsLimit = isActiveSession
    ? renderedRows.length
    : visibleStepsLimit;
  const hiddenStepsCount = Math.max(0, renderedRows.length - effectiveStepsLimit);
  const visibleRows = useMemo(
    () =>
      hiddenStepsCount > 0
        ? renderedRows.slice(hiddenStepsCount)
        : renderedRows,
    [hiddenStepsCount, renderedRows],
  );

  const handleToggleRow = useCallback(
    (key: string) => onToggleStep(turn.id, key),
    [onToggleStep, turn.id],
  );

  const lastEntry = turn.items[turn.items.length - 1];
  const rawPrompt = turn.prompt?.trim() ?? "";
  const normalizedChatTitle = chatTitle?.trim().toLowerCase() ?? "";
  const showTurnPrompt =
    rawPrompt.length > 0 && rawPrompt.toLowerCase() !== normalizedChatTitle;
  const showFallbackTitle = !chatTitle && Boolean(turn.title);

  return (
    <section className="agy-turn" data-turn-id={turn.id}>
      {showTurnPrompt ? (
        <div className="agy-turn__prompt">{rawPrompt}</div>
      ) : (
        showFallbackTitle && (
          <div className="agy-turn__title-row">
            <h3 className="agy-turn__title">{turn.title}</h3>
          </div>
        )
      )}

      <button
        type="button"
        className="agy-disclosure agy-disclosure--worked"
        aria-expanded={workedOpen}
        onClick={() => {
          manualToggleRef.current = true;
          setWorkedOpen((prev) => !prev);
        }}
      >
        <span className={isActiveSession ? "cg-shimmer-text" : undefined}>
          {disclosure.durationLabel}
        </span>
        {!workedOpen && turn.items.length > 0 && (
          <span className="agy-disclosure__hint">· {disclosure.summaryLine}</span>
        )}
        <ChevronDown
          size={13}
          strokeWidth={1.8}
          className={
            workedOpen
              ? "agy-disclosure__chev agy-disclosure__chev--open"
              : "agy-disclosure__chev"
          }
          aria-hidden="true"
        />
      </button>

      <div
        className={workedOpen ? "cg-collapse cg-collapse--open" : "cg-collapse"}
        aria-hidden={!workedOpen}
      >
        <div className="cg-collapse__inner">
          <div className="agy-turn__body">
            {turn.items.length === 0 && isActiveSession && (
              <div className="agy-turn__active-hint">
                <span
                  className="cg-loading-dots cg-loading-dots--sm"
                  aria-hidden="true"
                >
                  <span className="cg-dot" />
                  <span className="cg-dot" />
                  <span className="cg-dot" />
                </span>{" "}
                <span className="cg-shimmer-text">
                  Sessão iniciada — acompanhando etapas em tempo real...
                </span>
              </div>
            )}

            {stepsMounted && renderedRows.length > 0 && (
              <div className="agy-steps">
                {hiddenStepsCount > 0 && (
                  <button
                    type="button"
                    className="agy-steps__more-btn"
                    onClick={() =>
                      setVisibleStepsLimit((prev) => prev + STEP_PAGE_SIZE)
                    }
                  >
                    <ChevronUp
                      size={12}
                      strokeWidth={1.9}
                      aria-hidden="true"
                    />
                    <span>
                      Mostrar mais{" "}
                      {Math.min(STEP_PAGE_SIZE, hiddenStepsCount)}{" "}
                      {Math.min(STEP_PAGE_SIZE, hiddenStepsCount) === 1
                        ? "etapa anterior"
                        : "etapas anteriores"}{" "}
                      ({renderedRows.length} no total)
                    </span>
                  </button>
                )}

                {visibleRows.map(({ entry, line }) => (
                  <AgyStepRow
                    key={line.key}
                    entry={entry}
                    line={line}
                    expanded={expandedStepKey === line.key}
                    live={isActiveSession}
                    isRunningSession={
                      line.ptySessionId !== undefined &&
                      Boolean(aliveSessionIds?.has(line.ptySessionId))
                    }
                    onKillSession={onKillSession}
                    onOpenTerminalSession={onOpenTerminalSession}
                    onToggle={handleToggleRow}
                  />
                ))}
              </div>
            )}
          </div>
        </div>
      </div>

      {!isActiveSession && turn.summary && turn.summary.trim().length > 0 && (
        <div className="agy-turn__summary">
          <MarkdownSummary text={turn.summary} onOpenFile={onOpenDiff} />
        </div>
      )}

      {!isActiveSession && (
        <AgyChangedFilesCard
          files={touchedFiles}
          workspacePath={turn.workspacePath}
          defaultOpen={isLatest}
          canRevert={canRevert}
          busy={busy}
          onOpenDiff={onOpenDiff}
          onRevertTurn={handleRevertTurnForSection}
        />
      )}

      {lastEntry ? (
        <div className="agy-turn__footer">
          {formatRelativeTurnTime(lastEntry.created_at)}
        </div>
      ) : (
        <div className="agy-turn__footer">
          {formatRelativeTurnTime(turn.startedAt)}
        </div>
      )}
    </section>
  );
});

export function ActivityTimeline({
  snapshot,
  selectedChat,
  auditLogs,
  allTurns,
  hasMoreServerLogs,
  loadingOlderLogs,
  scrollToTurnRequest,
  busy,
  sidebarOpen,
  diffOpen,
  diffCount,
  diffAdditions,
  diffDeletions,
  groupReadSteps,
  aliveSessions,
  onToggleSidebar,
  onToggleDiff,
  onOpenDiff,
  onOpenTools,
  onResolveApproval,
  onRevertTurn,
  reversibleTurnIds,
  onStopComputerUse,
  onResumeComputerUse,
  onKillSession,
  onOpenTerminalSession,
  onClearHistory,
  onLoadOlderLogs,
}: ActivityTimelineProps) {
  const [expandedStep, setExpandedStep] = useState<{
    turnId: string;
    stepKey: string;
  } | null>(null);
  const [visibleTurnCount, setVisibleTurnCount] = useState(
    VISIBLE_TURNS_INITIAL,
  );
  const [showJumpLatest, setShowJumpLatest] = useState(false);
  const [activeRailTurnId, setActiveRailTurnId] = useState<string | null>(null);
  const [liveNowMs, setLiveNowMs] = useState(() => Date.now());
  const scrollRef = useRef<HTMLDivElement>(null);
  const stickBottomRef = useRef(true);
  const anchorRef = useRef<{ turnId: string; offsetTop: number } | null>(null);
  const pendingServerRevealRef = useRef(false);
  const pendingScrollTurnRef = useRef<string | null>(null);
  const lastHandledScrollNonceRef = useRef<number>(0);
  const prevHeadRef = useRef({ newestId: 0, pendingCount: 0, chatCount: 0 });

  const activeWorkspace = useMemo(
    () =>
      snapshot.workspaces.find((w) => w.is_active && w.enabled) ??
      snapshot.workspaces.find((w) => w.enabled) ??
      null,
    [snapshot.workspaces],
  );

  const turns = allTurns;

  const aliveSessionIds = useMemo(
    () =>
      new Set(
        snapshot.sessions.filter((s) => s.alive).map((s) => s.session_id),
      ),
    [snapshot.sessions],
  );

  const effectiveReversibleTurnIds = useMemo(
    () => reversibleTurnIds ?? new Set(snapshot.reversible_turn_ids ?? []),
    [reversibleTurnIds, snapshot.reversible_turn_ids],
  );

  const hasActiveChat = useMemo(
    () => turns.some((t) => t.status === "active"),
    [turns],
  );

  useEffect(() => {
    if (!hasActiveChat) return;
    setLiveNowMs(Date.now());
    const id = window.setInterval(() => {
      setLiveNowMs(Date.now());
    }, 1000);
    return () => window.clearInterval(id);
  }, [hasActiveChat]);

  useEffect(() => {
    if (
      !scrollToTurnRequest ||
      scrollToTurnRequest.nonce === lastHandledScrollNonceRef.current
    ) {
      return;
    }
    const targetIdx = allTurns.findIndex(
      (t) => t.id === scrollToTurnRequest.turnId,
    );
    if (targetIdx < 0) return;
    lastHandledScrollNonceRef.current = scrollToTurnRequest.nonce;
    const neededCount = allTurns.length - targetIdx;
    setVisibleTurnCount((prev) => Math.max(prev, neededCount));
    pendingScrollTurnRef.current = scrollToTurnRequest.turnId;
  }, [scrollToTurnRequest, allTurns]);

  useEffect(() => {
    const turnId = pendingScrollTurnRef.current;
    const container = scrollRef.current;
    if (!turnId || !container) return;
    const target = container.querySelector<HTMLElement>(
      `[data-turn-id="${CSS.escape(turnId)}"]`,
    );
    if (target) {
      pendingScrollTurnRef.current = null;
      stickBottomRef.current = false;
      target.scrollIntoView({ behavior: "smooth", block: "start" });
    }
  }, [visibleTurnCount, turns]);

  const sliceStart = Math.max(0, turns.length - visibleTurnCount);
  const visibleTurns = useMemo(
    () => (sliceStart > 0 ? turns.slice(sliceStart) : turns),
    [turns, sliceStart],
  );
  const hiddenTurnsCount = sliceStart;

  useEffect(() => {
    if (auditLogs.length === 0) {
      setVisibleTurnCount(VISIBLE_TURNS_INITIAL);
      setExpandedStep(null);
      setShowJumpLatest(false);
      stickBottomRef.current = true;
    }
  }, [auditLogs.length]);

  const handleScroll = () => {
    const el = scrollRef.current;
    if (!el) return;
    const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    stickBottomRef.current = distanceFromBottom < 64;
    const nextJump = distanceFromBottom > 240;
    setShowJumpLatest((prev) => (prev === nextJump ? prev : nextJump));

    const containerTop = el.getBoundingClientRect().top;
    const sections = el.querySelectorAll<HTMLElement>("[data-turn-id]");
    let bestId: string | null = null;
    if (distanceFromBottom < 24 && sections.length > 0) {
      bestId = sections[sections.length - 1].dataset.turnId ?? null;
    } else {
      for (const sec of sections) {
        const rect = sec.getBoundingClientRect();
        if (rect.top - containerTop <= 140) {
          bestId = sec.dataset.turnId ?? bestId;
        }
      }
      if (!bestId && sections.length > 0) {
        bestId = sections[0].dataset.turnId ?? null;
      }
    }
    if (bestId) {
      setActiveRailTurnId((prev) => (prev === bestId ? prev : bestId));
    }
  };

  useEffect(() => {
    setVisibleTurnCount(VISIBLE_TURNS_INITIAL);
    setExpandedStep(null);
    setShowJumpLatest(false);
    stickBottomRef.current = true;
    const newest = allTurns[allTurns.length - 1];
    setActiveRailTurnId(newest ? newest.id : null);
    if (scrollRef.current) {
      window.requestAnimationFrame(() => {
        if (scrollRef.current) {
          scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
        }
      });
    }
  }, [selectedChat?.id]);

  const handleRailJump = useCallback(
    (turnId: string) => {
      const idx = turns.findIndex((t) => t.id === turnId);
      if (idx < 0) return;
      setActiveRailTurnId(turnId);
      const neededCount = turns.length - idx;
      if (neededCount > visibleTurnCount) {
        setVisibleTurnCount(neededCount);
        pendingScrollTurnRef.current = turnId;
        return;
      }
      const container = scrollRef.current;
      const target = container?.querySelector<HTMLElement>(
        `[data-turn-id="${CSS.escape(turnId)}"]`,
      );
      if (target) {
        stickBottomRef.current = false;
        target.scrollIntoView({ behavior: "smooth", block: "start" });
      }
    },
    [turns, visibleTurnCount],
  );

  const handleUserScrollIntent = () => {
    pendingScrollTurnRef.current = null;
  };

  useEffect(() => {
    if (!loadingOlderLogs && pendingServerRevealRef.current) {
      pendingServerRevealRef.current = false;
      setVisibleTurnCount((prev) => prev + TURN_PAGE_SIZE);
    }
  }, [loadingOlderLogs]);

  useLayoutEffect(() => {
    const anchor = anchorRef.current;
    const container = scrollRef.current;
    if (!anchor || !container) return;
    const target = container.querySelector<HTMLElement>(
      `[data-turn-id="${CSS.escape(anchor.turnId)}"]`,
    );
    if (target) {
      const delta = target.getBoundingClientRect().top - anchor.offsetTop;
      if (Math.abs(delta) > 0.5) {
        container.scrollTop += delta;
      }
    }
    if (!loadingOlderLogs && !pendingServerRevealRef.current) {
      anchorRef.current = null;
    }
  }, [visibleTurns, visibleTurnCount, loadingOlderLogs]);

  const newestAuditId = auditLogs[0]?.id ?? 0;
  const chatSessionsCount = snapshot.chat_sessions.length;

  useEffect(() => {
    const el = scrollRef.current;
    const prev = prevHeadRef.current;
    const hasNewContent =
      newestAuditId > prev.newestId ||
      snapshot.pending_approvals.length > prev.pendingCount ||
      chatSessionsCount > prev.chatCount ||
      (prev.newestId === 0 && newestAuditId > 0);
    prevHeadRef.current = {
      newestId: newestAuditId,
      pendingCount: snapshot.pending_approvals.length,
      chatCount: chatSessionsCount,
    };
    if (!el || !stickBottomRef.current || !hasNewContent) return;
    const frame = window.requestAnimationFrame(() => {
      if (stickBottomRef.current && scrollRef.current) {
        scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
      }
    });
    return () => window.cancelAnimationFrame(frame);
  }, [newestAuditId, snapshot.pending_approvals.length, chatSessionsCount]);

  const toggleStep = useCallback((turnId: string, stepKey: string) => {
    setExpandedStep((prev) =>
      prev && prev.turnId === turnId && prev.stepKey === stepKey
        ? null
        : { turnId, stepKey },
    );
  }, []);

  const handleLoadOlderTurns = useCallback(() => {
    const container = scrollRef.current;
    const firstTurn = visibleTurns[0];
    if (container && firstTurn) {
      const el = container.querySelector<HTMLElement>(
        `[data-turn-id="${CSS.escape(firstTurn.id)}"]`,
      );
      if (el) {
        anchorRef.current = {
          turnId: firstTurn.id,
          offsetTop: el.getBoundingClientRect().top,
        };
      }
    }

    if (hiddenTurnsCount >= TURN_PAGE_SIZE) {
      setVisibleTurnCount((prev) => prev + TURN_PAGE_SIZE);
      return;
    }
    if (hiddenTurnsCount > 0) {
      setVisibleTurnCount((prev) => prev + TURN_PAGE_SIZE);
    }
    if (hasMoreServerLogs) {
      pendingServerRevealRef.current = true;
      onLoadOlderLogs();
    }
  }, [
    visibleTurns,
    hiddenTurnsCount,
    hasMoreServerLogs,
    onLoadOlderLogs,
  ]);

  const scrollToLatest = () => {
    const el = scrollRef.current;
    if (!el) return;
    stickBottomRef.current = true;
    setShowJumpLatest(false);
    el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
  };

  const isEmpty =
    visibleTurns.length === 0 &&
    snapshot.pending_approvals.length === 0 &&
    !hasMoreServerLogs;

  const hasPaginationBar = hiddenTurnsCount > 0 || hasMoreServerLogs;
  const paginationLabel = loadingOlderLogs
    ? "Carregando..."
    : hasMoreServerLogs
      ? "Turnos anteriores"
      : `Turnos anteriores (${hiddenTurnsCount})`;

  return (
    <div className="timeline-shell">
      <header className="thread-header">
        <div className="thread-header__left">
          <button
            type="button"
            className="icon-btn icon-btn--sm thread-sidebar-toggle"
            onClick={onToggleSidebar}
            aria-expanded={sidebarOpen}
            title={sidebarOpen ? "Recolher barra lateral" : "Abrir barra lateral"}
            aria-label={sidebarOpen ? "Recolher barra lateral" : "Abrir barra lateral"}
          >
            {sidebarOpen ? (
              <PanelLeftClose size={16} strokeWidth={1.75} />
            ) : (
              <PanelLeft size={16} strokeWidth={1.75} />
            )}
          </button>

          <div className="thread-title-group">
            <h1 className="thread-title">
              {selectedChat
                ? selectedChat.title
                : activeWorkspace
                  ? activeWorkspace.name
                  : "ChatGPT Code"}
            </h1>
            <span className="thread-subtitle" title={activeWorkspace?.path}>
              {activeWorkspace
                ? `${activeWorkspace.name} · ${activeWorkspace.path}`
                : `127.0.0.1:${snapshot.mcp_port}`}
            </span>
          </div>

          {!snapshot.armed && (
            <span className="tag tag--warn">Pausado</span>
          )}
          {snapshot.pending_approvals.length > 0 && (
            <button
              type="button"
              className="tag tag--warn tag--btn"
              onClick={scrollToLatest}
            >
              <span className="status-dot status-dot--warn status-dot--pulse" />
              {snapshot.pending_approvals.length} pendente
              {snapshot.pending_approvals.length > 1 ? "s" : ""}
            </button>
          )}
        </div>

        <div className="thread-header__right">
          {(auditLogs.length > 0 || snapshot.audit_total_count > 0) && (
            <button
              type="button"
              className="icon-btn icon-btn--sm"
              disabled={busy}
              onClick={onClearHistory}
              title="Limpar histórico"
              aria-label="Limpar histórico"
            >
              <Trash2 size={14} strokeWidth={1.7} />
            </button>
          )}

          <button
            type="button"
            className="header-tool-btn"
            onClick={onOpenTools}
            title="Ferramentas MCP"
            aria-label="Ferramentas MCP"
          >
            <Wrench size={14} strokeWidth={1.75} />
            <span className="header-tool-btn__label">Ferramentas</span>
            {snapshot.tools.length > 0 && (
              <span className="header-diff-btn__badge">
                {snapshot.tools.length}
              </span>
            )}
          </button>

          <button
            type="button"
            className={
              diffOpen
                ? "header-diff-btn header-diff-btn--active"
                : "header-diff-btn"
            }
            onClick={onToggleDiff}
            aria-pressed={diffOpen}
            title={diffOpen ? "Recolher alterações" : "Abrir alterações"}
            aria-label={diffOpen ? "Recolher alterações" : "Abrir alterações"}
          >
            {diffOpen ? (
              <PanelRightClose size={15} strokeWidth={1.75} />
            ) : (
              <PanelRight size={15} strokeWidth={1.75} />
            )}
            <span className="header-diff-btn__label">Diff</span>
            {diffCount > 0 && (
              <span className="header-diff-btn__badge">{diffCount}</span>
            )}
            {(diffAdditions > 0 || diffDeletions > 0) && (
              <span className="header-diff-btn__delta">
                <span className="diff-stat-add">+{diffAdditions}</span>
                <span className="diff-stat-del">-{diffDeletions}</span>
              </span>
            )}
          </button>
        </div>
      </header>

      {(snapshot.computer_use_active || snapshot.computer_use_aborted) && (
        <div
          className={
            snapshot.computer_use_aborted
              ? "cu-banner cu-banner--aborted"
              : "cu-banner cu-banner--active"
          }
          role="status"
          aria-live="polite"
        >
          <div className="cu-banner__left">
            {snapshot.computer_use_aborted ? (
              <span className="status-dot status-dot--warn" aria-hidden="true" />
            ) : (
              <span className="cg-spinner cg-spinner--xs" aria-hidden="true" />
            )}
            <Monitor size={14} strokeWidth={1.8} aria-hidden="true" />
            <span className="cu-banner__title">
              {snapshot.computer_use_aborted
                ? "Computer Use pausado"
                : "Computer Use ativo"}
            </span>
            {snapshot.computer_use_action &&
              !snapshot.computer_use_aborted && (
                <span className="cu-banner__action">
                  {snapshot.computer_use_action}
                </span>
              )}
          </div>
          <div className="cu-banner__right">
            {!snapshot.computer_use_aborted && (
              <span className="cu-banner__hint">
                <kbd className="cu-kbd">Esc</kbd> para pausar
              </span>
            )}
            {snapshot.computer_use_aborted ? (
              <button
                type="button"
                className="pill-btn pill-btn--secondary pill-btn--xs"
                disabled={busy}
                onClick={onResumeComputerUse}
              >
                Retomar
              </button>
            ) : (
              <button
                type="button"
                className="pill-btn pill-btn--ghost pill-btn--xs"
                disabled={busy}
                onClick={onStopComputerUse}
              >
                Pausar
              </button>
            )}
          </div>
        </div>
      )}

      <div className="timeline-scroll-wrap">
        {!isEmpty && turns.length > 0 && (
          <nav className="timeline-rail" aria-label="Linha do tempo dos turnos">
            {turns.map((turn, idx) => {
              const railLabel =
                (turn.prompt && turn.prompt.trim().length > 0
                  ? turn.prompt.trim()
                  : null) ||
                summarizeTurnTitle(turn) ||
                `Turno ${idx + 1}`;
              const isSelectedRail =
                activeRailTurnId != null
                  ? turn.id === activeRailTurnId
                  : idx === turns.length - 1;
              return (
                <button
                  key={turn.id}
                  type="button"
                  className={
                    isSelectedRail
                      ? "timeline-rail__item timeline-rail__item--active"
                      : "timeline-rail__item"
                  }
                  onClick={() => handleRailJump(turn.id)}
                  aria-label={railLabel}
                  aria-current={isSelectedRail ? "step" : undefined}
                >
                  <span
                    className={
                      turn.status === "active"
                        ? "timeline-rail__tick timeline-rail__tick--live"
                        : "timeline-rail__tick"
                    }
                    aria-hidden="true"
                  />
                  <span className="timeline-rail__tooltip" role="tooltip">
                    <span className="timeline-rail__tooltip-title">
                      {railLabel}
                    </span>
                    <span className="timeline-rail__tooltip-time">
                      {turn.status === "active"
                        ? "agora"
                        : formatRelativeTurnTime(turn.startedAt)}
                    </span>
                  </span>
                </button>
              );
            })}
          </nav>
        )}

        <div
          ref={scrollRef}
          onScroll={handleScroll}
          onWheel={(e) => {
            handleUserScrollIntent();
            if (e.deltaY < 0) {
              stickBottomRef.current = false;
            }
          }}
          onTouchStart={handleUserScrollIntent}
          onPointerDown={handleUserScrollIntent}
          className="timeline-scroll"
        >
          {isEmpty ? (
            <div className="timeline-empty cg-empty">
              <div className="timeline-empty__glyph cg-empty__tile" aria-hidden="true">
                <Folder size={17} strokeWidth={1.65} />
              </div>
              <h2 className="timeline-empty__title cg-empty__title">
                {selectedChat
                  ? selectedChat.title
                  : activeWorkspace
                    ? activeWorkspace.name
                    : "Nenhuma atividade ainda"}
              </h2>
              <p className="timeline-empty__sub cg-empty__desc">
                Aguardando comandos do ChatGPT.
              </p>
            </div>
          ) : (
            <div className="timeline-thread agy-thread">
              {hasPaginationBar && (
                <div className="timeline-pagination">
                  <button
                    type="button"
                    className="timeline-load-more-btn"
                    disabled={loadingOlderLogs}
                    onClick={handleLoadOlderTurns}
                  >
                    <ChevronUp size={13} strokeWidth={1.9} aria-hidden="true" />
                    <span>{paginationLabel}</span>
                  </button>
                </div>
              )}

              {visibleTurns.length === 0 &&
                hasMoreServerLogs &&
                snapshot.pending_approvals.length === 0 && (
                  <p className="timeline-empty__sub" style={{ textAlign: "center" }}>
                    Nenhum item deste chat na janela atual — carregue o histórico anterior acima.
                  </p>
                )}

              {visibleTurns.map((turn, idx) => (
                <AgyTurnSection
                  key={turn.id}
                  turn={turn}
                  chatTitle={selectedChat?.title ?? null}
                  isLatest={idx === visibleTurns.length - 1}
                  groupReadSteps={groupReadSteps}
                  expandedStepKey={
                    expandedStep?.turnId === turn.id ? expandedStep.stepKey : null
                  }
                  liveNowMs={turn.status === "active" ? liveNowMs : undefined}
                  aliveSessionIds={aliveSessionIds}
                  reversibleTurnIds={effectiveReversibleTurnIds}
                  busy={busy}
                  onKillSession={onKillSession}
                  onOpenTerminalSession={onOpenTerminalSession}
                  onToggleStep={toggleStep}
                  onOpenDiff={onOpenDiff}
                  onRevertTurn={onRevertTurn}
                />
              ))}

              {snapshot.pending_approvals.map((item) => {
                const payload = extractApprovalPreview(item);
                const highRisk = item.risk_level === "high";
                return (
                  <section
                    key={`approval-${item.id}`}
                    className={
                      highRisk
                        ? "approval-inline approval-inline--high"
                        : "approval-inline"
                    }
                    aria-label={`Aprovação pendente ${item.summary}`}
                  >
                    <div className="approval-inline__head">
                      <div className="approval-inline__title-row">
                        <span className="status-dot status-dot--warn status-dot--pulse" />
                        <ShieldAlert size={15} strokeWidth={1.8} aria-hidden="true" />
                        <span className="approval-inline__title">
                          {item.summary}
                        </span>
                        <span className="agy-step__meta">{item.tool_name}</span>
                        <span className={highRisk ? "tag tag--err" : "tag tag--warn"}>
                          risco {formatRiskLevel(item.risk_level)}
                        </span>
                      </div>
                    </div>

                    <DiffPreview payload={payload} />

                    <div className="approval-inline__actions">
                      <button
                        type="button"
                        className="pill-btn pill-btn--ghost"
                        disabled={busy}
                        onClick={() => onResolveApproval(item.id, false)}
                      >
                        <X size={14} strokeWidth={1.9} />
                        Recusar
                      </button>
                      {item.tool_name === "exec_command" &&
                        item.risk_level !== "high" && (
                          <button
                            type="button"
                            className="pill-btn pill-btn--secondary"
                            disabled={busy}
                            onClick={() =>
                              onResolveApproval(item.id, true, true)
                            }
                            title="Aprovar e permitir sempre comandos com este prefixo"
                          >
                            Aprovar sempre prefixo
                          </button>
                        )}
                      <button
                        type="button"
                        className="pill-btn pill-btn--primary"
                        disabled={busy}
                        onClick={() => onResolveApproval(item.id, true)}
                      >
                        <Check size={14} strokeWidth={2} />
                        Aprovar
                      </button>
                    </div>
                  </section>
                );
              })}

              {snapshot.pending_approvals.length > 0 && (
                <div className="agy-live-note agy-live-note--warn">
                  <span
                    role="status"
                    aria-label="Aguardando revisão"
                    className="cg-loading-dots cg-loading-dots--sm"
                  >
                    <span className="cg-dot" />
                    <span className="cg-dot" />
                    <span className="cg-dot" />
                  </span>
                  <span className="cg-shimmer-text">
                    Aguardando revisão para continuar...
                  </span>
                </div>
              )}

              {aliveSessions > 0 && (
                <BackgroundTasksPopover
                  sessions={snapshot.sessions}
                  busy={busy}
                  onSelectSession={onOpenTerminalSession}
                  onKillSession={onKillSession}
                />
              )}
            </div>
          )}
        </div>

        {showJumpLatest && !isEmpty && (
          <button
            type="button"
            className="timeline-jump-btn"
            onClick={scrollToLatest}
            title="Ir para as ações mais recentes"
            aria-label="Ir para as ações mais recentes"
          >
            <ArrowDown size={15} strokeWidth={2} aria-hidden="true" />
          </button>
        )}
      </div>
    </div>
  );
}