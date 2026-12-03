import { Fragment, memo, type ReactNode } from "react";
import { FileGlyph } from "./FileGlyph";

interface MarkdownSummaryProps {
  text: string;
  onOpenFile?: (filePath: string) => void;
}

type TableAlign = "left" | "center" | "right";

interface ListItemNode {
  lines: string[];
  checked?: boolean;
  children: ListBlockNode[];
}

interface ListBlockNode {
  kind: "list";
  ordered: boolean;
  start: number;
  items: ListItemNode[];
}

type MdBlock =
  | { kind: "heading"; level: 1 | 2 | 3 | 4; text: string }
  | { kind: "paragraph"; lines: string[] }
  | { kind: "code"; lang: string; code: string }
  | { kind: "quote"; lines: string[] }
  | { kind: "hr" }
  | { kind: "table"; headers: string[]; aligns: TableAlign[]; rows: string[][] }
  | ListBlockNode;

const FENCE_RE = /^ {0,3}(`{3,}|~{3,})\s*([a-zA-Z0-9_+#.-]*)\s*$/;
const HEADING_RE = /^ {0,3}(#{1,4})\s+(.*)$/;
const HR_RE = /^ {0,3}([-*_])(?:\s*\1){2,}\s*$/;
const QUOTE_RE = /^ {0,3}>\s?(.*)$/;
const UL_RE = /^([ \t]*)([-*+])\s+(.*)$/;
const OL_RE = /^([ \t]*)(\d+)[.)]\s+(.*)$/;
const TASK_RE = /^\[( |x|X)\]\s+(.*)$/;
const FILE_EXT_RE =
  /\.(tsx?|jsx?|mjs|cjs|rs|pyw?|pyi|css|scss|sass|less|html?|xml|jsonc?|toml|ya?ml|mdx?|sql|sh|bash|zsh|ps1|bat|cmd|go|c|h|cpp|cc|hpp|cs|java|kt|rb|php|swift|vue|svelte|png|jpe?g|webp|gif|svg|ico|bmp|txt|log|lock|env|ini|cfg)$/i;

function indentWidth(raw: string): number {
  let width = 0;
  for (let i = 0; i < raw.length; i += 1) {
    width += raw[i] === "\t" ? 2 : 1;
  }
  return width;
}

function matchListLine(line: string): {
  indent: number;
  ordered: boolean;
  start: number;
  content: string;
} | null {
  const ul = UL_RE.exec(line);
  if (ul) {
    return {
      indent: indentWidth(ul[1]),
      ordered: false,
      start: 1,
      content: ul[3],
    };
  }
  const ol = OL_RE.exec(line);
  if (ol) {
    return {
      indent: indentWidth(ol[1]),
      ordered: true,
      start: Number.parseInt(ol[2], 10) || 1,
      content: ol[3],
    };
  }
  return null;
}

function splitTableRow(line: string): string[] {
  const trimmed = line.trim();
  const inner = trimmed.replace(/^\|/, "").replace(/\|$/, "");
  const cells: string[] = [];
  let current = "";
  for (let i = 0; i < inner.length; i += 1) {
    const ch = inner[i];
    if (ch === "\\" && i + 1 < inner.length && inner[i + 1] === "|") {
      current += "|";
      i += 1;
      continue;
    }
    if (ch === "|") {
      cells.push(current.trim());
      current = "";
      continue;
    }
    current += ch;
  }
  cells.push(current.trim());
  return cells;
}

function parseTableSeparator(line: string): TableAlign[] | null {
  if (!line.includes("|")) return null;
  const cells = splitTableRow(line);
  if (cells.length === 0) return null;
  const aligns: TableAlign[] = [];
  for (const cell of cells) {
    if (!/^:?-{2,}:?$/.test(cell)) {
      return null;
    }
    if (cell.startsWith(":") && cell.endsWith(":")) {
      aligns.push("center");
    } else if (cell.endsWith(":")) {
      aligns.push("right");
    } else {
      aligns.push("left");
    }
  }
  return aligns;
}

function isSpecialBlockStart(lines: string[], idx: number): boolean {
  const line = lines[idx];
  if (line.trim().length === 0) return true;
  if (FENCE_RE.test(line)) return true;
  if (HEADING_RE.test(line)) return true;
  if (HR_RE.test(line)) return true;
  if (QUOTE_RE.test(line)) return true;
  if (matchListLine(line)) return true;
  if (
    line.includes("|") &&
    idx + 1 < lines.length &&
    parseTableSeparator(lines[idx + 1]) !== null
  ) {
    return true;
  }
  return false;
}

function parseListBlock(
  lines: string[],
  startIdx: number,
  baseIndent: number,
  ordered: boolean,
  startNum: number,
): { block: ListBlockNode; nextIdx: number } {
  const items: ListItemNode[] = [];
  let i = startIdx;

  while (i < lines.length) {
    const line = lines[i];

    if (line.trim().length === 0) {
      let j = i + 1;
      while (j < lines.length && lines[j].trim().length === 0) {
        j += 1;
      }
      if (j >= lines.length) {
        i = j;
        break;
      }
      const nextList = matchListLine(lines[j]);
      if (
        nextList &&
        (nextList.indent > baseIndent ||
          (nextList.indent === baseIndent && nextList.ordered === ordered))
      ) {
        i = j;
        continue;
      }
      const nextIndent = indentWidth(/^[ \t]*/.exec(lines[j])?.[0] ?? "");
      if (items.length > 0 && nextIndent >= baseIndent + 2 && !isSpecialBlockStart(lines, j)) {
        items[items.length - 1].lines.push("");
        i = j;
        continue;
      }
      break;
    }

    const listMatch = matchListLine(line);
    if (listMatch) {
      if (listMatch.indent < baseIndent) {
        break;
      }
      if (listMatch.indent === baseIndent) {
        if (listMatch.ordered !== ordered) {
          break;
        }
        let content = listMatch.content;
        let checked: boolean | undefined;
        if (!ordered) {
          const task = TASK_RE.exec(content);
          if (task) {
            checked = task[1].toLowerCase() === "x";
            content = task[2];
          }
        }
        items.push({
          lines: [content],
          checked,
          children: [],
        });
        i += 1;
        continue;
      }
      if (items.length === 0) {
        break;
      }
      const child = parseListBlock(
        lines,
        i,
        listMatch.indent,
        listMatch.ordered,
        listMatch.start,
      );
      items[items.length - 1].children.push(child.block);
      i = child.nextIdx;
      continue;
    }

    if (
      FENCE_RE.test(line) ||
      HEADING_RE.test(line) ||
      HR_RE.test(line) ||
      QUOTE_RE.test(line)
    ) {
      break;
    }

    if (items.length === 0) {
      break;
    }

    const leading = indentWidth(/^[ \t]*/.exec(line)?.[0] ?? "");
    if (leading === 0 && items.length > 0) {
      // Lazy continuation for wrapped lines inside a list item.
      items[items.length - 1].lines.push(line.trim());
    } else {
      items[items.length - 1].lines.push(line.trim());
    }
    i += 1;
  }

  return {
    block: {
      kind: "list",
      ordered,
      start: startNum,
      items,
    },
    nextIdx: i,
  };
}

function parseBlocks(text: string): MdBlock[] {
  const normalized = text.replace(/\r\n?/g, "\n").trim();
  if (!normalized) return [];
  const lines = normalized.split("\n");
  const blocks: MdBlock[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];

    if (line.trim().length === 0) {
      i += 1;
      continue;
    }

    const fence = FENCE_RE.exec(line);
    if (fence) {
      const marker = fence[1];
      const markerChar = marker[0];
      const markerLen = marker.length;
      const lang = fence[2].trim();
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length) {
        const closeLine = lines[i].trim();
        if (
          closeLine.length >= markerLen &&
          closeLine.split("").every((ch) => ch === markerChar)
        ) {
          i += 1;
          break;
        }
        codeLines.push(lines[i]);
        i += 1;
      }
      blocks.push({
        kind: "code",
        lang,
        code: codeLines.join("\n"),
      });
      continue;
    }

    const heading = HEADING_RE.exec(line);
    if (heading) {
      const headingText = heading[2].replace(/\s+#+\s*$/, "").trim();
      if (headingText.length > 0) {
        blocks.push({
          kind: "heading",
          level: heading[1].length as 1 | 2 | 3 | 4,
          text: headingText,
        });
        i += 1;
        continue;
      }
    }

    if (HR_RE.test(line)) {
      blocks.push({ kind: "hr" });
      i += 1;
      continue;
    }

    const quote = QUOTE_RE.exec(line);
    if (quote) {
      const quoteLines: string[] = [];
      while (i < lines.length) {
        const qm = QUOTE_RE.exec(lines[i]);
        if (!qm) break;
        quoteLines.push(qm[1]);
        i += 1;
      }
      blocks.push({ kind: "quote", lines: quoteLines });
      continue;
    }

    if (line.includes("|") && i + 1 < lines.length) {
      const aligns = parseTableSeparator(lines[i + 1]);
      if (aligns) {
        const headers = splitTableRow(line);
        const rows: string[][] = [];
        i += 2;
        while (i < lines.length && lines[i].trim().length > 0 && lines[i].includes("|")) {
          rows.push(splitTableRow(lines[i]));
          i += 1;
        }
        blocks.push({ kind: "table", headers, aligns, rows });
        continue;
      }
    }

    const listStart = matchListLine(line);
    if (listStart) {
      const parsed = parseListBlock(
        lines,
        i,
        listStart.indent,
        listStart.ordered,
        listStart.start,
      );
      blocks.push(parsed.block);
      i = parsed.nextIdx;
      continue;
    }

    const paraLines: string[] = [line];
    i += 1;
    while (i < lines.length && !isSpecialBlockStart(lines, i)) {
      paraLines.push(lines[i]);
      i += 1;
    }
    blocks.push({ kind: "paragraph", lines: paraLines });
  }

  return blocks;
}

function findMatchingParen(src: string, openIdx: number): number {
  let depth = 0;
  for (let i = openIdx; i < src.length; i += 1) {
    const ch = src[i];
    if (ch === "\\") {
      i += 1;
      continue;
    }
    if (ch === "(") {
      depth += 1;
    } else if (ch === ")") {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function findClosingBrackets(src: string, openIdx: number): number {
  let depth = 0;
  for (let i = openIdx; i < src.length; i += 1) {
    const ch = src[i];
    if (ch === "\\") {
      i += 1;
      continue;
    }
    if (ch === "`") {
      let tickLen = 1;
      while (i + tickLen < src.length && src[i + tickLen] === "`") tickLen += 1;
      const closeTick = src.indexOf("`".repeat(tickLen), i + tickLen);
      if (closeTick !== -1) {
        i = closeTick + tickLen - 1;
        continue;
      }
    }
    if (ch === "[") depth += 1;
    else if (ch === "]") {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function sanitizeLinkTarget(raw: string): {
  kind: "external" | "file" | "unsafe";
  href: string;
  filePath?: string;
} {
  let target = raw.trim();
  if (target.startsWith("<") && target.endsWith(">")) {
    target = target.slice(1, -1).trim();
  } else {
    const titleMatch = /^(\S+)\s+["'][\s\S]*["']$/.exec(target);
    if (titleMatch) {
      target = titleMatch[1];
    }
  }

  if (/^(https?:|mailto:)/i.test(target)) {
    return { kind: "external", href: target };
  }

  if (/^file:\/\//i.test(target)) {
    let cleaned = target.replace(/^file:\/\//i, "");
    if (/^\/[a-zA-Z]:/.test(cleaned)) {
      cleaned = cleaned.slice(1);
    }
    try {
      cleaned = decodeURIComponent(cleaned);
    } catch {
      // Keep raw string when URI decoding fails.
    }
    const withoutLine = cleaned.replace(/#L\d+(?:-L?\d+)?$/i, "");
    return { kind: "file", href: target, filePath: withoutLine };
  }

  // Reject dangerous schemes like javascript:, data:, vbscript:.
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(target) && !/^[a-zA-Z]:[/\\]/.test(target)) {
    return { kind: "unsafe", href: "" };
  }

  const withoutAnchor = target.replace(/#L\d+(?:-L?\d+)?$/i, "");
  if (
    withoutAnchor.includes("/") ||
    withoutAnchor.includes("\\") ||
    FILE_EXT_RE.test(withoutAnchor)
  ) {
    return { kind: "file", href: target, filePath: withoutAnchor };
  }

  return { kind: "unsafe", href: "" };
}

function isWordChar(ch: string | undefined): boolean {
  return ch !== undefined && /[\p{L}\p{N}_]/u.test(ch);
}

function findDelimitedEnd(
  src: string,
  startIdx: number,
  delim: string,
  guardWordBoundary: boolean,
): number {
  const len = delim.length;
  for (let i = startIdx; i <= src.length - len; i += 1) {
    if (src[i] === "\\") {
      i += 1;
      continue;
    }
    if (src[i] === "`") {
      let tickLen = 1;
      while (i + tickLen < src.length && src[i + tickLen] === "`") tickLen += 1;
      const closeTick = src.indexOf("`".repeat(tickLen), i + tickLen);
      if (closeTick !== -1) {
        i = closeTick + tickLen - 1;
        continue;
      }
    }
    if (src.startsWith(delim, i)) {
      const prev = src[i - 1];
      const next = src[i + len];
      if (prev === " " || prev === "\t") continue;
      if (guardWordBoundary && isWordChar(next)) continue;
      if (i > startIdx) return i;
    }
  }
  return -1;
}

function renderInline(
  text: string,
  onOpenFile?: (filePath: string) => void,
  depth = 0,
): ReactNode[] {
  if (!text) return [];
  if (depth > 6) return [text];

  const out: ReactNode[] = [];
  let plain = "";
  let keyCounter = 0;

  const flushPlain = () => {
    if (plain.length > 0) {
      out.push(plain);
      plain = "";
    }
  };

  let i = 0;
  while (i < text.length) {
    const ch = text[i];

    // Escaped markdown character
    if (ch === "\\" && i + 1 < text.length && /[\\`*_{}[\]()#+\-.!~|]/.test(text[i + 1])) {
      plain += text[i + 1];
      i += 2;
      continue;
    }

    // Inline code span (`...` or ``...``)
    if (ch === "`") {
      let tickLen = 1;
      while (i + tickLen < text.length && text[i + tickLen] === "`") {
        tickLen += 1;
      }
      const marker = "`".repeat(tickLen);
      const closeIdx = text.indexOf(marker, i + tickLen);
      if (closeIdx !== -1 && (text[closeIdx + tickLen] !== "`")) {
        let content = text.slice(i + tickLen, closeIdx);
        if (
          content.length >= 2 &&
          content.startsWith(" ") &&
          content.endsWith(" ") &&
          content.trim().length > 0
        ) {
          content = content.slice(1, -1);
        }
        flushPlain();
        out.push(
          <code key={`c-${keyCounter++}`} className="agy-md__code">
            {content}
          </code>,
        );
        i = closeIdx + tickLen;
        continue;
      }
    }

    // Markdown link: [label](target)
    if (ch === "[") {
      const closeBracket = findClosingBrackets(text, i);
      if (closeBracket !== -1 && text[closeBracket + 1] === "(") {
        const closeParen = findMatchingParen(text, closeBracket + 1);
        if (closeParen !== -1) {
          const label = text.slice(i + 1, closeBracket);
          const rawTarget = text.slice(closeBracket + 2, closeParen);
          const resolved = sanitizeLinkTarget(rawTarget);
          flushPlain();
          const labelNodes = renderInline(label, onOpenFile, depth + 1);
          if (resolved.kind === "external") {
            out.push(
              <a
                key={`a-${keyCounter++}`}
                href={resolved.href}
                target="_blank"
                rel="noopener noreferrer"
                className="agy-md__link"
              >
                {labelNodes}
              </a>,
            );
          } else if (resolved.kind === "file" && resolved.filePath) {
            const filePath = resolved.filePath;
            if (onOpenFile) {
              out.push(
                <button
                  key={`f-${keyCounter++}`}
                  type="button"
                  className="agy-md__file-pill agy-md__file-pill--btn"
                  onClick={() => onOpenFile(filePath)}
                  title={`Abrir ${filePath}`}
                >
                  <FileGlyph kind="file" path={filePath} />
                  <span>{labelNodes}</span>
                </button>,
              );
            } else {
              out.push(
                <span
                  key={`f-${keyCounter++}`}
                  className="agy-md__file-pill"
                  title={filePath}
                >
                  <FileGlyph kind="file" path={filePath} />
                  <span>{labelNodes}</span>
                </span>,
              );
            }
          } else {
            out.push(<Fragment key={`u-${keyCounter++}`}>{labelNodes}</Fragment>);
          }
          i = closeParen + 1;
          continue;
        }
      }
    }

    // Bare http/https URL
    if (
      (text.startsWith("https://", i) || text.startsWith("http://", i)) &&
      (i === 0 || !isWordChar(text[i - 1]))
    ) {
      const match = /^https?:\/\/[^\s<>()]+(?:\([^\s<>()]*\)[^\s<>()]*)*/.exec(
        text.slice(i),
      );
      if (match) {
        let url = match[0];
        while (/[.,;:!?]$/.test(url)) {
          url = url.slice(0, -1);
        }
        flushPlain();
        out.push(
          <a
            key={`url-${keyCounter++}`}
            href={url}
            target="_blank"
            rel="noopener noreferrer"
            className="agy-md__link"
          >
            {url}
          </a>,
        );
        i += url.length;
        continue;
      }
    }

    // Strikethrough: ~~text~~
    if (text.startsWith("~~", i) && text[i + 2] && text[i + 2] !== " ") {
      const end = findDelimitedEnd(text, i + 2, "~~", false);
      if (end !== -1) {
        flushPlain();
        out.push(
          <del key={`del-${keyCounter++}`} className="agy-md__del">
            {renderInline(text.slice(i + 2, end), onOpenFile, depth + 1)}
          </del>,
        );
        i = end + 2;
        continue;
      }
    }

    // Bold + Italic: ***text***
    if (text.startsWith("***", i) && text[i + 3] && text[i + 3] !== " ") {
      const end = findDelimitedEnd(text, i + 3, "***", false);
      if (end !== -1) {
        flushPlain();
        out.push(
          <strong key={`bi-${keyCounter++}`} className="agy-md__strong">
            <em>{renderInline(text.slice(i + 3, end), onOpenFile, depth + 1)}</em>
          </strong>,
        );
        i = end + 3;
        continue;
      }
    }

    // Bold: **text** or bounded __text__
    if (text.startsWith("**", i) && text[i + 2] && text[i + 2] !== " ") {
      const end = findDelimitedEnd(text, i + 2, "**", false);
      if (end !== -1) {
        flushPlain();
        out.push(
          <strong key={`b-${keyCounter++}`} className="agy-md__strong">
            {renderInline(text.slice(i + 2, end), onOpenFile, depth + 1)}
          </strong>,
        );
        i = end + 2;
        continue;
      }
    }

    if (
      text.startsWith("__", i) &&
      !isWordChar(text[i - 1]) &&
      text[i + 2] &&
      text[i + 2] !== " "
    ) {
      const end = findDelimitedEnd(text, i + 2, "__", true);
      if (end !== -1) {
        flushPlain();
        out.push(
          <strong key={`bu-${keyCounter++}`} className="agy-md__strong">
            {renderInline(text.slice(i + 2, end), onOpenFile, depth + 1)}
          </strong>,
        );
        i = end + 2;
        continue;
      }
    }

    // Italic: *text* or bounded _text_
    if (ch === "*" && text[i + 1] && text[i + 1] !== "*" && text[i + 1] !== " ") {
      const end = findDelimitedEnd(text, i + 1, "*", false);
      if (end !== -1) {
        flushPlain();
        out.push(
          <em key={`i-${keyCounter++}`} className="agy-md__em">
            {renderInline(text.slice(i + 1, end), onOpenFile, depth + 1)}
          </em>,
        );
        i = end + 1;
        continue;
      }
    }

    if (
      ch === "_" &&
      !isWordChar(text[i - 1]) &&
      text[i + 1] &&
      text[i + 1] !== "_" &&
      text[i + 1] !== " "
    ) {
      const end = findDelimitedEnd(text, i + 1, "_", true);
      if (end !== -1) {
        flushPlain();
        out.push(
          <em key={`iu-${keyCounter++}`} className="agy-md__em">
            {renderInline(text.slice(i + 1, end), onOpenFile, depth + 1)}
          </em>,
        );
        i = end + 1;
        continue;
      }
    }

    plain += ch;
    i += 1;
  }

  flushPlain();
  return out;
}

function renderLinesWithBreaks(
  lines: string[],
  onOpenFile?: (filePath: string) => void,
): ReactNode {
  return lines.map((line, idx) => (
    <Fragment key={idx}>
      {idx > 0 && <br />}
      {renderInline(line, onOpenFile)}
    </Fragment>
  ));
}

function renderListNode(
  block: ListBlockNode,
  key: string,
  onOpenFile?: (filePath: string) => void,
): ReactNode {
  const Tag = block.ordered ? "ol" : "ul";
  return (
    <Tag
      key={key}
      className={block.ordered ? "agy-md__ol" : "agy-md__ul"}
      start={block.ordered && block.start !== 1 ? block.start : undefined}
    >
      {block.items.map((item, itemIdx) => {
        const paragraphs: string[][] = [[]];
        for (const line of item.lines) {
          if (line === "") {
            if (paragraphs[paragraphs.length - 1].length > 0) {
              paragraphs.push([]);
            }
          } else {
            paragraphs[paragraphs.length - 1].push(line);
          }
        }
        const nonEmptyParas = paragraphs.filter((p) => p.length > 0);
        return (
          <li
            key={itemIdx}
            className={
              item.checked !== undefined
                ? "agy-md__li agy-md__li--task"
                : "agy-md__li"
            }
          >
            {item.checked !== undefined && (
              <span
                className={
                  item.checked
                    ? "agy-md__checkbox agy-md__checkbox--checked"
                    : "agy-md__checkbox"
                }
                aria-hidden="true"
              >
                {item.checked ? "✓" : ""}
              </span>
            )}
            <span className="agy-md__li-content">
              {nonEmptyParas.map((para, pIdx) =>
                nonEmptyParas.length === 1 && item.children.length === 0 ? (
                  <Fragment key={pIdx}>
                    {renderLinesWithBreaks(para, onOpenFile)}
                  </Fragment>
                ) : (
                  <span key={pIdx} className="agy-md__li-para">
                    {renderLinesWithBreaks(para, onOpenFile)}
                  </span>
                ),
              )}
              {item.children.map((child, childIdx) =>
                renderListNode(child, `${key}-${itemIdx}-${childIdx}`, onOpenFile),
              )}
            </span>
          </li>
        );
      })}
    </Tag>
  );
}

function renderBlocks(
  blocks: MdBlock[],
  prefix: string,
  onOpenFile?: (filePath: string) => void,
  quoteDepth = 0,
): ReactNode {
  return blocks.map((block, idx) => {
    const key = `${prefix}-${idx}`;
    switch (block.kind) {
      case "heading": {
        const content = renderInline(block.text, onOpenFile);
        if (block.level === 1) {
          return (
            <h1 key={key} className="agy-md__h1">
              {content}
            </h1>
          );
        }
        if (block.level === 2) {
          return (
            <h2 key={key} className="agy-md__h2">
              {content}
            </h2>
          );
        }
        if (block.level === 3) {
          return (
            <h3 key={key} className="agy-md__h3">
              {content}
            </h3>
          );
        }
        return (
          <h4 key={key} className="agy-md__h4">
            {content}
          </h4>
        );
      }
      case "paragraph":
        return (
          <p key={key} className="agy-md__p">
            {renderLinesWithBreaks(block.lines, onOpenFile)}
          </p>
        );
      case "code":
        return (
          <div key={key} className="agy-md__codeblock">
            {block.lang && (
              <div className="agy-md__codeblock-head">{block.lang}</div>
            )}
            <pre className="agy-md__pre">
              <code>{block.code}</code>
            </pre>
          </div>
        );
      case "quote":
        return (
          <blockquote key={key} className="agy-md__quote">
            {quoteDepth >= 8 ? (
              <p className="agy-md__p">
                {renderLinesWithBreaks(block.lines, onOpenFile)}
              </p>
            ) : (
              renderBlocks(
                parseBlocks(block.lines.join("\n")),
                `${key}-q`,
                onOpenFile,
                quoteDepth + 1,
              )
            )}
          </blockquote>
        );
      case "hr":
        return <hr key={key} className="agy-md__hr" />;
      case "table": {
        const colCount = Math.max(block.headers.length, block.aligns.length);
        return (
          <div key={key} className="agy-md__table-wrap">
            <table className="agy-md__table">
              <thead>
                <tr>
                  {Array.from({ length: colCount }, (_, colIdx) => (
                    <th
                      key={colIdx}
                      style={{ textAlign: block.aligns[colIdx] ?? "left" }}
                    >
                      {renderInline(block.headers[colIdx] ?? "", onOpenFile)}
                    </th>
                  ))}
                </tr>
              </thead>
              {block.rows.length > 0 && (
                <tbody>
                  {block.rows.map((row, rIdx) => (
                    <tr key={rIdx}>
                      {Array.from({ length: colCount }, (_, colIdx) => (
                        <td
                          key={colIdx}
                          style={{ textAlign: block.aligns[colIdx] ?? "left" }}
                        >
                          {renderInline(row[colIdx] ?? "", onOpenFile)}
                        </td>
                      ))}
                    </tr>
                  ))}
                </tbody>
              )}
            </table>
          </div>
        );
      }
      case "list":
        return renderListNode(block, key, onOpenFile);
    }
  });
}

export const MarkdownSummary = memo(function MarkdownSummary({
  text,
  onOpenFile,
}: MarkdownSummaryProps) {
  const blocks = parseBlocks(text);
  if (blocks.length === 0) return null;
  return <div className="agy-md">{renderBlocks(blocks, "md", onOpenFile)}</div>;
});
