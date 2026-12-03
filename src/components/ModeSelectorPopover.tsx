import { useEffect, useId, useRef, useState } from "react";
import {
  Check,
  ChevronUp,
  Eye,
  Lock,
  Shield,
  ShieldAlert,
} from "lucide-react";
import { useAnimatedPresence } from "../lib/useAnimatedPresence";
import type { ApprovalMode } from "../types";

interface ModeSelectorPopoverProps {
  mode: ApprovalMode;
  busy: boolean;
  onSelectMode: (mode: ApprovalMode) => void;
}

interface ModeOption {
  mode: ApprovalMode;
  label: string;
  description: string;
  isDefault?: boolean;
}

const MODE_OPTIONS: ModeOption[] = [
  {
    mode: "request_review",
    label: "Solicitar revisão",
    description: "Pede confirmação em toda ação.",
  },
  {
    mode: "default",
    label: "Padrão",
    description: "Confirma escrita, terminal e tela.",
    isDefault: true,
  },
  {
    mode: "auto",
    label: "Automático",
    description: "Edita workspace; confirma críticos.",
  },
  {
    mode: "turbo",
    label: "Turbo",
    description: "Executa direto sem confirmação.",
  },
];

function ModeIcon({ mode }: { mode: ApprovalMode }) {
  switch (mode) {
    case "request_review":
      return <Eye size={15} strokeWidth={1.7} aria-hidden="true" />;
    case "default":
      return <Lock size={15} strokeWidth={1.7} aria-hidden="true" />;
    case "auto":
      return <Shield size={15} strokeWidth={1.7} aria-hidden="true" />;
    case "turbo":
      return <ShieldAlert size={15} strokeWidth={1.7} aria-hidden="true" />;
  }
}

export function ModeSelectorPopover({
  mode,
  busy,
  onSelectMode,
}: ModeSelectorPopoverProps) {
  const [open, setOpen] = useState(false);
  const { mounted, closing } = useAnimatedPresence(open, 150);
  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const optionRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const [highlight, setHighlight] = useState<{
    top: number;
    height: number;
    visible: boolean;
  }>({ top: 0, height: 0, visible: false });
  const [infoOpen, setInfoOpen] = useState(false);
  const menuId = useId();

  const current =
    MODE_OPTIONS.find((opt) => opt.mode === mode) ?? MODE_OPTIONS[1];

  const moveHighlightTo = (index: number) => {
    const el = optionRefs.current[index];
    if (!el) return;
    setHighlight({
      top: el.offsetTop,
      height: el.offsetHeight,
      visible: true,
    });
  };

  useEffect(() => {
    if (!open) {
      setHighlight((prev) => ({ ...prev, visible: false }));
      setInfoOpen(false);
      return;
    }
    const raf = window.requestAnimationFrame(() => {
      const idx = MODE_OPTIONS.findIndex((o) => o.mode === mode);
      const el = optionRefs.current[idx >= 0 ? idx : 1];
      if (el) {
        setHighlight({
          top: el.offsetTop,
          height: el.offsetHeight,
          visible: false,
        });
      }
    });
    return () => window.cancelAnimationFrame(raf);
  }, [open, mode]);

  useEffect(() => {
    if (!open) return;

    const handlePointerDown = (event: PointerEvent) => {
      if (
        rootRef.current &&
        event.target instanceof Node &&
        !rootRef.current.contains(event.target)
      ) {
        setOpen(false);
      }
    };

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setOpen(false);
        triggerRef.current?.focus();
      }
    };

    window.addEventListener("pointerdown", handlePointerDown);
    window.addEventListener("keydown", handleKeyDown);
    return () => {
      window.removeEventListener("pointerdown", handlePointerDown);
      window.removeEventListener("keydown", handleKeyDown);
    };
  }, [open]);

  const choose = (nextMode: ApprovalMode) => {
    setOpen(false);
    if (nextMode !== mode) {
      onSelectMode(nextMode);
    }
    triggerRef.current?.focus();
  };

  return (
    <div className="mode-popover-anchor" ref={rootRef}>
      <button
        ref={triggerRef}
        type="button"
        className={mode === "turbo" ? "dock-pill dock-pill--warn" : "dock-pill"}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={menuId}
        disabled={busy}
        onClick={() => setOpen((prev) => !prev)}
      >
        <ModeIcon mode={mode} />
        <span className="dock-pill__label">{current.label}</span>
        <ChevronUp
          size={14}
          strokeWidth={1.7}
          className={open ? "chevron-rot chevron-rot--open" : "chevron-rot"}
          aria-hidden="true"
        />
      </button>

      {mounted && (
        <div
          id={menuId}
          role="menu"
          aria-label="Modo de execução"
          data-closing={closing ? "true" : undefined}
          className="mode-popover"
        >
          <div
            className="mode-popover__list"
            onMouseLeave={() => {
              setHighlight((prev) => ({ ...prev, visible: false }));
              setInfoOpen(false);
            }}
          >
            <div
              className="mode-popover__highlight"
              aria-hidden="true"
              style={{
                transform: `translateY(${highlight.top}px)`,
                height: `${highlight.height}px`,
                opacity: highlight.visible ? 1 : 0,
              }}
            />
            {MODE_OPTIONS.map((option, idx) => {
              const selected = option.mode === mode;
              return (
                <button
                  key={option.mode}
                  ref={(el) => {
                    optionRefs.current[idx] = el;
                  }}
                  type="button"
                  role="menuitemradio"
                  aria-checked={selected}
                  className={
                    selected
                      ? "mode-option mode-option--selected"
                      : "mode-option"
                  }
                  onMouseEnter={() => moveHighlightTo(idx)}
                  onFocus={() => moveHighlightTo(idx)}
                  onClick={() => choose(option.mode)}
                >
                  <span className="mode-option__icon">
                    <ModeIcon mode={option.mode} />
                  </span>
                  <span className="mode-option__body">
                    <span className="mode-option__title-row">
                      <span className="mode-option__title">{option.label}</span>
                      {option.isDefault && (
                        <span
                          className="mode-info-anchor"
                          onMouseEnter={() => setInfoOpen(true)}
                          onMouseLeave={() => setInfoOpen(false)}
                          onClick={(e) => {
                            e.stopPropagation();
                            setInfoOpen((prev) => !prev);
                          }}
                        >
                          <span
                            className="mode-info-badge"
                            aria-label="Por que este modo é o padrão?"
                          >
                            !
                          </span>
                          {infoOpen && (
                            <span className="mode-info-tooltip" role="tooltip">
                              Modo padrão recomendado: permite leitura livre do
                              projeto, mantendo confirmação manual para edições,
                              terminal e tela.
                            </span>
                          )}
                        </span>
                      )}
                    </span>
                    <span className="mode-option__desc">
                      {option.description}
                    </span>
                  </span>
                  <span className="mode-option__check" aria-hidden="true">
                    {selected && <Check size={15} strokeWidth={2} />}
                  </span>
                </button>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}
