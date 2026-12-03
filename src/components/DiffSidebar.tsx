import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
} from "react";
import {
  Check,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Columns2,
  Copy,
  FileDiff,
  Folder,
  RefreshCw,
  Rows2,
  StopCircle,
  Terminal,
  Trash2,
  X,
} from "lucide-react";
import { extractFolderName } from "../lib/timelineUtils";
import type { DiffFileEntry, PtySessionInfo } from "../types";
import { DiffPreview } from "./DiffPreview";
import { FileGlyph } from "./FileGlyph";

export type RightSidebarTab = "diff" | "terminal";

interface DiffSidebarProps {
  open: boolean;
  activeTab: RightSidebarTab;
  workspaceName: string;
  isGitRepo: boolean;
  files: DiffFileEntry[];
  totalAdditions: number;
  totalDeletions: number;
  loading: boolean;
  sessions: PtySessionInfo[];
  aliveSessions: number;
  busy: boolean;
  diffWidth: number;
  resizing: boolean;
  requestedPath?: { path: string; nonce: number } | null;
  requestedSessionId?: { sessionId: number; nonce: number } | null;
  onChangeTab: (tab: RightSidebarTab) => void;
  onStartResize: (event: ReactPointerEvent<HTMLDivElement>) => void;
  onResetWidth: () => void;
  onStepResize: (delta: number) => void;
  onEnsureSplitWidth?: () => void;
  onClose: () => void;
  onRefresh: () => void;
  onKillSession: (sessionId: number) => void;
  onClearFinishedSessions: () => void;
}

function splitPathParts(path: string): { fileName: string; dirName: string } {
  const normalized = path.replace(/\\/g, "/");
  const idx = normalized.lastIndexOf("/");
  if (idx === -1) {
    return { fileName: normalized, dirName: "" };
  }
  return {
    fileName: normalized.slice(idx + 1),
    dirName: normalized.slice(0, idx),
  };
}

function formatStatusTitle(status: string): string {
  switch (status) {
    case "A":
    case "added":
      return "Adicionado";
    case "?":
    case "untracked":
      return "Novo arquivo";
    case "D":
    case "deleted":
      return "Removido";
    case "R":
    case "renamed":
      return "Renomeado";
    default:
      return "Modificado";
  }
}

export function DiffSidebar({
  open,
  activeTab,
  workspaceName,
  files,
  totalAdditions,
  totalDeletions,
  loading,
  sessions,
  aliveSessions,
  busy,
  diffWidth,
  resizing,
  requestedPath,
  requestedSessionId,
  onChangeTab,
  onStartResize,
  onResetWidth,
  onStepResize,
  onEnsureSplitWidth,
  onClose,
  onRefresh,
  onKillSession,
  onClearFinishedSessions,
}: DiffSidebarProps) {
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [filesListOpen, setFilesListOpen] = useState(true);
  const [viewMode, setViewMode] = useState<"unified" | "split">("unified");
  const [copied, setCopied] = useState(false);
  const [copiedPath, setCopiedPath] = useState(false);
  const [copiedCmd, setCopiedCmd] = useState(false);
  const [selectedSessionId, setSelectedSessionId] = useState<number | null>(null);
  const termOutputRef = useRef<HTMLPreElement>(null);
  const termStickBottomRef = useRef(true);

  useEffect(() => {
    if (!requestedSessionId) return;
    if (sessions.some((s) => s.session_id === requestedSessionId.sessionId)) {
      setSelectedSessionId(requestedSessionId.sessionId);
    }
  }, [requestedSessionId, sessions]);

  useEffect(() => {
    if (sessions.length === 0) {
      setSelectedSessionId(null);
      return;
    }
    if (
      selectedSessionId === null ||
      !sessions.some((s) => s.session_id === selectedSessionId)
    ) {
      const alive = sessions.find((s) => s.alive);
      setSelectedSessionId(alive ? alive.session_id : sessions[0].session_id);
    }
  }, [sessions, selectedSessionId]);

  const activeSession =
    sessions.find((s) => s.session_id === selectedSessionId) ??
    sessions[0] ??
    null;

  const finishedSessionCount = useMemo(
    () => sessions.filter((s) => !s.alive).length,
    [sessions],
  );

  useEffect(() => {
    termStickBottomRef.current = true;
  }, [activeSession?.session_id]);

  useEffect(() => {
    if (open && activeTab === "terminal" && termStickBottomRef.current && termOutputRef.current) {
      termOutputRef.current.scrollTop = termOutputRef.current.scrollHeight;
    }
  }, [open, activeTab, activeSession?.output_tail]);

  const handleTermScroll = () => {
    const el = termOutputRef.current;
    if (!el) return;
    const distance = el.scrollHeight - el.scrollTop - el.clientHeight;
    termStickBottomRef.current = distance < 24;
  };

  useEffect(() => {
    if (!requestedPath || files.length === 0) return;
    const norm = requestedPath.path.replace(/\\/g, "/").toLowerCase();
    const match =
      files.find((f) => f.path.replace(/\\/g, "/").toLowerCase() === norm) ??
      files.find((f) =>
        norm.endsWith("/" + f.path.replace(/\\/g, "/").toLowerCase()),
      ) ??
      files.find((f) =>
        f.path.replace(/\\/g, "/").toLowerCase().endsWith("/" + norm),
      );
    if (match) {
      setSelectedPath(match.path);
    }
  }, [requestedPath, files]);

  useEffect(() => {
    if (files.length === 0) {
      setSelectedPath(null);
      return;
    }
    if (!selectedPath || !files.some((f) => f.path === selectedPath)) {
      setSelectedPath(files[0].path);
    }
  }, [files, selectedPath]);

  const activeIndex = useMemo(() => {
    if (files.length === 0) return -1;
    const idx = files.findIndex((f) => f.path === selectedPath);
    return idx >= 0 ? idx : 0;
  }, [files, selectedPath]);

  const activeFile = activeIndex >= 0 ? files[activeIndex] : null;

  const handleCopyDiff = async () => {
    if (!activeFile) return;
    try {
      await navigator.clipboard.writeText(activeFile.diff_text);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1600);
    } catch {
      // Ignore clipboard failures in restricted environments.
    }
  };

  const handleCopyPath = async () => {
    if (!activeFile) return;
    try {
      await navigator.clipboard.writeText(activeFile.path);
      setCopiedPath(true);
      window.setTimeout(() => setCopiedPath(false), 1400);
    } catch {
      // Ignore clipboard failures.
    }
  };

  const handleCopyCmd = async () => {
    if (!activeSession) return;
    try {
      await navigator.clipboard.writeText(activeSession.cmd);
      setCopiedCmd(true);
      window.setTimeout(() => setCopiedCmd(false), 1400);
    } catch {
      // Ignore clipboard failures.
    }
  };

  const toggleViewMode = () => {
    const next = viewMode === "unified" ? "split" : "unified";
    setViewMode(next);
    if (next === "split") {
      onEnsureSplitWidth?.();
    }
  };

  const stepFile = (delta: number) => {
    if (files.length <= 1 || activeIndex < 0) return;
    const nextIdx = (activeIndex + delta + files.length) % files.length;
    setSelectedPath(files[nextIdx].path);
  };

  const sidebarClasses = [
    "diff-sidebar",
    open ? "diff-sidebar--open" : "diff-sidebar--collapsed",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <aside
      className={sidebarClasses}
      aria-label="Painel de alterações e terminal"
      aria-hidden={!open}
    >
      {open && (
        <div
          role="separator"
          tabIndex={0}
          aria-orientation="vertical"
          aria-label="Redimensionar painel lateral direito"
          aria-valuemin={280}
          aria-valuemax={820}
          aria-valuenow={diffWidth}
          title="Arraste para redimensionar (duplo clique para restaurar)"
          className={
            resizing
              ? "panel-resize-handle panel-resize-handle--left panel-resize-handle--active"
              : "panel-resize-handle panel-resize-handle--left"
          }
          onPointerDown={onStartResize}
          onPointerMove={(e) => {
            const rect = e.currentTarget.getBoundingClientRect();
            const pct = ((e.clientY - rect.top) / Math.max(1, rect.height)) * 100;
            e.currentTarget.style.setProperty(
              "--resize-origin-y",
              `${Math.max(12, Math.min(88, pct)).toFixed(1)}%`,
            );
          }}
          onPointerEnter={(e) => {
            const rect = e.currentTarget.getBoundingClientRect();
            const pct = ((e.clientY - rect.top) / Math.max(1, rect.height)) * 100;
            e.currentTarget.style.setProperty(
              "--resize-origin-y",
              `${Math.max(12, Math.min(88, pct)).toFixed(1)}%`,
            );
          }}
          onDoubleClick={onResetWidth}
          onKeyDown={(e) => {
            if (e.key === "ArrowLeft") {
              e.preventDefault();
              onStepResize(16);
            } else if (e.key === "ArrowRight") {
              e.preventDefault();
              onStepResize(-16);
            } else if (e.key === "Home") {
              e.preventDefault();
              onResetWidth();
            }
          }}
        />
      )}
      <div className="diff-sidebar__inner">
        <div className="right-pane__header">
          <div className="right-pane__tabs" role="tablist" aria-label="Abas do painel lateral direito">
            <button
              type="button"
              role="tab"
              aria-selected={activeTab === "diff"}
              className={
                activeTab === "diff"
                  ? "right-pane__tab right-pane__tab--active"
                  : "right-pane__tab"
              }
              onClick={() => onChangeTab("diff")}
            >
              <FileDiff size={13} strokeWidth={1.85} aria-hidden="true" />
              <span className="diff-tab__label">Alterações</span>
              {files.length > 0 && (
                <span className="right-pane__tab-delta">
                  <span className="diff-stat-add">+{totalAdditions}</span>
                  <span className="diff-stat-del">-{totalDeletions}</span>
                </span>
              )}
            </button>

            <button
              type="button"
              role="tab"
              aria-selected={activeTab === "terminal"}
              className={
                activeTab === "terminal"
                  ? "right-pane__tab right-pane__tab--active"
                  : "right-pane__tab"
              }
              onClick={() => onChangeTab("terminal")}
            >
              {aliveSessions > 0 ? (
                <span className="cg-spinner cg-spinner--xs" aria-hidden="true" />
              ) : (
                <Terminal size={13} strokeWidth={1.85} aria-hidden="true" />
              )}
              <span className="diff-tab__label">Terminal</span>
              {sessions.length > 0 && (
                <span className="right-pane__tab-badge">{sessions.length}</span>
              )}
            </button>
          </div>

          <div className="right-pane__actions">
            {activeTab === "diff" ? (
              <>
                <button
                  type="button"
                  className={
                    viewMode === "split"
                      ? "icon-btn icon-btn--xs icon-btn--active"
                      : "icon-btn icon-btn--xs"
                  }
                  onClick={toggleViewMode}
                  aria-pressed={viewMode === "split"}
                  title={
                    viewMode === "split"
                      ? "Alternar para visão unificada"
                      : "Alternar para visão lado a lado"
                  }
                  aria-label="Alternar modo de visualização do diff"
                >
                  {viewMode === "split" ? (
                    <Rows2 size={13} strokeWidth={1.8} />
                  ) : (
                    <Columns2 size={13} strokeWidth={1.8} />
                  )}
                </button>
                <button
                  type="button"
                  className="icon-btn icon-btn--xs"
                  disabled={!activeFile}
                  onClick={() => void handleCopyDiff()}
                  title="Copiar diff do arquivo"
                  aria-label="Copiar diff do arquivo"
                >
                  {copied ? (
                    <Check size={13} strokeWidth={2.2} className="ok-ink" />
                  ) : (
                    <Copy size={13} strokeWidth={1.75} />
                  )}
                </button>
                <button
                  type="button"
                  className="icon-btn icon-btn--xs"
                  onClick={onRefresh}
                  disabled={loading}
                  title="Atualizar alterações"
                  aria-label="Atualizar alterações"
                >
                  <RefreshCw
                    size={13}
                    strokeWidth={1.8}
                    className={loading ? "spin-icon" : undefined}
                  />
                </button>
              </>
            ) : (
              finishedSessionCount > 0 && (
                <button
                  type="button"
                  className="icon-btn icon-btn--xs"
                  onClick={onClearFinishedSessions}
                  disabled={busy}
                  title="Limpar comandos encerrados"
                  aria-label="Limpar comandos encerrados"
                >
                  <Trash2 size={13} strokeWidth={1.8} />
                </button>
              )
            )}
            <button
              type="button"
              className="icon-btn icon-btn--xs"
              onClick={onClose}
              title="Recolher painel direito"
              aria-label="Recolher painel direito"
            >
              <X size={14} strokeWidth={1.8} />
            </button>
          </div>
        </div>

        {activeTab === "diff" ? (
          <div key="diff" className="cg-tab-panel">
            {files.length === 0 ? (
              <div className="diff-empty">
                <div className="diff-empty__icon" aria-hidden="true">
                  <FileDiff size={18} strokeWidth={1.6} />
                </div>
                <p className="diff-empty__title">Nenhuma alteração registrada</p>
                <p className="diff-empty__sub">
                  As modificações aplicadas em{" "}
                  {workspaceName || "seu projeto"} serão exibidas aqui para revisão.
                </p>
              </div>
            ) : (
              <>
                <div className="diff-files-section">
                  <button
                    type="button"
                    className="diff-files-section__toggle"
                    aria-expanded={filesListOpen}
                    onClick={() => setFilesListOpen((prev) => !prev)}
                  >
                    <ChevronDown
                      size={13}
                      strokeWidth={1.9}
                      className={
                        filesListOpen
                          ? "agy-disclosure__chev agy-disclosure__chev--open"
                          : "agy-disclosure__chev"
                      }
                      aria-hidden="true"
                    />
                    <span>
                      {files.length}{" "}
                      {files.length === 1 ? "arquivo modificado" : "arquivos modificados"}
                    </span>
                  </button>

                  <div
                    className={filesListOpen ? "cg-collapse cg-collapse--open" : "cg-collapse"}
                    aria-hidden={!filesListOpen}
                  >
                    <div className="cg-collapse__inner">
                      <div
                        className="diff-file-list"
                        role="listbox"
                        aria-label="Arquivos modificados"
                      >
                        {files.map((file) => {
                          const { fileName, dirName } = splitPathParts(file.path);
                          const selected = activeFile?.path === file.path;
                          const statusTitle = formatStatusTitle(file.status);
                          return (
                            <button
                              key={file.path}
                              type="button"
                              role="option"
                              aria-selected={selected}
                              className={
                                selected
                                  ? "diff-file-item diff-file-item--active"
                                  : "diff-file-item"
                              }
                              onClick={() => setSelectedPath(file.path)}
                              title={`${file.path} · ${statusTitle}`}
                            >
                              <FileGlyph kind="file" path={file.path} />
                              <span className="diff-file-item__names">
                                <span className="diff-file-item__name">{fileName}</span>
                                {dirName && (
                                  <span className="diff-file-item__dir">{dirName}</span>
                                )}
                              </span>
                              <span className="diff-file-item__counts">
                                {file.additions > 0 && (
                                  <span className="diff-stat-add">+{file.additions}</span>
                                )}
                                {file.deletions > 0 && (
                                  <span className="diff-stat-del">-{file.deletions}</span>
                                )}
                              </span>
                            </button>
                          );
                        })}
                      </div>
                    </div>
                  </div>
                </div>

                {activeFile && (
                  <div className="diff-sidebar__viewer">
                    <div className="diff-viewer-header">
                      <span className="diff-viewer-header__file">
                        <FileGlyph kind="file" path={activeFile.path} />
                        <span
                          className="diff-viewer-header__path"
                          title={activeFile.path}
                        >
                          {activeFile.path}
                        </span>
                        <button
                          type="button"
                          className="icon-btn icon-btn--xs diff-copy-path-btn"
                          onClick={() => void handleCopyPath()}
                          title="Copiar caminho do arquivo"
                          aria-label="Copiar caminho do arquivo"
                        >
                          {copiedPath ? (
                            <Check size={11} strokeWidth={2.2} className="ok-ink" />
                          ) : (
                            <Copy size={11} strokeWidth={1.75} />
                          )}
                        </button>
                      </span>
                      <div className="diff-viewer-header__right">
                        {files.length > 1 && (
                          <div className="diff-file-stepper">
                            <button
                              type="button"
                              className="icon-btn icon-btn--xs"
                              onClick={() => stepFile(-1)}
                              title="Arquivo anterior"
                              aria-label="Arquivo anterior"
                            >
                              <ChevronLeft size={12} strokeWidth={1.9} />
                            </button>
                            <span className="diff-file-stepper__idx">
                              {activeIndex + 1}/{files.length}
                            </span>
                            <button
                              type="button"
                              className="icon-btn icon-btn--xs"
                              onClick={() => stepFile(1)}
                              title="Próximo arquivo"
                              aria-label="Próximo arquivo"
                            >
                              <ChevronRight size={12} strokeWidth={1.9} />
                            </button>
                          </div>
                        )}
                        <span className="tag">
                          {activeFile.source === "session" ? "Patch" : "Git"}
                        </span>
                      </div>
                    </div>
                    <div className="diff-viewer-scroll">
                      <DiffPreview
                        payload={{
                          kind: "diff",
                          diffText: activeFile.diff_text,
                          prettyJson: activeFile.diff_text,
                        }}
                        mode={viewMode}
                      />
                    </div>
                  </div>
                )}
              </>
            )}
          </div>
        ) : (
          <div key="terminal" className="cg-tab-panel right-terminal">
            {sessions.length === 0 ? (
              <div className="diff-empty">
                <div className="diff-empty__icon" aria-hidden="true">
                  <Terminal size={18} strokeWidth={1.6} />
                </div>
                <p className="diff-empty__title">Nenhum processo ativo</p>
                <p className="diff-empty__sub">
                  Comandos em execução e sessões recentes do terminal ficarão
                  disponíveis aqui.
                </p>
              </div>
            ) : (
              <>
                <div className="right-terminal__sessions" role="tablist" aria-label="Comandos no terminal">
                  {sessions.map((s) => {
                    const selected = activeSession?.session_id === s.session_id;
                    return (
                      <div
                        key={s.session_id}
                        className={
                          selected
                            ? "terminal-proc-row terminal-proc-row--active"
                            : "terminal-proc-row"
                        }
                      >
                        <button
                          type="button"
                          role="tab"
                          aria-selected={selected}
                          className="terminal-proc-row__main"
                          onClick={() => setSelectedSessionId(s.session_id)}
                          title={`${s.workdir} — ${s.cmd}`}
                        >
                          {s.alive ? (
                            <span className="cg-spinner cg-spinner--xs" aria-hidden="true" />
                          ) : (
                            <Terminal size={12} strokeWidth={1.8} aria-hidden="true" />
                          )}
                          <span className="terminal-proc-row__cmd">{s.cmd}</span>
                          {!s.alive && s.exit_code !== null && (
                            <span
                              className={
                                s.exit_code === 0
                                  ? "terminal-proc-row__code"
                                  : "terminal-proc-row__code terminal-proc-row__code--err"
                              }
                            >
                              exit {s.exit_code}
                            </span>
                          )}
                        </button>
                        {s.alive && (
                          <button
                            type="button"
                            className="terminal-proc-row__stop"
                            disabled={busy}
                            onClick={(e) => {
                              e.stopPropagation();
                              onKillSession(s.session_id);
                            }}
                            title={`Encerrar comando #${s.session_id}`}
                            aria-label={`Encerrar comando ${s.cmd}`}
                          >
                            <StopCircle size={14} strokeWidth={1.85} />
                          </button>
                        )}
                      </div>
                    );
                  })}
                </div>

                {activeSession && (
                  <div className="right-terminal__console">
                    <div className="right-terminal__meta">
                      <span
                        className="right-terminal__workdir"
                        title={activeSession.workdir}
                      >
                        <Folder size={12} strokeWidth={1.8} aria-hidden="true" />
                        <span>{extractFolderName(activeSession.workdir)}</span>
                      </span>
                      <div className="right-terminal__meta-actions">
                        <button
                          type="button"
                          className="icon-btn icon-btn--xs"
                          onClick={() => void handleCopyCmd()}
                          title="Copiar comando"
                          aria-label="Copiar comando"
                        >
                          {copiedCmd ? (
                            <Check size={12} strokeWidth={2.2} className="ok-ink" />
                          ) : (
                            <Copy size={12} strokeWidth={1.75} />
                          )}
                        </button>
                        {activeSession.alive && (
                          <button
                            type="button"
                            className="pill-btn pill-btn--danger pill-btn--xs"
                            disabled={busy}
                            onClick={() => onKillSession(activeSession.session_id)}
                          >
                            <StopCircle size={12} strokeWidth={1.9} />
                            Encerrar
                          </button>
                        )}
                      </div>
                    </div>
                    <pre
                      ref={termOutputRef}
                      onScroll={handleTermScroll}
                      onWheel={(e) => {
                        if (e.deltaY < 0) termStickBottomRef.current = false;
                      }}
                      className="terminal-output terminal-output--sidebar"
                    >
                      {activeSession.output_tail || "(aguardando saída...)"}
                    </pre>
                  </div>
                )}
              </>
            )}
          </div>
        )}
      </div>
    </aside>
  );
}
