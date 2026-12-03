export type UiTheme = "dark" | "light" | "system";
export type UiFontFamily = "google-sans" | "inter" | "system" | "segoe" | "mono";
export type UiFontSize = 12 | 13 | 14 | 15 | 16;
export type UiAccentColor =
  | "blue"
  | "green"
  | "yellow"
  | "orange"
  | "pink"
  | "purple"
  | "neutral";

export interface AccentColorOption {
  value: UiAccentColor;
  label: string;
  swatch: string;
  dark: string;
  darkText: string;
  darkContrast: string;
  light: string;
  lightText: string;
  lightContrast: string;
}

export const ACCENT_COLOR_OPTIONS: AccentColorOption[] = [
  {
    value: "blue",
    label: "Azul",
    swatch: "#0285ff",
    dark: "#0285ff",
    darkText: "#66b5ff",
    darkContrast: "#ffffff",
    light: "#0169cc",
    lightText: "#0169cc",
    lightContrast: "#ffffff",
  },
  {
    value: "green",
    label: "Verde",
    swatch: "#04b84c",
    dark: "#04b84c",
    darkText: "#3ad277",
    darkContrast: "#ffffff",
    light: "#008635",
    lightText: "#008635",
    lightContrast: "#ffffff",
  },
  {
    value: "yellow",
    label: "Amarelo",
    swatch: "#eab308",
    dark: "#eab308",
    darkText: "#facc15",
    darkContrast: "#0d0d0d",
    light: "#ca8a04",
    lightText: "#a16207",
    lightContrast: "#ffffff",
  },
  {
    value: "orange",
    label: "Laranja",
    swatch: "#fb6a22",
    dark: "#fb6a22",
    darkText: "#ff8c52",
    darkContrast: "#ffffff",
    light: "#e25507",
    lightText: "#c2410c",
    lightContrast: "#ffffff",
  },
  {
    value: "pink",
    label: "Rosa",
    swatch: "#f43f8e",
    dark: "#f43f8e",
    darkText: "#f472b6",
    darkContrast: "#ffffff",
    light: "#db2777",
    lightText: "#be185d",
    lightContrast: "#ffffff",
  },
  {
    value: "purple",
    label: "Roxo",
    swatch: "#924ff7",
    dark: "#924ff7",
    darkText: "#b68cff",
    darkContrast: "#ffffff",
    light: "#8046d9",
    lightText: "#6d28d9",
    lightContrast: "#ffffff",
  },
  {
    value: "neutral",
    label: "Monocromático",
    swatch: "#f3f3f3",
    dark: "#f3f3f3",
    darkText: "#f3f3f3",
    darkContrast: "#0d0d0d",
    light: "#181818",
    lightText: "#181818",
    lightContrast: "#ffffff",
  },
];

export const FONT_FAMILY_OPTIONS: Array<{
  value: UiFontFamily;
  label: string;
  stack: string;
}> = [
  {
    value: "google-sans",
    label: "Google Sans",
    stack:
      '"Google Sans", "Google Sans Text", ui-sans-serif, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif',
  },
  {
    value: "inter",
    label: "Inter",
    stack:
      '"Inter", ui-sans-serif, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif',
  },
  {
    value: "system",
    label: "Sistema",
    stack:
      'ui-sans-serif, -apple-system, BlinkMacSystemFont, "Segoe UI", "Noto Sans", sans-serif',
  },
  {
    value: "segoe",
    label: "Segoe UI",
    stack: '"Segoe UI Variable Text", "Segoe UI", Tahoma, sans-serif',
  },
  {
    value: "mono",
    label: "JetBrains Mono",
    stack:
      '"JetBrains Mono", "Cascadia Code", ui-monospace, Consolas, monospace',
  },
];

export const FONT_SIZE_OPTIONS: UiFontSize[] = [12, 13, 14, 15, 16];

export const SIDEBAR_WIDTH_DEFAULT = 260;
export const SIDEBAR_WIDTH_MIN = 200;
export const SIDEBAR_WIDTH_MAX = 520;
export const DIFF_WIDTH_DEFAULT = 400;
export const DIFF_WIDTH_MIN = 280;
export const DIFF_WIDTH_MAX = 820;

export function clampSidebarWidth(value: unknown): number {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    return SIDEBAR_WIDTH_DEFAULT;
  }
  return Math.round(
    Math.min(SIDEBAR_WIDTH_MAX, Math.max(SIDEBAR_WIDTH_MIN, value)),
  );
}

export function clampDiffSidebarWidth(value: unknown): number {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    return DIFF_WIDTH_DEFAULT;
  }
  return Math.round(
    Math.min(DIFF_WIDTH_MAX, Math.max(DIFF_WIDTH_MIN, value)),
  );
}

export interface UiSettings {
  theme: UiTheme;
  fontFamily: UiFontFamily;
  fontSize: UiFontSize;
  accentColor: UiAccentColor;
  compactTimeline: boolean;
  autoOpenTerminal: boolean;
  autoOpenDiffOnEdit: boolean;
  groupReadSteps: boolean;
  sidebarWidth: number;
  diffSidebarWidth: number;
}

const STORAGE_KEY = "chatgpt-code.ui-settings.v1";

export const DEFAULT_UI_SETTINGS: UiSettings = {
  theme: "dark",
  fontFamily: "google-sans",
  fontSize: 14,
  accentColor: "blue",
  compactTimeline: false,
  autoOpenTerminal: true,
  autoOpenDiffOnEdit: false,
  groupReadSteps: true,
  sidebarWidth: SIDEBAR_WIDTH_DEFAULT,
  diffSidebarWidth: DIFF_WIDTH_DEFAULT,
};

export function loadUiSettings(): UiSettings {
  if (typeof window === "undefined") {
    return DEFAULT_UI_SETTINGS;
  }
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return DEFAULT_UI_SETTINGS;
    const parsed = JSON.parse(raw) as Partial<UiSettings>;
    const theme: UiTheme =
      parsed.theme === "light" ||
      parsed.theme === "dark" ||
      parsed.theme === "system"
        ? parsed.theme
        : DEFAULT_UI_SETTINGS.theme;
    const fontFamily: UiFontFamily = FONT_FAMILY_OPTIONS.some(
      (f) => f.value === parsed.fontFamily,
    )
      ? (parsed.fontFamily as UiFontFamily)
      : DEFAULT_UI_SETTINGS.fontFamily;
    const fontSize: UiFontSize = FONT_SIZE_OPTIONS.includes(
      parsed.fontSize as UiFontSize,
    )
      ? (parsed.fontSize as UiFontSize)
      : DEFAULT_UI_SETTINGS.fontSize;
    const accentColor: UiAccentColor = ACCENT_COLOR_OPTIONS.some(
      (a) => a.value === parsed.accentColor,
    )
      ? (parsed.accentColor as UiAccentColor)
      : DEFAULT_UI_SETTINGS.accentColor;
    return {
      theme,
      fontFamily,
      fontSize,
      accentColor,
      compactTimeline:
        typeof parsed.compactTimeline === "boolean"
          ? parsed.compactTimeline
          : DEFAULT_UI_SETTINGS.compactTimeline,
      autoOpenTerminal:
        typeof parsed.autoOpenTerminal === "boolean"
          ? parsed.autoOpenTerminal
          : DEFAULT_UI_SETTINGS.autoOpenTerminal,
      autoOpenDiffOnEdit:
        typeof parsed.autoOpenDiffOnEdit === "boolean"
          ? parsed.autoOpenDiffOnEdit
          : DEFAULT_UI_SETTINGS.autoOpenDiffOnEdit,
      groupReadSteps:
        typeof parsed.groupReadSteps === "boolean"
          ? parsed.groupReadSteps
          : DEFAULT_UI_SETTINGS.groupReadSteps,
      sidebarWidth: clampSidebarWidth(parsed.sidebarWidth),
      diffSidebarWidth: clampDiffSidebarWidth(parsed.diffSidebarWidth),
    };
  } catch {
    return DEFAULT_UI_SETTINGS;
  }
}

export function saveUiSettings(settings: UiSettings): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(settings));
  } catch {
    // Ignore storage quota / restricted storage errors.
  }
}

export function resolveEffectiveTheme(theme: UiTheme): "dark" | "light" {
  if (theme === "system" && typeof window !== "undefined") {
    return window.matchMedia("(prefers-color-scheme: light)").matches
      ? "light"
      : "dark";
  }
  return theme === "light" ? "light" : "dark";
}

export function applyUiSettingsToDom(settings: UiSettings): void {
  if (typeof document === "undefined") return;
  const root = document.documentElement;
  const effectiveTheme = resolveEffectiveTheme(settings.theme);
  const fontChoice =
    FONT_FAMILY_OPTIONS.find((f) => f.value === settings.fontFamily) ??
    FONT_FAMILY_OPTIONS[0];
  const accentChoice =
    ACCENT_COLOR_OPTIONS.find((a) => a.value === settings.accentColor) ??
    ACCENT_COLOR_OPTIONS[0];
  const isLight = effectiveTheme === "light";
  const accentBg = isLight ? accentChoice.light : accentChoice.dark;
  const accentText = isLight ? accentChoice.lightText : accentChoice.darkText;
  const accentContrast = isLight
    ? accentChoice.lightContrast
    : accentChoice.darkContrast;

  root.dataset.theme = effectiveTheme;
  root.dataset.compact = settings.compactTimeline ? "true" : "false";
  root.dataset.font = settings.fontFamily;
  root.dataset.fontSize = String(settings.fontSize);
  root.dataset.accent = settings.accentColor;
  root.style.setProperty("--font-sans", fontChoice.stack);
  root.style.setProperty("--ui-font-size", `${settings.fontSize}px`);
  root.style.setProperty("--ui-font-delta", `${settings.fontSize - 14}px`);
  root.style.setProperty("--color-accent", accentBg);
  root.style.setProperty("--color-accent-text", accentText);
  root.style.setProperty("--color-accent-contrast", accentContrast);
  root.style.setProperty(
    "--color-accent-soft",
    `color-mix(in srgb, ${accentBg} 14%, transparent)`,
  );
  root.style.setProperty(
    "--color-accent-border",
    `color-mix(in srgb, ${accentBg} 36%, transparent)`,
  );
  root.style.setProperty("--color-ring", accentBg);
  root.style.setProperty("--switch-on-bg", accentBg);
  root.style.setProperty("--switch-on-thumb-bg", accentContrast);
}
