import { useEffect, useId, useRef } from "react";
import { AlertTriangle, X } from "lucide-react";
import { useAnimatedPresence } from "../lib/useAnimatedPresence";

interface ConfirmDialogProps {
  open: boolean;
  title: string;
  description: string;
  confirmLabel?: string;
  cancelLabel?: string;
  danger?: boolean;
  busy?: boolean;
  onCancel: () => void;
  onConfirm: () => void;
}

export function ConfirmDialog({
  open,
  title,
  description,
  confirmLabel = "Confirmar",
  cancelLabel = "Cancelar",
  danger = true,
  busy = false,
  onCancel,
  onConfirm,
}: ConfirmDialogProps) {
  const { mounted, closing } = useAnimatedPresence(open, 200);
  const titleId = useId();
  const descId = useId();
  const cancelBtnRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!open) return;
    cancelBtnRef.current?.focus();
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        onCancel();
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [open, onCancel]);

  if (!mounted) return null;

  return (
    <div
      className="sheet-backdrop"
      data-closing={closing ? "true" : undefined}
      role="presentation"
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) {
          onCancel();
        }
      }}
    >
      <section
        className="sheet-panel confirm-dialog"
        data-closing={closing ? "true" : undefined}
        role="alertdialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={descId}
      >
        <div className="confirm-dialog__head">
          <div className="confirm-dialog__title-wrap">
            {danger && (
              <span className="confirm-dialog__icon" aria-hidden="true">
                <AlertTriangle size={16} strokeWidth={1.85} />
              </span>
            )}
            <h2 id={titleId} className="confirm-dialog__title">
              {title}
            </h2>
          </div>
          <button
            type="button"
            className="icon-btn icon-btn--xs"
            onClick={onCancel}
            disabled={busy}
            aria-label="Fechar confirmação"
          >
            <X size={15} strokeWidth={1.8} />
          </button>
        </div>

        <p id={descId} className="confirm-dialog__desc">
          {description}
        </p>

        <div className="confirm-dialog__actions">
          <button
            ref={cancelBtnRef}
            type="button"
            className="pill-btn"
            onClick={onCancel}
            disabled={busy}
          >
            {cancelLabel}
          </button>
          <button
            type="button"
            className={danger ? "pill-btn pill-btn--danger" : "pill-btn pill-btn--primary"}
            onClick={onConfirm}
            disabled={busy}
          >
            {confirmLabel}
          </button>
        </div>
      </section>
    </div>
  );
}
