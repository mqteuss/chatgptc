/**
 * Width-adaptive press compression scale matching chatgpt-visual-style:
 * wider elements compress less so wide controls never feel rubbery.
 */
export function computePressScale(widthPx: number): string {
  if (widthPx <= 80) return "0.96";
  if (widthPx <= 150) return "0.97";
  if (widthPx <= 220) return "0.98";
  if (widthPx <= 600) return "0.985";
  return "0.995";
}

const PRESSABLE_SELECTOR = [
  "button",
  '[role="button"]',
  ".pill-btn",
  ".icon-btn",
  ".dock-pill",
  ".agy-disclosure",
  ".agy-step__row",
  ".agy-files-card__row",
  ".diff-file-item",
  ".ws-tree-turn__btn",
  ".window-menu-item",
  ".mode-option",
].join(", ");

/**
 * Installs a single delegated pointerdown listener that assigns `--scale`
 * dynamically on pressed controls proportional to their rendered width.
 */
export function installPressScaleListener(): () => void {
  const handlePointerDown = (event: PointerEvent) => {
    if (event.button > 0) return;
    const target =
      event.target instanceof Element
        ? event.target.closest<HTMLElement>(PRESSABLE_SELECTOR)
        : null;
    if (!target || target.matches(":disabled, [aria-disabled='true']")) return;
    const width = target.getBoundingClientRect().width;
    if (width > 0) {
      target.style.setProperty("--scale", computePressScale(width));
    }
  };

  window.addEventListener("pointerdown", handlePointerDown, {
    capture: true,
    passive: true,
  });
  return () => {
    window.removeEventListener("pointerdown", handlePointerDown, {
      capture: true,
    });
  };
}
