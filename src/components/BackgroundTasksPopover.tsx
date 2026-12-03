import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
} from "react";
import { createPortal } from "react-dom";
import { ChevronRight, ChevronUp, StopCircle, Terminal } from "lucide-react";
import { useAnimatedPresence } from "../lib/useAnimatedPresence";
import type { PtySessionInfo } from "../types";

interface BackgroundTasksPopoverProps {
  sessions: PtySessionInfo[];
  busy: boolean;
  onSelectSession?: (sessionId: number) => void;
  onKillSession?: (sessionId: number) => void;
}

interface PopoverCoords {
  left: number;
  bottom?: number;
  top?: number;
  origin: "bottom left" | "top left";
}

export function BackgroundTasksPopover({
  sessions,
  busy,
  onSelectSession,
  onKillSession,
}: BackgroundTasksPopoverProps) {
  const aliveSessions = sessions.filter((s) => s.alive);
  const [open, setOpen] = useState(false);
  const { mounted, closing } = useAnimatedPresence(
    open && aliveSessions.length > 0,
    150,
  );
  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const popoverRef = useRef<HTMLDivElement>(null);
  const [coords, setCoords] = useState<PopoverCoords | null>(null);
  const popoverId = useId();

  const updatePosition = useCallback(() => {
    const trigger = triggerRef.current;
    if (!trigger) return;
    const rect = trigger.getBoundingClientRect();
    const popoverWidth = Math.min(380, window.innerWidth - 24);
    const left = Math.max(
      12,
      Math.min(rect.left, window.innerWidth - popoverWidth - 12),
    );
    const spaceAbove = rect.top;
    const spaceBelow = window.innerHeight - rect.bottom;
    if (spaceAbove >= 160 || spaceAbove >= spaceBelow) {
      setCoords({
        left,
        bottom: Math.max(12, window.innerHeight - rect.top + 8),
        origin: "bottom left",
      });
    } else {
      setCoords({
        left,
        top: Math.max(12, rect.bottom + 8),
        origin: "top left",
      });
    }
  }, []);

  useEffect(() => {
    if (aliveSessions.length === 0 && open) {
      setOpen(false);
    }
  }, [aliveSessions.length, open]);

  useLayoutEffect(() => {
    if (!mounted) return;
    updatePosition();
  }, [mounted, aliveSessions.length, updatePosition]);

  useEffect(() => {
    if (!open) return;
    const handlePointerDown = (event: PointerEvent) => {
      const target = event.target;
      if (!(target instanceof Node)) return;
      if (
        rootRef.current?.contains(target) ||
        popoverRef.current?.contains(target)
      ) {
        return;
      }
      setOpen(false);
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setOpen(false);
        triggerRef.current?.focus();
      }
    };
    const handleRelayout = () => updatePosition();
    window.addEventListener("pointerdown", handlePointerDown);
    window.addEventListener("keydown", handleKeyDown);
    window.addEventListener("scroll", handleRelayout, true);
    window.addEventListener("resize", handleRelayout);
    return () => {
      window.removeEventListener("pointerdown", handlePointerDown);
      window.removeEventListener("keydown", handleKeyDown);
      window.removeEventListener("scroll", handleRelayout, true);
      window.removeEventListener("resize", handleRelayout);
    };
  }, [open, updatePosition]);

  if (aliveSessions.length === 0 && !mounted) {
    return null;
  }

  const label = `${aliveSessions.length} ${
    aliveSessions.length === 1
      ? "sessão ativa no terminal"
      : "sessões ativas no terminal"
  }...`;

  const popoverStyle: CSSProperties | undefined = coords
    ? {
        position: "fixed",
        left: `${coords.left}px`,
        bottom: coords.bottom !== undefined ? `${coords.bottom}px` : undefined,
        top: coords.top !== undefined ? `${coords.top}px` : undefined,
        right: "auto",
        transformOrigin: coords.origin,
      }
    : undefined;

  const popoverNode =
    mounted && coords ? (
      <div
        ref={popoverRef}
        id={popoverId}
        role="region"
        aria-label="Sessões ativas no terminal"
        className="bg-tasks-popover bg-tasks-popover--floating"
        style={popoverStyle}
        data-closing={closing ? "true" : undefined}
      >
        <div className="bg-tasks-popover__header">Sessões ativas no terminal</div>
        <div className="bg-tasks-popover__list">
          {aliveSessions.map((session) => (
            <div key={session.session_id} className="bg-task-row">
              <button
                type="button"
                className="bg-task-row__main"
                onClick={() => {
                  setOpen(false);
                  onSelectSession?.(session.session_id);
                }}
                title={session.cmd}
              >
                <span className="bg-task-row__glyph" aria-hidden="true">
                  {aliveSessions.length > 1 ? (
                    <ChevronRight size={13} strokeWidth={1.85} />
                  ) : (
                    <Terminal size={13} strokeWidth={1.85} />
                  )}
                </span>
                <span className="bg-task-row__cmd">{session.cmd}</span>
              </button>
              <button
                type="button"
                className="bg-task-row__stop"
                disabled={busy}
                onClick={(event) => {
                  event.stopPropagation();
                  onKillSession?.(session.session_id);
                }}
                title={`Encerrar comando #${session.session_id}`}
                aria-label={`Encerrar comando ${session.cmd}`}
              >
                <StopCircle size={15} strokeWidth={1.8} />
              </button>
            </div>
          ))}
        </div>
      </div>
    ) : null;

  return (
    <div className="bg-tasks-anchor bg-tasks-anchor--inline" ref={rootRef}>
      {aliveSessions.length > 0 && (
        <button
          ref={triggerRef}
          type="button"
          className={
            open
              ? "agy-live-note agy-live-note--interactive agy-live-note--open"
              : "agy-live-note agy-live-note--interactive"
          }
          aria-haspopup="true"
          aria-expanded={open}
          aria-controls={popoverId}
          onClick={() => setOpen((prev) => !prev)}
          title="Ver ou encerrar sessões em execução no terminal"
        >
          <span
            role="status"
            aria-label="Em andamento"
            className="cg-spinner"
          />
          <span className="cg-shimmer-text">{label}</span>
          <ChevronUp
            size={13}
            strokeWidth={1.9}
            className={
              open
                ? "agy-live-note__chev agy-live-note__chev--open"
                : "agy-live-note__chev"
            }
            aria-hidden="true"
          />
        </button>
      )}
      {popoverNode && createPortal(popoverNode, document.body)}
    </div>
  );
}
