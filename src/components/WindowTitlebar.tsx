import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Check } from "lucide-react";
import { useKeyedAnimatedPresence } from "../lib/useAnimatedPresence";
import type { UiSettings } from "../lib/uiSettings";
import type { AppSnapshot } from "../types";

type MenuId = "chatgpt" | "workspace" | "view" | "window";

interface MenuItemSpec {
  id: string;
  label: string;
  checked?: boolean;
  disabled?: boolean;
  separatorBefore?: boolean;
  onSelect: () => void;
}

interface WindowTitlebarProps {
  isTauri: boolean;
  snapshot: AppSnapshot;
  sidebarOpen: boolean;
  diffOpen: boolean;
  terminalOpen: boolean;
  uiSettings: UiSettings;
  onToggleArmed: () => void;
  onOpenTools: () => void;
  onOpenSettings: () => void;
  onAddFolder: () => void;
  onSetActiveFolder: (id: number) => void;
  onToggleSidebar: () => void;
  onToggleDiff: () => void;
  onToggleTerminal: () => void;
  onCollapsePanels: () => void;
  onUpdateUiSettings: (patch: Partial<UiSettings>) => void;
}

export function WindowTitlebar({
  isTauri,
  snapshot,
  sidebarOpen,
  diffOpen,
  terminalOpen,
  uiSettings,
  onToggleArmed,
  onOpenTools,
  onOpenSettings,
  onAddFolder,
  onSetActiveFolder,
  onToggleSidebar,
  onToggleDiff,
  onToggleTerminal,
  onCollapsePanels,
  onUpdateUiSettings,
}: WindowTitlebarProps) {
  const [openMenu, setOpenMenu] = useState<MenuId | null>(null);
  const { renderedKey: renderedMenu, closing: menuClosing } =
    useKeyedAnimatedPresence(openMenu, 150);
  const [maximized, setMaximized] = useState(false);
  const menubarRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!isTauri) return;
    let active = true;
    let unlistenResize: (() => void) | null = null;
    const win = getCurrentWindow();

    win
      .isMaximized()
      .then((state) => {
        if (active) setMaximized(state);
      })
      .catch(() => {});

    win
      .onResized(() => {
        win
          .isMaximized()
          .then((state) => {
            if (active) setMaximized(state);
          })
          .catch(() => {});
      })
      .then((fn) => {
        if (!active) {
          fn();
        } else {
          unlistenResize = fn;
        }
      })
      .catch(() => {});

    return () => {
      active = false;
      if (unlistenResize) unlistenResize();
    };
  }, [isTauri]);

  useEffect(() => {
    if (!openMenu) return;
    const onPointerDown = (ev: MouseEvent) => {
      if (
        menubarRef.current &&
        !menubarRef.current.contains(ev.target as Node)
      ) {
        setOpenMenu(null);
      }
    };
    const onKeyDown = (ev: KeyboardEvent) => {
      if (ev.key === "Escape") {
        setOpenMenu(null);
      }
    };
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [openMenu]);

  const handleMinimize = useCallback(() => {
    if (!isTauri) return;
    void getCurrentWindow().minimize();
  }, [isTauri]);

  const handleToggleMaximize = useCallback(() => {
    if (!isTauri) return;
    void getCurrentWindow()
      .toggleMaximize()
      .then(() => getCurrentWindow().isMaximized())
      .then(setMaximized)
      .catch(() => {});
  }, [isTauri]);

  const handleClose = useCallback(() => {
    if (!isTauri) return;
    void getCurrentWindow().close();
  }, [isTauri]);

  const menus = useMemo<
    Array<{ id: MenuId; label: string; items: MenuItemSpec[] }>
  >(() => {
    const enabledWorkspaces = snapshot.workspaces.filter((w) => w.enabled);

    return [
      {
        id: "chatgpt",
        label: "ChatGPT",
        items: [
          {
            id: "armed",
            label: snapshot.armed ? "Pausar servidor MCP" : "Ativar servidor MCP",
            checked: snapshot.armed,
            onSelect: onToggleArmed,
          },
          {
            id: "tools",
            label: `Ferramentas MCP (${snapshot.tools.length})`,
            onSelect: onOpenTools,
          },
          {
            id: "settings",
            label: "Configurações",
            onSelect: onOpenSettings,
          },
          {
            id: "hide-tray",
            label: "Ocultar na bandeja",
            separatorBefore: true,
            disabled: !isTauri,
            onSelect: handleClose,
          },
        ],
      },
      {
        id: "workspace",
        label: "Workspace",
        items: [
          {
            id: "add-folder",
            label: "Autorizar pasta...",
            disabled: !isTauri,
            onSelect: onAddFolder,
          },
          ...enabledWorkspaces.map((ws, idx) => ({
            id: `ws-${ws.id}`,
            label: ws.name,
            checked: ws.is_active,
            separatorBefore: idx === 0,
            onSelect: () => onSetActiveFolder(ws.id),
          })),
          {
            id: "open-diff",
            label: diffOpen ? "Recolher Diff Viewer" : "Abrir Diff Viewer",
            separatorBefore: true,
            onSelect: onToggleDiff,
          },
        ],
      },
      {
        id: "view",
        label: "Visualizar",
        items: [
          {
            id: "sidebar",
            label: "Barra lateral",
            checked: sidebarOpen,
            onSelect: onToggleSidebar,
          },
          {
            id: "diff",
            label: "Diff Viewer",
            checked: diffOpen,
            onSelect: onToggleDiff,
          },
          {
            id: "terminal",
            label: "Terminal",
            checked: terminalOpen,
            onSelect: onToggleTerminal,
          },
          {
            id: "theme",
            label:
              uiSettings.theme === "light"
                ? "Mudar para tema escuro"
                : "Mudar para tema claro",
            separatorBefore: true,
            onSelect: () =>
              onUpdateUiSettings({
                theme: uiSettings.theme === "light" ? "dark" : "light",
              }),
          },
          {
            id: "compact",
            label: "Modo compacto",
            checked: uiSettings.compactTimeline,
            onSelect: () =>
              onUpdateUiSettings({
                compactTimeline: !uiSettings.compactTimeline,
              }),
          },
        ],
      },
      {
        id: "window",
        label: "Janela",
        items: [
          {
            id: "minimize",
            label: "Minimizar",
            disabled: !isTauri,
            onSelect: handleMinimize,
          },
          {
            id: "maximize",
            label: maximized ? "Restaurar tamanho" : "Maximizar",
            disabled: !isTauri,
            onSelect: handleToggleMaximize,
          },
          {
            id: "collapse-all",
            label: "Recolher painéis laterais",
            separatorBefore: true,
            onSelect: onCollapsePanels,
          },
          {
            id: "tray",
            label: "Fechar para a bandeja",
            separatorBefore: true,
            disabled: !isTauri,
            onSelect: handleClose,
          },
        ],
      },
    ];
  }, [
    snapshot.armed,
    snapshot.tools.length,
    snapshot.workspaces,
    isTauri,
    sidebarOpen,
    diffOpen,
    terminalOpen,
    uiSettings.theme,
    uiSettings.compactTimeline,
    maximized,
    onToggleArmed,
    onOpenTools,
    onOpenSettings,
    onAddFolder,
    onSetActiveFolder,
    onToggleSidebar,
    onToggleDiff,
    onToggleTerminal,
    onCollapsePanels,
    onUpdateUiSettings,
    handleMinimize,
    handleToggleMaximize,
    handleClose,
  ]);

  return (
    <div className="window-titlebar" role="banner">
      <div className="window-titlebar__left" ref={menubarRef}>
        {menus.map((menu) => {
          const isOpen = openMenu === menu.id;
          const showPopover = renderedMenu === menu.id;
          const isClosing = showPopover && menuClosing;
          return (
            <div key={menu.id} className="window-menu-anchor">
              <button
                type="button"
                className={
                  isOpen
                    ? "window-titlebar__menu-btn window-titlebar__menu-btn--open"
                    : "window-titlebar__menu-btn"
                }
                aria-expanded={isOpen}
                aria-haspopup="menu"
                onClick={() => setOpenMenu((prev) => (prev === menu.id ? null : menu.id))}
                onMouseEnter={() => {
                  if (openMenu !== null && openMenu !== menu.id) {
                    setOpenMenu(menu.id);
                  }
                }}
              >
                {menu.label}
              </button>

              {showPopover && (
                <div
                  className="window-menu-popover"
                  role="menu"
                  aria-label={menu.label}
                  data-closing={isClosing ? "true" : undefined}
                >
                  {menu.items.map((item) => (
                    <div key={item.id}>
                      {item.separatorBefore && (
                        <div className="window-menu-sep" role="separator" />
                      )}
                      <button
                        type="button"
                        role="menuitem"
                        className="window-menu-item"
                        disabled={item.disabled}
                        onClick={() => {
                          setOpenMenu(null);
                          item.onSelect();
                        }}
                      >
                        <span className="window-menu-item__check" aria-hidden="true">
                          {item.checked ? (
                            <Check size={12} strokeWidth={2.2} />
                          ) : null}
                        </span>
                        <span className="window-menu-item__label">
                          {item.label}
                        </span>
                      </button>
                    </div>
                  ))}
                </div>
              )}
            </div>
          );
        })}
      </div>

      <div className="window-titlebar__drag" data-tauri-drag-region />

      <div className="window-titlebar__controls">
        <button
          type="button"
          className="window-caption-btn"
          onClick={handleMinimize}
          disabled={!isTauri}
          title="Minimizar"
          aria-label="Minimizar"
        >
          <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
            <path d="M1 5h8" stroke="currentColor" strokeWidth="1.15" />
          </svg>
        </button>

        <button
          type="button"
          className="window-caption-btn"
          onClick={handleToggleMaximize}
          disabled={!isTauri}
          title={maximized ? "Restaurar" : "Maximizar"}
          aria-label={maximized ? "Restaurar" : "Maximizar"}
        >
          {maximized ? (
            <svg width="10" height="10" viewBox="0 0 10 10" fill="none" aria-hidden="true">
              <path
                d="M3 1.5h5.5V7M1.5 3h5.5v5.5H1.5z"
                stroke="currentColor"
                strokeWidth="1.05"
              />
            </svg>
          ) : (
            <svg width="10" height="10" viewBox="0 0 10 10" fill="none" aria-hidden="true">
              <rect
                x="1.5"
                y="1.5"
                width="7"
                height="7"
                stroke="currentColor"
                strokeWidth="1.1"
              />
            </svg>
          )}
        </button>

        <button
          type="button"
          className="window-caption-btn window-caption-btn--close"
          onClick={handleClose}
          disabled={!isTauri}
          title="Fechar para a bandeja"
          aria-label="Fechar para a bandeja"
        >
          <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
            <path
              d="M1.5 1.5l7 7M8.5 1.5l-7 7"
              stroke="currentColor"
              strokeWidth="1.15"
              strokeLinecap="round"
            />
          </svg>
        </button>
      </div>
    </div>
  );
}
