import { useEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import {
  Check,
  FileDiff,
  Folder,
  FolderOpen,
  FolderPlus,
  Link2,
  MoreHorizontal,
  Pencil,
  Power,
  Settings,
  Trash2,
  X,
} from "lucide-react";
import { getMcpCredentials } from "../lib/bridge";
import {
  formatRelativeTurnTime,
  normalizeWorkspacePath,
} from "../lib/timelineUtils";
import { useKeyedAnimatedPresence } from "../lib/useAnimatedPresence";
import type { AppSnapshot, ChatSession } from "../types";
import { BrandLogoMark } from "./BrandMark";
import { SegmentedControl } from "./SegmentedControl";

type TreeMenuState =
  | { kind: "ws"; id: number }
  | { kind: "chat"; id: number }
  | null;

interface SidebarProps {
  snapshot: AppSnapshot;
  selectedChatId: number | null;
  busy: boolean;
  desktopOpen: boolean;
  mobileOpen: boolean;
  sidebarWidth: number;
  resizing: boolean;
  onStartResize: (event: ReactPointerEvent<HTMLDivElement>) => void;
  onResetWidth: () => void;
  onStepResize: (delta: number) => void;
  onCloseMobile: () => void;
  onToggleArmed: (armed: boolean) => void;
  onAddFolder: () => void;
  onToggleFolder: (id: number, enabled: boolean) => void;
  onSetActiveFolder: (id: number) => void;
  onRemoveFolder: (id: number) => void;
  onSelectChat: (chatId: number, workspaceId: number) => void;
  onRenameChat: (chatId: number, title: string) => void;
  onDeleteChat: (chatId: number) => void;
  onOpenDiff: () => void;
  onOpenSettings: () => void;
}

export function Sidebar({
  snapshot,
  selectedChatId,
  busy,
  desktopOpen,
  mobileOpen,
  sidebarWidth,
  resizing,
  onStartResize,
  onResetWidth,
  onStepResize,
  onCloseMobile,
  onToggleArmed,
  onAddFolder,
  onToggleFolder,
  onSetActiveFolder,
  onRemoveFolder,
  onSelectChat,
  onRenameChat,
  onDeleteChat,
  onOpenDiff,
  onOpenSettings,
}: SidebarProps) {
  const [copiedUrl, setCopiedUrl] = useState(false);
  const [treeMenu, setTreeMenu] = useState<TreeMenuState>(null);
  const { renderedKey: renderedTreeMenu, closing: treeMenuClosing } =
    useKeyedAnimatedPresence(treeMenu, 150);
  const [renamingChat, setRenamingChat] = useState<{
    id: number;
    value: string;
  } | null>(null);
  const [renameShake, setRenameShake] = useState(false);
  const treeRef = useRef<HTMLDivElement>(null);
  const renameInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!treeMenu) return;
    const onOutside = (ev: Event) => {
      const target = ev.target instanceof Element ? ev.target : null;
      if (
        !target?.closest(".ws-tree-popover, .ws-tree-more, .ws-tree-turn__grip")
      ) {
        setTreeMenu(null);
      }
    };
    const onKeyDown = (ev: KeyboardEvent) => {
      if (ev.key === "Escape") setTreeMenu(null);
    };
    const onWindowBlur = () => setTreeMenu(null);
    document.addEventListener("pointerdown", onOutside, true);
    document.addEventListener("mousedown", onOutside, true);
    document.addEventListener("click", onOutside, true);
    document.addEventListener("keydown", onKeyDown);
    window.addEventListener("blur", onWindowBlur);
    return () => {
      document.removeEventListener("pointerdown", onOutside, true);
      document.removeEventListener("mousedown", onOutside, true);
      document.removeEventListener("click", onOutside, true);
      document.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("blur", onWindowBlur);
    };
  }, [treeMenu]);

  const chatsByWorkspace = useMemo(() => {
    const map = new Map<string, ChatSession[]>();
    for (const chat of snapshot.chat_sessions) {
      const key = normalizeWorkspacePath(chat.workspace_path);
      const list = map.get(key);
      if (!list) {
        map.set(key, [chat]);
      } else {
        list.push(chat);
      }
    }
    return map;
  }, [snapshot.chat_sessions]);

  const submitRename = (fromSubmit = false) => {
    if (!renamingChat) return;
    const trimmed = renamingChat.value.trim();
    if (trimmed.length === 0) {
      if (fromSubmit) {
        if (renameShake) {
          setRenameShake(false);
          requestAnimationFrame(() => setRenameShake(true));
        } else {
          setRenameShake(true);
        }
        renameInputRef.current?.focus();
        return;
      }
      setRenameShake(false);
      setRenamingChat(null);
      return;
    }
    const targetId = renamingChat.id;
    setRenameShake(false);
    setRenamingChat(null);
    onRenameChat(targetId, trimmed);
  };

  const displayEndpoint =
    snapshot.tunnel.mcp_url ?? snapshot.tunnel.local_mcp_url;

  const copyEndpoint = async () => {
    if (!displayEndpoint) return;
    try {
      const creds = await getMcpCredentials();
      const target = creds.mcp_url ?? creds.local_mcp_url;
      if (!target) return;
      await navigator.clipboard.writeText(target);
      setCopiedUrl(true);
      window.setTimeout(() => setCopiedUrl(false), 1600);
    } catch {
      setCopiedUrl(false);
    }
  };

  const sidebarClasses = [
    "sidebar",
    mobileOpen ? "sidebar--open" : "",
    !desktopOpen ? "sidebar--collapsed" : "",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <>
      {mobileOpen && (
        <div
          className="drawer-scrim"
          aria-hidden="true"
          onClick={onCloseMobile}
        />
      )}

      <aside
        className={sidebarClasses}
        aria-label="Workspaces e conexão MCP"
      >
        <div className="sidebar__inner">
          <div className="sidebar__top">
          <div className="sidebar-brand">
            <span className="brand-mark" aria-hidden="true">
              <BrandLogoMark size={24} />
            </span>
            <span className="brand-wordmark">
              <span className="brand-title">ChatGPT</span>
              <span className="brand-suffix">Code</span>
            </span>
          </div>

          <div className="sidebar__top-actions">
            <button
              type="button"
              className="icon-btn icon-btn--xs sidebar-url-btn"
              onClick={copyEndpoint}
              disabled={!displayEndpoint}
              title={
                copiedUrl
                  ? "URL MCP copiada"
                  : "Copiar URL MCP"
              }
              aria-label="Copiar URL MCP"
            >
              {copiedUrl ? (
                <Check size={13} strokeWidth={2.2} className="ok-ink" />
              ) : (
                <Link2 size={13} strokeWidth={1.75} />
              )}
            </button>

            <button
              type="button"
              className="icon-btn icon-btn--sm sidebar-mobile-close"
              onClick={onCloseMobile}
              aria-label="Fechar barra lateral"
            >
              <X size={16} strokeWidth={1.8} />
            </button>
          </div>
        </div>

        <div className="sidebar__section">
          <SegmentedControl<"armed" | "paused">
            ariaLabel="Estado do servidor MCP"
            value={snapshot.armed ? "armed" : "paused"}
            onChange={(val) => onToggleArmed(val === "armed")}
            options={[
              {
                value: "armed",
                disabled: busy,
                label: "Ativo",
              },
              {
                value: "paused",
                disabled: busy,
                label: "Pausado",
              },
            ]}
          />
        </div>

        <div className="sidebar__section sidebar__section--grow">
          <div className="sidebar-label-row">
            <span className="sidebar-label">Workspaces</span>
            <button
              type="button"
              className="icon-btn icon-btn--xs"
              disabled={busy}
              onClick={onAddFolder}
              title="Autorizar pasta"
              aria-label="Autorizar pasta"
            >
              <FolderPlus size={14} strokeWidth={1.7} />
            </button>
          </div>

          <div className="workspace-list" ref={treeRef}>
            {snapshot.workspaces.length === 0 ? (
              <div className="ws-tree-empty">Nenhuma pasta autorizada</div>
            ) : (
              snapshot.workspaces.map((ws) => {
                const active = ws.is_active && ws.enabled;
                const wsChats =
                  chatsByWorkspace.get(normalizeWorkspacePath(ws.path)) ?? [];
                const wsMenuOpen =
                  renderedTreeMenu?.kind === "ws" &&
                  renderedTreeMenu.id === ws.id;
                const wsMenuClosing = wsMenuOpen && treeMenuClosing;

                return (
                  <div
                    key={ws.id}
                    className={
                      !ws.enabled
                        ? "ws-tree-group ws-tree-group--disabled"
                        : "ws-tree-group"
                    }
                  >
                    <div
                      className={
                        active
                          ? "ws-tree-folder ws-tree-folder--active"
                          : "ws-tree-folder"
                      }
                      onContextMenu={(e) => {
                        e.preventDefault();
                        e.stopPropagation();
                        setTreeMenu({ kind: "ws", id: ws.id });
                      }}
                    >
                      <button
                        type="button"
                        className="ws-tree-folder__main"
                        disabled={busy || !ws.enabled}
                        onClick={() => {
                          onSetActiveFolder(ws.id);
                          onCloseMobile();
                        }}
                        title={ws.path}
                      >
                        <span className="ws-tree-folder__icon" aria-hidden="true">
                          {active ? (
                            <FolderOpen size={14} strokeWidth={1.8} />
                          ) : (
                            <Folder size={14} strokeWidth={1.75} />
                          )}
                        </span>
                        <span className="ws-tree-folder__name">{ws.name}</span>
                      </button>

                      <button
                        type="button"
                        className={
                          wsMenuOpen
                            ? "ws-tree-more ws-tree-more--open"
                            : "ws-tree-more"
                        }
                        aria-haspopup="menu"
                        aria-expanded={wsMenuOpen}
                        title={`Opções de ${ws.name}`}
                        aria-label={`Opções de ${ws.name}`}
                        onClick={() =>
                          setTreeMenu((prev) =>
                            prev?.kind === "ws" && prev.id === ws.id
                              ? null
                              : { kind: "ws", id: ws.id },
                          )
                        }
                      >
                        <MoreHorizontal size={13} strokeWidth={1.85} />
                      </button>

                      {wsMenuOpen && (
                        <div
                          className="ws-tree-popover"
                          role="menu"
                          data-closing={wsMenuClosing ? "true" : undefined}
                        >
                          {ws.enabled && !ws.is_active && (
                            <button
                              type="button"
                              role="menuitem"
                              className="window-menu-item"
                              disabled={busy}
                              onClick={() => {
                                setTreeMenu(null);
                                onSetActiveFolder(ws.id);
                              }}
                            >
                              <span className="window-menu-item__check">
                                <Check size={12} strokeWidth={2} />
                              </span>
                              <span className="window-menu-item__label">
                                Definir como principal
                              </span>
                            </button>
                          )}
                          <button
                            type="button"
                            role="menuitem"
                            className="window-menu-item"
                            disabled={busy}
                            onClick={() => {
                              setTreeMenu(null);
                              onToggleFolder(ws.id, !ws.enabled);
                            }}
                          >
                            <span className="window-menu-item__check">
                              <Power size={12} strokeWidth={1.9} />
                            </span>
                            <span className="window-menu-item__label">
                              {ws.enabled ? "Desativar pasta" : "Ativar pasta"}
                            </span>
                          </button>
                          <div className="window-menu-sep" role="separator" />
                          <button
                            type="button"
                            role="menuitem"
                            className="window-menu-item ws-tree-popover__danger"
                            disabled={busy}
                            onClick={() => {
                              setTreeMenu(null);
                              onRemoveFolder(ws.id);
                            }}
                          >
                            <span className="window-menu-item__check">
                              <Trash2 size={12} strokeWidth={1.8} />
                            </span>
                            <span className="window-menu-item__label">
                              Remover pasta
                            </span>
                          </button>
                        </div>
                      )}
                    </div>

                    <div
                      className={
                        ws.enabled
                          ? "cg-collapse cg-collapse--open"
                          : "cg-collapse"
                      }
                      aria-hidden={!ws.enabled}
                    >
                      <div className="cg-collapse__inner">
                        <div className="ws-tree-children">
                        {wsChats.length === 0 ? (
                          <div className="ws-tree-empty">
                            Nenhum chat iniciado
                          </div>
                        ) : (
                          wsChats.map((chat) => {
                            const isChatSelected = chat.id === selectedChatId;
                            const isChatActive = chat.status === "active";
                            const chatMenuOpen =
                              renderedTreeMenu?.kind === "chat" &&
                              renderedTreeMenu.id === chat.id;
                            const chatMenuClosing =
                              chatMenuOpen && treeMenuClosing;
                            const isRenaming = renamingChat?.id === chat.id;

                            return (
                              <div
                                key={chat.id}
                                className={[
                                  "ws-tree-turn",
                                  isChatSelected ? "ws-tree-turn--active" : "",
                                  isChatActive ? "ws-tree-turn--live" : "",
                                  chatMenuOpen ? "ws-tree-turn--menu-open" : "",
                                ]
                                  .filter(Boolean)
                                  .join(" ")}
                                onContextMenu={(e) => {
                                  e.preventDefault();
                                  e.stopPropagation();
                                  setTreeMenu({ kind: "chat", id: chat.id });
                                }}
                              >
                                {isRenaming ? (
                                  <form
                                    className="ws-tree-rename-form"
                                    onSubmit={(e) => {
                                      e.preventDefault();
                                      submitRename(true);
                                    }}
                                  >
                                    <input
                                      ref={renameInputRef}
                                      type="text"
                                      className={
                                        renameShake
                                          ? "ws-tree-rename-input cg-shake"
                                          : "ws-tree-rename-input"
                                      }
                                      value={renamingChat.value}
                                      autoFocus
                                      onChange={(e) => {
                                        if (renameShake) setRenameShake(false);
                                        setRenamingChat({
                                          id: chat.id,
                                          value: e.target.value,
                                        });
                                      }}
                                      onAnimationEnd={() =>
                                        setRenameShake(false)
                                      }
                                      onBlur={() => submitRename(false)}
                                      onKeyDown={(e) => {
                                        if (e.key === "Escape") {
                                          e.preventDefault();
                                          setRenameShake(false);
                                          setRenamingChat(null);
                                        }
                                      }}
                                    />
                                  </form>
                                ) : (
                                  <button
                                    type="button"
                                    className="ws-tree-turn__btn"
                                    title={chat.title}
                                    onClick={() => {
                                      onSelectChat(chat.id, ws.id);
                                      onCloseMobile();
                                    }}
                                  >
                                    <span className="ws-tree-turn__label">
                                      {chat.title}
                                    </span>
                                    {!isChatActive && (
                                      <span className="ws-tree-turn__age">
                                        {formatRelativeTurnTime(chat.started_at)}
                                      </span>
                                    )}
                                  </button>
                                )}

                                <div className="ws-tree-turn__trailing">
                                  {isChatActive && (
                                    <span
                                      className="cg-loading-dots ws-tree-turn__live-dots"
                                      aria-label="Em execução"
                                    >
                                      <span className="cg-dot" />
                                      <span className="cg-dot" />
                                      <span className="cg-dot" />
                                    </span>
                                  )}

                                  <button
                                    type="button"
                                    className={
                                      chatMenuOpen || (isChatSelected && !isChatActive)
                                        ? "ws-tree-turn__grip ws-tree-turn__grip--visible"
                                        : "ws-tree-turn__grip"
                                    }
                                    aria-haspopup="menu"
                                    aria-expanded={chatMenuOpen}
                                    title="Mais opções"
                                    aria-label="Mais opções"
                                    onClick={() =>
                                      setTreeMenu((prev) =>
                                        prev?.kind === "chat" &&
                                        prev.id === chat.id
                                          ? null
                                          : { kind: "chat", id: chat.id },
                                      )
                                    }
                                  >
                                    <MoreHorizontal size={14} strokeWidth={1.85} aria-hidden="true" />
                                  </button>
                                </div>

                                {chatMenuOpen && (
                                  <div
                                    className="ws-tree-popover"
                                    role="menu"
                                    data-closing={
                                      chatMenuClosing ? "true" : undefined
                                    }
                                  >
                                    <button
                                      type="button"
                                      role="menuitem"
                                      className="window-menu-item"
                                      onClick={() => {
                                        setTreeMenu(null);
                                        onSelectChat(chat.id, ws.id);
                                        onCloseMobile();
                                      }}
                                    >
                                      <span className="window-menu-item__check">
                                        <Check size={12} strokeWidth={2} />
                                      </span>
                                      <span className="window-menu-item__label">
                                        Abrir linha do tempo
                                      </span>
                                    </button>
                                    <button
                                      type="button"
                                      role="menuitem"
                                      className="window-menu-item"
                                      onClick={() => {
                                        setTreeMenu(null);
                                        setRenamingChat({
                                          id: chat.id,
                                          value: chat.title,
                                        });
                                      }}
                                    >
                                      <span className="window-menu-item__check">
                                        <Pencil size={12} strokeWidth={1.8} />
                                      </span>
                                      <span className="window-menu-item__label">
                                        Renomear chat
                                      </span>
                                    </button>
                                    <button
                                      type="button"
                                      role="menuitem"
                                      className="window-menu-item"
                                      onClick={() => {
                                        setTreeMenu(null);
                                        onOpenDiff();
                                      }}
                                    >
                                      <span className="window-menu-item__check">
                                        <FileDiff size={12} strokeWidth={1.8} />
                                      </span>
                                      <span className="window-menu-item__label">
                                        Abrir alterações
                                      </span>
                                    </button>
                                    <div
                                      className="window-menu-sep"
                                      role="separator"
                                    />
                                    <button
                                      type="button"
                                      role="menuitem"
                                      className="window-menu-item ws-tree-popover__danger"
                                      disabled={busy}
                                      onClick={() => {
                                        setTreeMenu(null);
                                        onDeleteChat(chat.id);
                                      }}
                                    >
                                      <span className="window-menu-item__check">
                                        <Trash2 size={12} strokeWidth={1.8} />
                                      </span>
                                      <span className="window-menu-item__label">
                                        Excluir chat
                                      </span>
                                    </button>
                                  </div>
                                )}
                              </div>
                            );
                          })
                        )}
                        </div>
                      </div>
                    </div>
                  </div>
                );
              })
            )}
          </div>
        </div>

        <footer className="sidebar__footer">
          <button
            type="button"
            className="sidebar-footer-btn"
            onClick={() => {
              onOpenSettings();
              onCloseMobile();
            }}
          >
            <Settings size={14} strokeWidth={1.7} aria-hidden="true" />
            <span>Configurações</span>
          </button>
        </footer>
        </div>

        {desktopOpen && (
          <div
            role="separator"
            tabIndex={0}
            aria-orientation="vertical"
            aria-label="Redimensionar barra lateral esquerda"
            aria-valuemin={200}
            aria-valuemax={520}
            aria-valuenow={sidebarWidth}
            title="Arraste para redimensionar (duplo clique para restaurar)"
            className={
              resizing
                ? "panel-resize-handle panel-resize-handle--right panel-resize-handle--active"
                : "panel-resize-handle panel-resize-handle--right"
            }
            onPointerDown={onStartResize}
            onPointerMove={(e) => {
              const rect = e.currentTarget.getBoundingClientRect();
              const pct = ((e.clientY - rect.top) / Math.max(1, rect.height)) * 100;
              e.currentTarget.style.setProperty(
                "--resize-origin-y",
                `${Math.max(12, Math.min(88, pct)).toFixed(1)}%`,
              );
            }}
            onPointerEnter={(e) => {
              const rect = e.currentTarget.getBoundingClientRect();
              const pct = ((e.clientY - rect.top) / Math.max(1, rect.height)) * 100;
              e.currentTarget.style.setProperty(
                "--resize-origin-y",
                `${Math.max(12, Math.min(88, pct)).toFixed(1)}%`,
              );
            }}
            onDoubleClick={onResetWidth}
            onKeyDown={(e) => {
              if (e.key === "ArrowRight") {
                e.preventDefault();
                onStepResize(16);
              } else if (e.key === "ArrowLeft") {
                e.preventDefault();
                onStepResize(-16);
              } else if (e.key === "Home") {
                e.preventDefault();
                onResetWidth();
              }
            }}
          />
        )}
      </aside>
    </>
  );
}
