import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";

export interface SegmentedOption<T extends string> {
  value: T;
  label: ReactNode;
  title?: string;
  disabled?: boolean;
}

interface SegmentedControlProps<T extends string> {
  ariaLabel: string;
  value: T;
  options: ReadonlyArray<SegmentedOption<T>>;
  onChange: (value: T) => void;
  size?: "md" | "sm";
  pill?: boolean;
  columns?: "equal" | "three-auto";
  className?: string;
}

interface ThumbRect {
  left: number;
  width: number;
  animated: boolean;
}

export function SegmentedControl<T extends string>({
  ariaLabel,
  value,
  options,
  onChange,
  size = "md",
  pill = true,
  columns = "equal",
  className,
}: SegmentedControlProps<T>) {
  const trackRef = useRef<HTMLDivElement>(null);
  const itemRefs = useRef<Map<T, HTMLButtonElement>>(new Map());
  const readyForAnimationRef = useRef(false);
  const [thumb, setThumb] = useState<ThumbRect | null>(null);

  const measureThumb = useCallback(
    (allowAnimate: boolean) => {
      const btn = itemRefs.current.get(value);
      if (!btn || btn.offsetWidth === 0) return;
      const nextLeft = btn.offsetLeft;
      const nextWidth = btn.offsetWidth;
      setThumb((prev) => {
        if (
          prev &&
          prev.left === nextLeft &&
          prev.width === nextWidth &&
          prev.animated === allowAnimate
        ) {
          return prev;
        }
        return { left: nextLeft, width: nextWidth, animated: allowAnimate };
      });
    },
    [value],
  );

  // Two-frame mount guard from chatgpt-visual-style prevents initial slide from x = 0.
  useLayoutEffect(() => {
    measureThumb(readyForAnimationRef.current);
    if (!readyForAnimationRef.current) {
      let raf2 = 0;
      const raf1 = requestAnimationFrame(() => {
        raf2 = requestAnimationFrame(() => {
          readyForAnimationRef.current = true;
          measureThumb(true);
        });
      });
      return () => {
        cancelAnimationFrame(raf1);
        if (raf2) cancelAnimationFrame(raf2);
      };
    }
  }, [value, measureThumb, options.length, pill]);

  useEffect(() => {
    const track = trackRef.current;
    if (!track || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => {
      measureThumb(readyForAnimationRef.current);
    });
    ro.observe(track);
    return () => ro.disconnect();
  }, [measureThumb]);

  const trackClasses = [
    "segmented-track",
    columns === "three-auto"
      ? "segmented-track--three"
      : options.length === 3
        ? "segmented-track--three-equal"
        : options.length === 4
          ? "segmented-track--four"
          : "",
    size === "sm" ? "segmented-track--sm" : "",
    !pill ? "segmented-track--rect" : "",
    className ?? "",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <div
      ref={trackRef}
      className={trackClasses}
      role="tablist"
      aria-label={ariaLabel}
    >
      {thumb && (
        <span
          aria-hidden="true"
          className={
            thumb.animated
              ? "segmented-thumb segmented-thumb--animated"
              : "segmented-thumb"
          }
          style={{
            width: `${Math.floor(thumb.width)}px`,
            transform: `translate3d(${thumb.left}px, 0, 0)`,
          }}
        />
      )}

      {options.map((opt) => {
        const selected = opt.value === value;
        return (
          <button
            key={opt.value}
            ref={(el) => {
              if (el) itemRefs.current.set(opt.value, el);
              else itemRefs.current.delete(opt.value);
            }}
            type="button"
            role="tab"
            aria-selected={selected}
            className="segmented-item"
            disabled={opt.disabled}
            title={opt.title}
            onClick={() => onChange(opt.value)}
          >
            {opt.label}
          </button>
        );
      })}
    </div>
  );
}
