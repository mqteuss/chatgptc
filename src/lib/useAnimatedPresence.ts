import { useEffect, useState } from "react";

export interface AnimatedPresenceState {
  mounted: boolean;
  closing: boolean;
}

function prefersReducedMotion(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

/**
 * Delays unmounting briefly while `closing` is true so popovers and modal
 * sheets can finish their calm exit animation (`--cubic-exit`).
 */
export function useAnimatedPresence(
  open: boolean,
  exitDurationMs = 200,
): AnimatedPresenceState {
  const [mounted, setMounted] = useState(open);

  useEffect(() => {
    if (open) {
      setMounted(true);
      return;
    }

    if (!mounted) return;

    if (prefersReducedMotion() || exitDurationMs <= 0) {
      setMounted(false);
      return;
    }

    const timer = window.setTimeout(() => {
      setMounted(false);
    }, exitDurationMs);

    return () => window.clearTimeout(timer);
  }, [open, mounted, exitDurationMs]);

  const effectiveMounted = open || mounted;
  const effectiveClosing =
    !open && mounted && exitDurationMs > 0 && !prefersReducedMotion();

  return { mounted: effectiveMounted, closing: effectiveClosing };
}

export interface KeyedAnimatedPresenceState<T> {
  renderedKey: T | null;
  closing: boolean;
}

/**
 * Keeps a keyed popover/menu mounted briefly while transitioning to `null`
 * so closing exit animations play cleanly without losing anchor placement.
 */
export function useKeyedAnimatedPresence<T>(
  activeKey: T | null,
  exitDurationMs = 150,
): KeyedAnimatedPresenceState<T> {
  const [renderedKey, setRenderedKey] = useState<T | null>(activeKey);

  useEffect(() => {
    if (activeKey !== null) {
      setRenderedKey(activeKey);
      return;
    }

    if (renderedKey === null) return;

    if (prefersReducedMotion() || exitDurationMs <= 0) {
      setRenderedKey(null);
      return;
    }

    const timer = window.setTimeout(() => {
      setRenderedKey(null);
    }, exitDurationMs);

    return () => window.clearTimeout(timer);
  }, [activeKey, renderedKey, exitDurationMs]);

  const effectiveKey = activeKey ?? renderedKey;
  const effectiveClosing =
    activeKey === null &&
    renderedKey !== null &&
    exitDurationMs > 0 &&
    !prefersReducedMotion();

  return { renderedKey: effectiveKey, closing: effectiveClosing };
}
