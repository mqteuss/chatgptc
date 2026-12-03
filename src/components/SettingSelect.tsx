import { useEffect, useId, useRef, useState } from "react";
import { Check, ChevronDown } from "lucide-react";
import { useAnimatedPresence } from "../lib/useAnimatedPresence";

export interface SettingSelectOption<T extends string | number> {
  value: T;
  label: string;
  fontFamily?: string;
  swatchColor?: string;
}

interface SettingSelectProps<T extends string | number> {
  id?: string;
  ariaLabel: string;
  value: T;
  options: Array<SettingSelectOption<T>>;
  disabled?: boolean;
  onChange: (value: T) => void;
}

export function SettingSelect<T extends string | number>({
  id,
  ariaLabel,
  value,
  options,
  disabled = false,
  onChange,
}: SettingSelectProps<T>) {
  const [open, setOpen] = useState(false);
  const { mounted, closing } = useAnimatedPresence(open, 150);
  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const listId = useId();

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
        event.preventDefault();
        event.stopPropagation();
        setOpen(false);
        triggerRef.current?.focus();
      }
    };
    window.addEventListener("pointerdown", handlePointerDown);
    window.addEventListener("keydown", handleKeyDown, true);
    return () => {
      window.removeEventListener("pointerdown", handlePointerDown);
      window.removeEventListener("keydown", handleKeyDown, true);
    };
  }, [open]);

  const current = options.find((o) => o.value === value) ?? options[0];

  return (
    <div className="setting-select-anchor" ref={rootRef}>
      <button
        id={id}
        ref={triggerRef}
        type="button"
        className={open ? "setting-select-btn setting-select-btn--open" : "setting-select-btn"}
        aria-label={ariaLabel}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={listId}
        disabled={disabled}
        onClick={() => setOpen((prev) => !prev)}
      >
        <span
          className="setting-select-btn__label"
          style={current?.fontFamily ? { fontFamily: current.fontFamily } : undefined}
        >
          {current?.swatchColor && (
            <span
              className="setting-select-swatch"
              style={{ background: current.swatchColor }}
              aria-hidden="true"
            />
          )}
          {current?.label ?? String(value)}
        </span>
        <ChevronDown
          size={13}
          strokeWidth={1.85}
          className={open ? "chevron-rot chevron-rot--open" : "chevron-rot"}
          aria-hidden="true"
        />
      </button>

      {mounted && (
        <div
          id={listId}
          role="listbox"
          aria-label={ariaLabel}
          className="setting-select-menu"
          data-closing={closing ? "true" : undefined}
        >
          {options.map((opt) => {
            const selected = opt.value === value;
            return (
              <button
                key={String(opt.value)}
                type="button"
                role="option"
                aria-selected={selected}
                className={
                  selected
                    ? "setting-select-option setting-select-option--selected"
                    : "setting-select-option"
                }
                onClick={() => {
                  onChange(opt.value);
                  setOpen(false);
                }}
              >
                <span
                  className="setting-select-option__label"
                  style={opt.fontFamily ? { fontFamily: opt.fontFamily } : undefined}
                >
                  {opt.swatchColor && (
                    <span
                      className="setting-select-swatch"
                      style={{ background: opt.swatchColor }}
                      aria-hidden="true"
                    />
                  )}
                  {opt.label}
                </span>
                <span className="mode-option__check" aria-hidden="true">
                  {selected ? <Check size={13} strokeWidth={2.1} /> : null}
                </span>
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}
