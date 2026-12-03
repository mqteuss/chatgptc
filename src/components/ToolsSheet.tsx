import { useEffect, useMemo, useRef, useState } from "react";
import {
  CheckCircle2,
  Clock,
  FileCode2,
  Globe,
  Inbox,
  Monitor,
  Search,
  Shield,
  Terminal,
  X,
} from "lucide-react";
import { useAnimatedPresence } from "../lib/useAnimatedPresence";
import type { AppSnapshot } from "../types";

interface ToolsSheetProps {
  open: boolean;
  snapshot: AppSnapshot;
  onClose: () => void;
}

function ToolCategoryGlyph({ category }: { category: string }) {
  switch (category) {
    case "Terminal":
      return <Terminal size={15} strokeWidth={1.7} aria-hidden="true" />;
    case "Arquivos":
      return <FileCode2 size={15} strokeWidth={1.7} aria-hidden="true" />;
    case "Busca":
      return <Search size={15} strokeWidth={1.7} aria-hidden="true" />;
    case "Visao Web":
    case "Visão Web":
      return <Globe size={15} strokeWidth={1.7} aria-hidden="true" />;
    case "Automação Desktop":
    case "Automacao Desktop":
      return <Monitor size={15} strokeWidth={1.7} aria-hidden="true" />;
    case "Sessão":
    case "Sessao":
      return <Clock size={15} strokeWidth={1.7} aria-hidden="true" />;
    default:
      return <Shield size={15} strokeWidth={1.7} aria-hidden="true" />;
  }
}

export function ToolsSheet({ open, snapshot, onClose }: ToolsSheetProps) {
  const closeRef = useRef<HTMLButtonElement>(null);
  const [query, setQuery] = useState("");
  const { mounted, closing } = useAnimatedPresence(open, 200);

  useEffect(() => {
    if (!open) return;

    setQuery("");
    closeRef.current?.focus();
    const handleKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", handleKey);
    return () => window.removeEventListener("keydown", handleKey);
  }, [open, onClose]);

  const filteredTools = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return snapshot.tools;
    return snapshot.tools.filter(
      (tool) =>
        tool.name.toLowerCase().includes(q) ||
        tool.category.toLowerCase().includes(q) ||
        tool.description.toLowerCase().includes(q),
    );
  }, [snapshot.tools, query]);

  if (!mounted) return null;

  return (
    <div
      className="sheet-backdrop"
      data-closing={closing ? "true" : undefined}
      role="presentation"
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <section
        className="sheet-panel"
        data-closing={closing ? "true" : undefined}
        role="dialog"
        aria-modal="true"
        aria-labelledby="tools-sheet-title"
      >
        <header className="sheet-header">
          <div className="sheet-title-wrap">
            <h2 id="tools-sheet-title" className="sheet-title">
              Ferramentas MCP
            </h2>
            <span className="tag">{snapshot.tools.length}</span>
          </div>
          <button
            ref={closeRef}
            type="button"
            className="icon-btn icon-btn--sm"
            aria-label="Fechar"
            onClick={onClose}
          >
            <X size={16} strokeWidth={1.8} />
          </button>
        </header>

        <div className="sheet-runtime-row">
          <span className="runtime-pill">
            <CheckCircle2 size={13} strokeWidth={1.8} aria-hidden="true" />
            ConPTY · Nativo
          </span>
          <span className="runtime-pill">
            <Globe size={13} strokeWidth={1.7} aria-hidden="true" />
            Edge CDP ·{" "}
            {snapshot.edge_available ? "Disponível" : "Indisponível"}
          </span>
          <span className="runtime-pill">
            MCP 127.0.0.1:{snapshot.mcp_port}
          </span>
        </div>

        <div className="sheet-search-row">
          <div className="cg-search-field">
            <Search
              size={14}
              strokeWidth={1.8}
              className="cg-search-field__icon"
              aria-hidden="true"
            />
            <input
              type="search"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="Filtrar ferramentas..."
              aria-label="Filtrar ferramentas MCP"
              className="cg-search-field__input"
            />
          </div>
        </div>

        <div className="sheet-scroll">
          {filteredTools.length === 0 ? (
            <div className="cg-empty">
              <div className="cg-empty__tile" aria-hidden="true">
                <Inbox size={19} strokeWidth={1.65} />
              </div>
              <h3 className="cg-empty__title">Nenhuma ferramenta encontrada</h3>
              <p className="cg-empty__desc">
                Limpe o termo de busca para visualizar todas as{" "}
                {snapshot.tools.length} ferramentas registradas.
              </p>
              <div className="cg-empty__actions">
                <button
                  type="button"
                  className="pill-btn pill-btn--secondary"
                  onClick={() => setQuery("")}
                >
                  Limpar filtro
                </button>
              </div>
            </div>
          ) : (
            <div className="cg-card-list">
              {filteredTools.map((tool) => (
                <div className="sheet-tool-row" key={tool.name}>
                  <span className="sheet-tool-row__icon">
                    <ToolCategoryGlyph category={tool.category} />
                  </span>
                  <div className="sheet-tool-row__content">
                    <div className="sheet-tool-row__head">
                      <code className="tool-code">{tool.name}</code>
                      <span className="tag">{tool.category}</span>
                      <span className="tag">
                        {tool.read_only ? "Leitura" : "Execução"}
                      </span>
                    </div>
                    <div className="sheet-tool-row__desc">
                      {tool.description}
                    </div>
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      </section>
    </div>
  );
}
