import { useMemo, useState } from "react";
import { Check, Copy } from "lucide-react";
import type { ParsedPayload } from "../lib/timelineUtils";

interface DiffPreviewProps {
  payload: ParsedPayload;
  label?: string;
  mode?: "unified" | "split";
}

type DiffRowKind = "header" | "hunk" | "add" | "del" | "context";

interface UnifiedDiffRow {
  kind: DiffRowKind;
  oldNum: number | null;
  newNum: number | null;
  sigil: string;
  text: string;
  raw: string;
}

interface SplitDiffRow {
  kind: "banner" | "pair";
  bannerKind?: "header" | "hunk";
  bannerText?: string;
  leftNum: number | null;
  leftKind: "del" | "context" | "empty";
  leftSigil: string;
  leftText: string;
  rightNum: number | null;
  rightKind: "add" | "context" | "empty";
  rightSigil: string;
  rightText: string;
}

function classifyDiffHeader(line: string): boolean {
  return (
    line.startsWith("diff --git") ||
    line.startsWith("index ") ||
    line.startsWith("new file mode") ||
    line.startsWith("deleted file mode") ||
    line.startsWith("+++") ||
    line.startsWith("---") ||
    line.startsWith("*** ") ||
    (line.startsWith("=== ") && line.endsWith(" ==="))
  );
}

function parseUnifiedDiff(diffText: string): UnifiedDiffRow[] {
  const lines = diffText.split(/\r?\n/);
  const rows: UnifiedDiffRow[] = [];
  let oldLine = 1;
  let newLine = 1;
  let hasLineNumbers = false;

  for (const line of lines) {
    if (classifyDiffHeader(line)) {
      rows.push({
        kind: "header",
        oldNum: null,
        newNum: null,
        sigil: "",
        text: line,
        raw: line,
      });
      continue;
    }

    if (line.startsWith("@@")) {
      const m = /^@@\s+-(\d+)(?:,\d+)?\s+\+(\d+)(?:,\d+)?\s+@@/.exec(line);
      if (m) {
        oldLine = Number.parseInt(m[1], 10);
        newLine = Number.parseInt(m[2], 10);
        hasLineNumbers = true;
      } else {
        hasLineNumbers = false;
      }
      rows.push({
        kind: "hunk",
        oldNum: null,
        newNum: null,
        sigil: "",
        text: line,
        raw: line,
      });
      continue;
    }

    if (line.startsWith("+")) {
      rows.push({
        kind: "add",
        oldNum: null,
        newNum: hasLineNumbers ? newLine++ : null,
        sigil: "+",
        text: line.slice(1),
        raw: line,
      });
      continue;
    }

    if (line.startsWith("-")) {
      rows.push({
        kind: "del",
        oldNum: hasLineNumbers ? oldLine++ : null,
        newNum: null,
        sigil: "-",
        text: line.slice(1),
        raw: line,
      });
      continue;
    }

    if (line.startsWith("\\ No newline")) {
      rows.push({
        kind: "context",
        oldNum: null,
        newNum: null,
        sigil: "",
        text: line,
        raw: line,
      });
      continue;
    }

    const stripped = line.startsWith(" ") ? line.slice(1) : line;
    rows.push({
      kind: "context",
      oldNum: hasLineNumbers ? oldLine++ : null,
      newNum: hasLineNumbers ? newLine++ : null,
      sigil: " ",
      text: stripped,
      raw: line,
    });
  }

  return rows;
}

function buildSplitRows(rows: UnifiedDiffRow[]): SplitDiffRow[] {
  const split: SplitDiffRow[] = [];
  let i = 0;

  while (i < rows.length) {
    const row = rows[i];
    if (row.kind === "header" || row.kind === "hunk") {
      split.push({
        kind: "banner",
        bannerKind: row.kind,
        bannerText: row.text,
        leftNum: null,
        leftKind: "empty",
        leftSigil: "",
        leftText: "",
        rightNum: null,
        rightKind: "empty",
        rightSigil: "",
        rightText: "",
      });
      i += 1;
      continue;
    }

    if (row.kind === "context") {
      split.push({
        kind: "pair",
        leftNum: row.oldNum,
        leftKind: "context",
        leftSigil: row.sigil,
        leftText: row.text,
        rightNum: row.newNum,
        rightKind: "context",
        rightSigil: row.sigil,
        rightText: row.text,
      });
      i += 1;
      continue;
    }

    const dels: UnifiedDiffRow[] = [];
    while (i < rows.length && rows[i].kind === "del") {
      dels.push(rows[i]);
      i += 1;
    }

    const adds: UnifiedDiffRow[] = [];
    while (i < rows.length && rows[i].kind === "add") {
      adds.push(rows[i]);
      i += 1;
    }

    const count = Math.max(dels.length, adds.length);
    for (let idx = 0; idx < count; idx += 1) {
      const delRow = dels[idx];
      const addRow = adds[idx];
      split.push({
        kind: "pair",
        leftNum: delRow ? delRow.oldNum : null,
        leftKind: delRow ? "del" : "empty",
        leftSigil: delRow ? "-" : "",
        leftText: delRow ? delRow.text : "",
        rightNum: addRow ? addRow.newNum : null,
        rightKind: addRow ? "add" : "empty",
        rightSigil: addRow ? "+" : "",
        rightText: addRow ? addRow.text : "",
      });
    }
  }

  return split;
}

function CodeBlockHeader({
  label,
  copyText,
}: {
  label: string;
  copyText: string;
}) {
  const [copied, setCopied] = useState(false);

  const handleCopy = async () => {
    if (!copyText) return;
    try {
      await navigator.clipboard.writeText(copyText);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1600);
    } catch {
      setCopied(false);
    }
  };

  return (
    <div className="cg-code-block__head">
      <span className="cg-code-block__label">{label}</span>
      <button
        type="button"
        className="cg-code-block__copy"
        onClick={() => void handleCopy()}
        aria-label={copied ? "Código copiado" : "Copiar bloco"}
      >
        {copied ? (
          <>
            <Check size={12} strokeWidth={2.1} className="ok-ink" />
            <span>Copiado</span>
          </>
        ) : (
          <>
            <Copy size={12} strokeWidth={1.75} />
            <span>Copiar</span>
          </>
        )}
      </button>
    </div>
  );
}

export function DiffPreview({
  payload,
  label,
  mode = "unified",
}: DiffPreviewProps) {
  const diffText = payload.kind === "diff" ? payload.diffText ?? "" : "";

  const unifiedRows = useMemo(
    () => (diffText ? parseUnifiedDiff(diffText) : []),
    [diffText],
  );

  const splitRows = useMemo(
    () =>
      mode === "split" && unifiedRows.length > 0
        ? buildSplitRows(unifiedRows)
        : [],
    [mode, unifiedRows],
  );

  if (payload.kind === "diff" && payload.diffText) {
    if (mode === "split") {
      return (
        <div className="code-block">
          {label && (
            <CodeBlockHeader label={label} copyText={payload.diffText} />
          )}
          <div className="diff-surface diff-surface--split" tabIndex={0}>
            <div className="diff-split-grid">
              {splitRows.map((row, idx) =>
                row.kind === "banner" ? (
                  <div
                    key={idx}
                    className={
                      row.bannerKind === "hunk"
                        ? "diff-split-banner diff-line--hunk"
                        : "diff-split-banner diff-line--header"
                    }
                  >
                    {row.bannerText && row.bannerText.length > 0
                      ? row.bannerText
                      : " "}
                  </div>
                ) : (
                  <div className="diff-split-row" key={idx}>
                    <div
                      className={`diff-split-cell diff-split-cell--${row.leftKind}`}
                    >
                      <span className="diff-gutter">
                        {row.leftNum ?? ""}
                      </span>
                      <span className="diff-sigil">{row.leftSigil}</span>
                      <span className="diff-code">
                        {row.leftText.length > 0 ? row.leftText : " "}
                      </span>
                    </div>
                    <div
                      className={`diff-split-cell diff-split-cell--right diff-split-cell--${row.rightKind}`}
                    >
                      <span className="diff-gutter">
                        {row.rightNum ?? ""}
                      </span>
                      <span className="diff-sigil">{row.rightSigil}</span>
                      <span className="diff-code">
                        {row.rightText.length > 0 ? row.rightText : " "}
                      </span>
                    </div>
                  </div>
                ),
              )}
            </div>
          </div>
        </div>
      );
    }

    return (
      <div className="code-block">
        {label && (
          <CodeBlockHeader label={label} copyText={payload.diffText} />
        )}
        <div className="diff-surface" tabIndex={0}>
          <div className="diff-unified-grid">
            {unifiedRows.map((row, idx) => (
              <div
                key={idx}
                className={
                  row.kind === "context"
                    ? "diff-u-row"
                    : `diff-u-row diff-line--${row.kind}`
                }
              >
                <span className="diff-gutter">{row.oldNum ?? ""}</span>
                <span className="diff-gutter">{row.newNum ?? ""}</span>
                <span className="diff-sigil">{row.sigil}</span>
                <span className="diff-code">
                  {row.text.length > 0 ? row.text : " "}
                </span>
              </div>
            ))}
          </div>
        </div>
      </div>
    );
  }

  if (payload.kind === "command" && payload.command) {
    const commandText = payload.workdir
      ? `${payload.workdir}\n$ ${payload.command}`
      : `$ ${payload.command}`;
    return (
      <div className="code-block">
        {label && <CodeBlockHeader label={label} copyText={payload.command} />}
        <pre className="code-inset" tabIndex={0}>
          {commandText}
        </pre>
      </div>
    );
  }

  return (
    <div className="code-block">
      {label && <CodeBlockHeader label={label} copyText={payload.prettyJson} />}
      <pre className="code-inset" tabIndex={0}>
        {payload.prettyJson}
      </pre>
    </div>
  );
}
