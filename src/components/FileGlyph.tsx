import {
  FileCode2,
  Folder,
  Globe,
  Image as ImageIcon,
  Monitor,
} from "lucide-react";
import { splitPathDisplay, type AgyStepLine } from "../lib/timelineUtils";

interface FileGlyphProps {
  kind?: AgyStepLine["glyphKind"];
  ext?: string;
  path?: string;
}

const IMAGE_EXTS = new Set([
  "png",
  "jpg",
  "jpeg",
  "webp",
  "gif",
  "ico",
  "bmp",
  "svg",
]);

const CODE_BADGES: Record<string, string> = {
  py: "PY",
  pyw: "PY",
  pyi: "PY",
  go: "GO",
  md: "MD",
  mdx: "MD",
  sql: "SQ",
  c: "C",
  h: "H",
  cpp: "C+",
  cc: "C+",
  hpp: "H+",
  cs: "C#",
  java: "JV",
  kt: "KT",
  rb: "RB",
  php: "PH",
  swift: "SW",
  vue: "VU",
  svelte: "SV",
};

/** Renders the shared file/language or action glyph across timeline cards and the diff sidebar. */
export function FileGlyph({ kind = "file", ext, path }: FileGlyphProps) {
  if (kind === "image") {
    return (
      <span className="agy-glyph agy-glyph--img" aria-hidden="true">
        <ImageIcon size={13} strokeWidth={1.8} />
      </span>
    );
  }
  if (kind === "dir") {
    return (
      <span className="agy-glyph agy-glyph--dir" aria-hidden="true">
        <Folder size={13} strokeWidth={1.8} />
      </span>
    );
  }
  if (kind === "web") {
    return (
      <span className="agy-glyph agy-glyph--web" aria-hidden="true">
        <Globe size={13} strokeWidth={1.75} />
      </span>
    );
  }
  if (kind === "desktop") {
    return (
      <span className="agy-glyph agy-glyph--desktop" aria-hidden="true">
        <Monitor size={13} strokeWidth={1.75} />
      </span>
    );
  }
  if (kind !== "file") {
    return null;
  }

  const resolvedExt = (
    ext ?? (path ? splitPathDisplay(path).ext : "")
  ).toLowerCase();

  if (IMAGE_EXTS.has(resolvedExt)) {
    return (
      <span className="agy-glyph agy-glyph--img" aria-hidden="true">
        <ImageIcon size={13} strokeWidth={1.8} />
      </span>
    );
  }

  switch (resolvedExt) {
    case "tsx":
    case "jsx":
      return (
        <span className="agy-glyph agy-glyph--react" aria-hidden="true">
          <svg width="13" height="13" viewBox="-11 -10 22 20" fill="none">
            <circle cx="0" cy="0" r="1.9" fill="currentColor" />
            <g stroke="currentColor" strokeWidth="1.2">
              <ellipse rx="9" ry="3.6" />
              <ellipse rx="9" ry="3.6" transform="rotate(60)" />
              <ellipse rx="9" ry="3.6" transform="rotate(120)" />
            </g>
          </svg>
        </span>
      );
    case "ts":
    case "mts":
    case "cts":
      return (
        <span className="agy-glyph agy-glyph--ts" aria-hidden="true">
          TS
        </span>
      );
    case "js":
    case "mjs":
    case "cjs":
      return (
        <span className="agy-glyph agy-glyph--js" aria-hidden="true">
          JS
        </span>
      );
    case "css":
    case "scss":
    case "sass":
    case "less":
      return (
        <span className="agy-glyph agy-glyph--css" aria-hidden="true">
          {"{}"}
        </span>
      );
    case "json":
    case "jsonc":
    case "toml":
    case "yaml":
    case "yml":
      return (
        <span className="agy-glyph agy-glyph--json" aria-hidden="true">
          {"{}"}
        </span>
      );
    case "html":
    case "htm":
    case "xml":
      return (
        <span className="agy-glyph agy-glyph--html" aria-hidden="true">
          {"</>"}
        </span>
      );
    case "rs":
      return (
        <span className="agy-glyph agy-glyph--rs" aria-hidden="true">
          RS
        </span>
      );
    case "sh":
    case "bash":
    case "zsh":
    case "ps1":
    case "bat":
    case "cmd":
      return (
        <span className="agy-glyph agy-glyph--sh" aria-hidden="true">
          $_
        </span>
      );
    default: {
      const code = CODE_BADGES[resolvedExt];
      if (code) {
        const cls =
          resolvedExt === "py" || resolvedExt === "pyw" || resolvedExt === "pyi"
            ? "agy-glyph agy-glyph--py"
            : resolvedExt === "go"
              ? "agy-glyph agy-glyph--go"
              : resolvedExt === "md" || resolvedExt === "mdx"
                ? "agy-glyph agy-glyph--md"
                : "agy-glyph agy-glyph--code";
        return (
          <span className={cls} aria-hidden="true">
            {code}
          </span>
        );
      }
      return (
        <span className="agy-glyph agy-glyph--file" aria-hidden="true">
          <FileCode2 size={13} strokeWidth={1.75} />
        </span>
      );
    }
  }
}
