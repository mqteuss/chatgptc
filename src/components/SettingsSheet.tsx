import { useEffect, useRef, useState } from "react";
import {
  Check,
  CheckCircle2,
  Copy,
  Eye,
  EyeOff,
  FileDiff,
  Globe,
  HardDrive,
  KeyRound,
  Layers,
  Link2,
  Monitor,
  Moon,
  Palette,
  Play,
  Power,
  RefreshCw,
  Shield,
  SlidersHorizontal,
  Square,
  Sun,
  Terminal,
  Trash2,
  Type,
  X,
} from "lucide-react";
import { getMcpCredentials } from "../lib/bridge";
import { useAnimatedPresence } from "../lib/useAnimatedPresence";
import {
  ACCENT_COLOR_OPTIONS,
  FONT_FAMILY_OPTIONS,
  FONT_SIZE_OPTIONS,
  type UiAccentColor,
  type UiFontFamily,
  type UiFontSize,
  type UiSettings,
  type UiTheme,
} from "../lib/uiSettings";
import type {
  AppSnapshot,
  ApprovalMode,
  StorageCleanScope,
  StorageStats,
} from "../types";
import { SegmentedControl } from "./SegmentedControl";
import { SettingSelect } from "./SettingSelect";
import { Switch } from "./Switch";

interface SettingsSheetProps {
  open: boolean;
  isTauri: boolean;
  busy: boolean;
  snapshot: AppSnapshot;
  uiSettings: UiSettings;
  storageStats: StorageStats | null;
  storageBusy: boolean;
  onUpdateUiSettings: (patch: Partial<UiSettings>) => void;
  onToggleArmed: (armed: boolean) => void;
  onSelectMode: (mode: ApprovalMode) => void;
  onStartTunnel: () => void;
  onStopTunnel: () => void;
  onRegenerateToken: () => void;
  onRefreshStorage: () => void;
  onCleanStorage: (scope: StorageCleanScope) => void;
  onClose: () => void;
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb < 10 ? kb.toFixed(1) : Math.round(kb)} KB`;
  const mb = kb / 1024;
  if (mb < 1024) return `${mb < 10 ? mb.toFixed(1) : Math.round(mb)} MB`;
  return `${(mb / 1024).toFixed(2)} GB`;
}

const MODE_CHOICES: Array<{ mode: ApprovalMode; label: string }> = [
  { mode: "request_review", label: "Revisão" },
  { mode: "default", label: "Padrão" },
  { mode: "auto", label: "Auto" },
  { mode: "turbo", label: "Turbo" },
];

export function SettingsSheet({
  open,
  isTauri,
  busy,
  snapshot,
  uiSettings,
  storageStats,
  storageBusy,
  onUpdateUiSettings,
  onToggleArmed,
  onSelectMode,
  onStartTunnel,
  onStopTunnel,
  onRegenerateToken,
  onRefreshStorage,
  onCleanStorage,
  onClose,
}: SettingsSheetProps) {
  const closeRef = useRef<HTMLButtonElement>(null);
  const [showToken, setShowToken] = useState(false);
  const [revealedToken, setRevealedToken] = useState<string | null>(null);
  const [copiedField, setCopiedField] = useState<"url" | "tunnel" | "token" | null>(
    null,
  );
  const { mounted, closing } = useAnimatedPresence(open, 200);

  useEffect(() => {
    if (!open) {
      setShowToken(false);
      setRevealedToken(null);
      return;
    }

    closeRef.current?.focus();
    const handleKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", handleKey);
    return () => window.removeEventListener("keydown", handleKey);
  }, [open, onClose]);

  if (!mounted) return null;

  const copyCredential = async (field: "url" | "tunnel" | "token") => {
    try {
      const creds = await getMcpCredentials();
      const text =
        field === "tunnel"
          ? creds.mcp_url ?? ""
          : field === "url"
            ? creds.local_mcp_url
            : creds.capability_token;
      if (!text) return;
      await navigator.clipboard.writeText(text);
      setCopiedField(field);
      window.setTimeout(() => setCopiedField(null), 1600);
    } catch {
      setCopiedField(null);
    }
  };

  const toggleRevealToken = async () => {
    if (showToken) {
      setShowToken(false);
      setRevealedToken(null);
      return;
    }
    try {
      const creds = await getMcpCredentials();
      setRevealedToken(creds.capability_token);
      setShowToken(true);
    } catch {
      setShowToken(false);
      setRevealedToken(null);
    }
  };

  const maskedToken = snapshot.capability_token || "Não gerado";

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
        aria-labelledby="settings-sheet-title"
      >
        <header className="sheet-header">
          <div className="sheet-title-wrap">
            <h2 id="settings-sheet-title" className="sheet-title">
              Configurações
            </h2>
            <span className="tag">
              {uiSettings.theme === "light"
                ? "Claro"
                : uiSettings.theme === "system"
                  ? "Sistema"
                  : "Escuro"}
            </span>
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
            MCP 127.0.0.1:{snapshot.mcp_port}
          </span>
          <span className="runtime-pill">
            <Globe size={13} strokeWidth={1.7} aria-hidden="true" />
            Edge · {snapshot.edge_available ? "Pronto" : "Ausente"}
          </span>
          <span className="runtime-pill">
            cloudflared ·{" "}
            {snapshot.cloudflared_available ? "Pronto" : "Ausente"}
          </span>
        </div>

        <div className="sheet-scroll">
          <div className="sheet-section">
            <div className="sheet-group-label">Interface e conversa</div>
            <div className="cg-card-list cg-card-list--overflow">
              <div className="sheet-tool-row sheet-setting-row">
                <span className="sheet-tool-row__icon">
                  <Palette size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head">
                    <span className="tool-code">Tema visual</span>
                    <span className="tag">Aparência</span>
                  </div>
                  <div className="sheet-tool-row__desc">
                    Alterna entre tema escuro, claro ou preferência do Windows.
                  </div>
                </div>
                <SegmentedControl<UiTheme>
                  ariaLabel="Tema visual"
                  size="sm"
                  className="sheet-setting-control"
                  value={uiSettings.theme}
                  onChange={(theme) => onUpdateUiSettings({ theme })}
                  options={[
                    {
                      value: "dark",
                      label: (
                        <>
                          <Moon size={12} strokeWidth={1.8} />
                          Escuro
                        </>
                      ),
                    },
                    {
                      value: "light",
                      label: (
                        <>
                          <Sun size={12} strokeWidth={1.8} />
                          Claro
                        </>
                      ),
                    },
                    {
                      value: "system",
                      label: (
                        <>
                          <Monitor size={12} strokeWidth={1.8} />
                          Sistema
                        </>
                      ),
                    },
                  ]}
                />
              </div>

              <div className="sheet-tool-row sheet-setting-row">
                <span className="sheet-tool-row__icon">
                  <Layers size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head">
                    <span className="tool-code">Densidade do fluxo</span>
                    <span className="tag">Layout</span>
                  </div>
                  <div className="sheet-tool-row__desc">
                    Reduz espaçamento dos passos para exibir mais contexto na
                    tela.
                  </div>
                </div>
                <SegmentedControl<"default" | "compact">
                  ariaLabel="Densidade do fluxo"
                  size="sm"
                  className="sheet-setting-control"
                  value={uiSettings.compactTimeline ? "compact" : "default"}
                  onChange={(val) =>
                    onUpdateUiSettings({ compactTimeline: val === "compact" })
                  }
                  options={[
                    { value: "default", label: "Padrão" },
                    { value: "compact", label: "Compacto" },
                  ]}
                />
              </div>

              <div className="sheet-tool-row sheet-setting-row">
                <span className="sheet-tool-row__icon">
                  <Eye size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head">
                    <label htmlFor="setting-group-steps" className="tool-code">
                      Agrupar etapas do turno
                    </label>
                    <span className="tag">Conversa</span>
                  </div>
                  <div className="sheet-tool-row__desc">
                    Organiza os passos no bloco recolhível do Antigravity.
                  </div>
                </div>
                <Switch
                  id="setting-group-steps"
                  ariaLabel="Agrupar etapas do turno"
                  checked={uiSettings.groupReadSteps}
                  onChange={(checked) =>
                    onUpdateUiSettings({ groupReadSteps: checked })
                  }
                />
              </div>

              <div className="sheet-tool-row sheet-setting-row">
                <span className="sheet-tool-row__icon">
                  <Terminal size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head">
                    <label htmlFor="setting-auto-term" className="tool-code">
                      Auto-abrir Terminal
                    </label>
                    <span className="tag">Fluxo</span>
                  </div>
                  <div className="sheet-tool-row__desc">
                    Abre a gaveta inferior automaticamente quando o agente
                    inicia um PTY.
                  </div>
                </div>
                <Switch
                  id="setting-auto-term"
                  ariaLabel="Auto-abrir Terminal"
                  checked={uiSettings.autoOpenTerminal}
                  onChange={(checked) =>
                    onUpdateUiSettings({ autoOpenTerminal: checked })
                  }
                />
              </div>

              <div className="sheet-tool-row sheet-setting-row">
                <span className="sheet-tool-row__icon">
                  <FileDiff size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head">
                    <label htmlFor="setting-auto-diff" className="tool-code">
                      Auto-abrir Diff
                    </label>
                    <span className="tag">Fluxo</span>
                  </div>
                  <div className="sheet-tool-row__desc">
                    Abre a barra de alterações à direita quando arquivos forem
                    editados.
                  </div>
                </div>
                <Switch
                  id="setting-auto-diff"
                  ariaLabel="Auto-abrir Diff"
                  checked={uiSettings.autoOpenDiffOnEdit}
                  onChange={(checked) =>
                    onUpdateUiSettings({ autoOpenDiffOnEdit: checked })
                  }
                />
              </div>
              <div className="sheet-tool-row sheet-setting-row">
                <span className="sheet-tool-row__icon">
                  <Palette size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head">
                    <span className="tool-code">Cor de destaque</span>
                    <span className="tag">Ênfase</span>
                  </div>
                  <div className="sheet-tool-row__desc">
                    Define a cor de foco, seletores e interruptores ativos da
                    interface.
                  </div>
                </div>
                <SettingSelect<UiAccentColor>
                  id="setting-accent-color"
                  ariaLabel="Cor de destaque"
                  value={uiSettings.accentColor}
                  options={ACCENT_COLOR_OPTIONS.map((a) => ({
                    value: a.value,
                    label: a.label,
                    swatchColor: a.swatch,
                  }))}
                  onChange={(accentColor) => onUpdateUiSettings({ accentColor })}
                />
              </div>

              <div className="sheet-tool-row sheet-setting-row">
                <span className="sheet-tool-row__icon">
                  <Type size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head">
                    <span className="tool-code">Fonte da interface</span>
                  </div>
                  <div className="sheet-tool-row__desc">
                    Família tipográfica aplicada aos painéis e à timeline.
                  </div>
                </div>
                <SettingSelect<UiFontFamily>
                  id="setting-font-family"
                  ariaLabel="Fonte"
                  value={uiSettings.fontFamily}
                  options={FONT_FAMILY_OPTIONS.map((f) => ({
                    value: f.value,
                    label: f.label,
                    fontFamily: f.stack,
                  }))}
                  onChange={(fontFamily) => onUpdateUiSettings({ fontFamily })}
                />
              </div>

              <div className="sheet-tool-row sheet-setting-row">
                <span className="sheet-tool-row__icon">
                  <SlidersHorizontal size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head">
                    <span className="tool-code">Tamanho da fonte</span>
                  </div>
                  <div className="sheet-tool-row__desc">
                    Ajusta a escala de leitura em todo o aplicativo.
                  </div>
                </div>
                <SettingSelect<UiFontSize>
                  id="setting-font-size"
                  ariaLabel="Tamanho da fonte"
                  value={uiSettings.fontSize}
                  options={FONT_SIZE_OPTIONS.map((sz) => ({
                    value: sz,
                    label: `${sz}px`,
                  }))}
                  onChange={(fontSize) => onUpdateUiSettings({ fontSize })}
                />
              </div>
            </div>
          </div>

          <div className="sheet-section">
            <div className="sheet-group-label">Servidor MCP e segurança</div>
            <div className="cg-card-list cg-card-list--overflow">
              <div className="sheet-tool-row sheet-setting-row">
                <span className="sheet-tool-row__icon">
                  <Power size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head">
                    <span className="tool-code">Estado do servidor</span>
                    <span
                      className={snapshot.armed ? "tag tag--ok" : "tag tag--warn"}
                    >
                      {snapshot.armed ? "Ativo" : "Pausado"}
                    </span>
                  </div>
                  <div className="sheet-tool-row__desc">
                    Quando pausado, todas as chamadas MCP são bloqueadas
                    imediatamente.
                  </div>
                </div>
                <SegmentedControl<"armed" | "paused">
                  ariaLabel="Estado do servidor MCP"
                  size="sm"
                  className="sheet-setting-control"
                  value={snapshot.armed ? "armed" : "paused"}
                  onChange={(val) => onToggleArmed(val === "armed")}
                  options={[
                    { value: "armed", label: "Ativo", disabled: busy },
                    { value: "paused", label: "Pausado", disabled: busy },
                  ]}
                />
              </div>

              <div className="sheet-tool-row sheet-setting-row">
                <span className="sheet-tool-row__icon">
                  <Globe size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head">
                    <span className="tool-code">Túnel Cloudflare</span>
                    <span
                      className={
                        snapshot.tunnel.status === "connected"
                          ? "tag tag--ok"
                          : snapshot.tunnel.status === "error"
                            ? "tag tag--danger"
                            : snapshot.tunnel.status === "starting"
                              ? "tag tag--warn"
                              : "tag"
                      }
                    >
                      {snapshot.tunnel.status === "connected"
                        ? "Conectado"
                        : snapshot.tunnel.status === "starting"
                          ? "Conectando"
                          : snapshot.tunnel.status === "error"
                            ? "Erro"
                            : "Desligado"}
                    </span>
                  </div>
                  <div className="sheet-tool-row__desc mono">
                    {snapshot.tunnel.mcp_url
                      ? snapshot.tunnel.mcp_url
                      : snapshot.tunnel.error_message
                        ? snapshot.tunnel.error_message
                        : isTauri && !snapshot.cloudflared_available
                          ? "cloudflared não encontrado no sistema"
                          : "Expondo endpoint HTTPS público para o ChatGPT Web."}
                  </div>
                </div>
                <div className="sheet-setting-btns">
                  {snapshot.tunnel.mcp_url && (
                    <button
                      type="button"
                      className="pill-btn pill-btn--secondary pill-btn--xs"
                      onClick={() => void copyCredential("tunnel")}
                    >
                      {copiedField === "tunnel" ? (
                        <>
                          <Check size={12} strokeWidth={2.2} className="ok-ink" />
                          Copiada
                        </>
                      ) : (
                        <>
                          <Copy size={12} strokeWidth={1.7} />
                          Copiar
                        </>
                      )}
                    </button>
                  )}
                  {snapshot.tunnel.status === "connected" ||
                  snapshot.tunnel.status === "starting" ? (
                    <button
                      type="button"
                      className="pill-btn pill-btn--ghost pill-btn--xs"
                      disabled={busy}
                      onClick={onStopTunnel}
                    >
                      <Square size={10} strokeWidth={2} />
                      Parar
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="pill-btn pill-btn--primary pill-btn--xs"
                      disabled={busy}
                      onClick={onStartTunnel}
                    >
                      <Play size={10} strokeWidth={2} />
                      Iniciar
                    </button>
                  )}
                </div>
              </div>

              <div className="sheet-tool-row sheet-setting-row sheet-setting-row--stack">
                <span className="sheet-tool-row__icon">
                  <Shield size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head">
                    <span className="tool-code">Política de aprovação</span>
                    <span className="tag">Segurança</span>
                  </div>
                  <div className="sheet-tool-row__desc">
                    Define quando comandos e edições pedem confirmação manual.
                  </div>
                  <SegmentedControl<ApprovalMode>
                    ariaLabel="Política de aprovação"
                    size="sm"
                    value={snapshot.approval_mode}
                    onChange={onSelectMode}
                    options={MODE_CHOICES.map((opt) => ({
                      value: opt.mode,
                      label: opt.label,
                      disabled: busy,
                    }))}
                  />
                </div>
              </div>

              <div className="sheet-tool-row sheet-setting-row">
                <span className="sheet-tool-row__icon">
                  <Link2 size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head">
                    <span className="tool-code">Endpoint MCP local</span>
                    <span className="tag">HTTP</span>
                  </div>
                  <div className="sheet-tool-row__desc mono">
                    {snapshot.tunnel.local_mcp_url}
                  </div>
                </div>
                <button
                  type="button"
                  className="pill-btn pill-btn--secondary pill-btn--xs"
                  onClick={() => void copyCredential("url")}
                >
                  {copiedField === "url" ? (
                    <>
                      <Check size={12} strokeWidth={2.2} className="ok-ink" />
                      Copiado
                    </>
                  ) : (
                    <>
                      <Copy size={12} strokeWidth={1.7} />
                      Copiar
                    </>
                  )}
                </button>
              </div>

              <div className="sheet-tool-row sheet-setting-row">
                <span className="sheet-tool-row__icon">
                  <KeyRound size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head">
                    <span className="tool-code">Token de acesso</span>
                    <span className="tag">Credencial</span>
                  </div>
                  <div className="sheet-tool-row__desc mono">
                    {showToken && revealedToken ? revealedToken : maskedToken}
                  </div>
                </div>
                <div className="sheet-setting-btns">
                  <button
                    type="button"
                    className="icon-btn icon-btn--xs"
                    disabled={!snapshot.capability_token}
                    onClick={() => void toggleRevealToken()}
                    title={showToken ? "Ocultar token" : "Mostrar token"}
                    aria-label={showToken ? "Ocultar token" : "Mostrar token"}
                  >
                    {showToken ? (
                      <EyeOff size={13} strokeWidth={1.7} />
                    ) : (
                      <Eye size={13} strokeWidth={1.7} />
                    )}
                  </button>
                  <button
                    type="button"
                    className="icon-btn icon-btn--xs"
                    disabled={!snapshot.capability_token}
                    onClick={() => void copyCredential("token")}
                    title="Copiar token"
                    aria-label="Copiar token"
                  >
                    {copiedField === "token" ? (
                      <Check size={13} strokeWidth={2.2} className="ok-ink" />
                    ) : (
                      <Copy size={13} strokeWidth={1.7} />
                    )}
                  </button>
                  <button
                    type="button"
                    className="pill-btn pill-btn--secondary pill-btn--xs"
                    disabled={busy || !isTauri}
                    onClick={onRegenerateToken}
                    title="Rotacionar token MCP"
                  >
                    <RefreshCw size={12} strokeWidth={1.8} />
                    Rotacionar
                  </button>
                </div>
              </div>
            </div>
          </div>

          <div className="sheet-section">
            <div className="sheet-group-label storage-section-head">
              <span>Armazenamento e resíduos</span>
              <span className="tag">
                {formatBytes(
                  (storageStats?.db_bytes ?? 0) +
                    (storageStats?.temp_bytes ?? 0),
                )}
              </span>
            </div>
            <div className="cg-card-list">
              <div className="sheet-tool-row sheet-setting-row sheet-setting-row--stack">
                <span className="sheet-tool-row__icon">
                  <HardDrive size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head storage-head">
                    <div className="storage-head__titles">
                      <span className="tool-code">Uso local do aplicativo</span>
                      {(storageStats?.temp_dir_count ?? 0) +
                        (storageStats?.resolved_approvals_count ?? 0) +
                        (storageStats?.finished_pty_count ?? 0) ===
                      0 ? (
                        <span className="tag tag--ok">Otimizado</span>
                      ) : (
                        <span className="tag tag--warn">Resíduos ativos</span>
                      )}
                    </div>
                    <button
                      type="button"
                      className="pill-btn pill-btn--ghost pill-btn--xs"
                      disabled={!isTauri || storageBusy}
                      onClick={onRefreshStorage}
                      title="Recalcular uso de armazenamento"
                    >
                      <RefreshCw
                        size={12}
                        strokeWidth={1.8}
                        className={storageBusy ? "cg-spin-icon" : undefined}
                      />
                      Atualizar
                    </button>
                  </div>

                  {(() => {
                    const dbBytes = storageStats?.db_bytes ?? 0;
                    const tempBytes = storageStats?.temp_bytes ?? 0;
                    const totalBytes = dbBytes + tempBytes;
                    const dbPct =
                      totalBytes > 0 ? Math.round((dbBytes / totalBytes) * 100) : 0;
                    const tempPct = totalBytes > 0 ? 100 - dbPct : 0;

                    const chatTotal =
                      storageStats?.chat_count ?? snapshot.chat_sessions.length;
                    const completedChats =
                      storageStats?.completed_chat_count ?? 0;
                    const activeChats = Math.max(0, chatTotal - completedChats);
                    const auditCount =
                      storageStats?.audit_count ?? snapshot.audit_total_count;
                    const tempDirs = storageStats?.temp_dir_count ?? 0;
                    const wasteItems =
                      (storageStats?.resolved_approvals_count ?? 0) +
                      (storageStats?.finished_pty_count ?? 0) +
                      tempDirs;

                    // SVG ring geometry (r = 36 => circumference ≈ 226.19)
                    const radius = 36;
                    const circ = 2 * Math.PI * radius;
                    const dbArc = totalBytes > 0 ? (dbBytes / totalBytes) * circ : 0;
                    const tempArc =
                      totalBytes > 0 ? (tempBytes / totalBytes) * circ : 0;

                    const activeChatRatio =
                      chatTotal > 0 ? (activeChats / chatTotal) * 100 : 0;
                    const completedChatRatio =
                      chatTotal > 0 ? (completedChats / chatTotal) * 100 : 0;
                    const auditFillRatio =
                      auditCount > 0
                        ? Math.min(100, Math.max(12, (auditCount / Math.max(50, auditCount)) * 100))
                        : 0;
                    const wasteFillRatio =
                      wasteItems > 0 ? Math.min(100, Math.max(14, wasteItems * 12)) : 0;

                    return (
                      <div
                        className="storage-dashboard"
                        aria-label="Gráfico de uso local do aplicativo"
                      >
                        <div className="storage-bar-wrap">
                          <div className="storage-bar" role="img" aria-label={`Banco ${dbPct}%, Temporários ${tempPct}%`}>
                            {dbBytes > 0 && (
                              <span
                                className="storage-bar__seg storage-bar__seg--db"
                                style={{ width: `${Math.max(dbPct, tempBytes > 0 ? 4 : 100)}%` }}
                              />
                            )}
                            {tempBytes > 0 && (
                              <span
                                className="storage-bar__seg storage-bar__seg--temp"
                                style={{ width: `${Math.max(tempPct, dbBytes > 0 ? 4 : 100)}%` }}
                              />
                            )}
                          </div>
                          <div className="storage-bar-legend">
                            <span className="storage-legend-item">
                              <span className="storage-dot storage-dot--db" aria-hidden="true" />
                              Banco SQLite · {formatBytes(dbBytes)} ({dbPct}%)
                            </span>
                            <span className="storage-legend-item">
                              <span className="storage-dot storage-dot--temp" aria-hidden="true" />
                              Temp Edge · {formatBytes(tempBytes)} ({tempPct}%)
                            </span>
                          </div>
                        </div>

                        <div className="storage-visuals">
                          <div className="storage-donut-card">
                            <div className="storage-donut-wrap">
                              <svg
                                className="storage-donut-svg"
                                viewBox="0 0 96 96"
                                aria-hidden="true"
                              >
                                <circle
                                  className="storage-donut-track"
                                  cx="48"
                                  cy="48"
                                  r={radius}
                                />
                                {tempArc > 0 && (
                                  <circle
                                    className="storage-donut-seg storage-donut-seg--temp"
                                    cx="48"
                                    cy="48"
                                    r={radius}
                                    strokeDasharray={`${tempArc} ${circ}`}
                                    strokeDashoffset={-dbArc}
                                  />
                                )}
                                {dbArc > 0 && (
                                  <circle
                                    className="storage-donut-seg storage-donut-seg--db"
                                    cx="48"
                                    cy="48"
                                    r={radius}
                                    strokeDasharray={`${dbArc} ${circ}`}
                                    strokeDashoffset={0}
                                  />
                                )}
                              </svg>
                              <div className="storage-donut-center">
                                <span className="storage-donut-center__val">
                                  {formatBytes(totalBytes)}
                                </span>
                                <span className="storage-donut-center__sub">
                                  em uso
                                </span>
                              </div>
                            </div>
                            <div className="storage-donut-meta">
                              <div className="storage-metric-line">
                                <span className="storage-dot storage-dot--db" aria-hidden="true" />
                                <span className="storage-metric-line__k">Dados</span>
                                <span className="storage-metric-line__v">
                                  {formatBytes(dbBytes)}
                                </span>
                              </div>
                              <div className="storage-metric-line">
                                <span className="storage-dot storage-dot--temp" aria-hidden="true" />
                                <span className="storage-metric-line__k">Cache</span>
                                <span className="storage-metric-line__v">
                                  {formatBytes(tempBytes)}
                                </span>
                              </div>
                              <div className="storage-metric-line">
                                <span className="storage-dot storage-dot--dirs" aria-hidden="true" />
                                <span className="storage-metric-line__k">Perfis</span>
                                <span className="storage-metric-line__v">
                                  {tempDirs} {tempDirs === 1 ? "dir" : "dirs"}
                                </span>
                              </div>
                            </div>
                          </div>

                          <div className="storage-bars-card storage-stats-grid" aria-label="Resumo de armazenamento local">
                            <div className="storage-mini-row">
                              <div className="storage-mini-row__head">
                                <span className="storage-mini-row__label">Conversas</span>
                                <span className="storage-mini-row__val">
                                  {activeChats} atv · {completedChats} concl.
                                </span>
                              </div>
                              <div className="storage-mini-track">
                                {activeChatRatio > 0 && (
                                  <span
                                    className="storage-mini-fill storage-mini-fill--db"
                                    style={{ width: `${activeChatRatio}%` }}
                                  />
                                )}
                                {completedChatRatio > 0 && (
                                  <span
                                    className="storage-mini-fill storage-mini-fill--muted"
                                    style={{ width: `${completedChatRatio}%` }}
                                  />
                                )}
                              </div>
                            </div>

                            <div className="storage-mini-row">
                              <div className="storage-mini-row__head">
                                <span className="storage-mini-row__label">Auditoria local</span>
                                <span className="storage-mini-row__val">
                                  {auditCount} {auditCount === 1 ? "evento" : "eventos"}
                                </span>
                              </div>
                              <div className="storage-mini-track">
                                {auditFillRatio > 0 && (
                                  <span
                                    className="storage-mini-fill storage-mini-fill--neutral"
                                    style={{ width: `${auditFillRatio}%` }}
                                  />
                                )}
                              </div>
                            </div>

                            <div className="storage-mini-row">
                              <div className="storage-mini-row__head">
                                <span className="storage-mini-row__label">Resíduos ativos</span>
                                <span className="storage-mini-row__val">
                                  {wasteItems === 0
                                    ? "Limpo"
                                    : `${wasteItems} ${wasteItems === 1 ? "item" : "itens"}`}
                                </span>
                              </div>
                              <div className="storage-mini-track">
                                {wasteFillRatio > 0 && (
                                  <span
                                    className="storage-mini-fill storage-mini-fill--temp"
                                    style={{ width: `${wasteFillRatio}%` }}
                                  />
                                )}
                              </div>
                            </div>
                          </div>
                        </div>
                      </div>
                    );
                  })()}
                </div>
              </div>

              <div className="sheet-tool-row sheet-setting-row">
                <span className="sheet-tool-row__icon">
                  <RefreshCw size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head">
                    <span className="tool-code">Limpar cache e temporários</span>
                    <span className="tag">Seguro</span>
                  </div>
                  <div className="sheet-tool-row__desc">
                    Remove perfis temporários de navegador inativos, aprovações
                    já resolvidas, terminais finalizados e compacta o banco
                    (VACUUM).
                  </div>
                </div>
                <button
                  type="button"
                  className="pill-btn pill-btn--secondary pill-btn--xs"
                  disabled={busy || storageBusy || !isTauri}
                  onClick={() => onCleanStorage("cache_and_temp")}
                >
                  Limpar resíduos
                </button>
              </div>

              <div className="sheet-tool-row sheet-setting-row">
                <span className="sheet-tool-row__icon">
                  <Trash2 size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head">
                    <span className="tool-code">Remover chats concluídos</span>
                    <span className="tag">
                      {storageStats?.completed_chat_count ?? 0}
                    </span>
                  </div>
                  <div className="sheet-tool-row__desc">
                    Exclui conversas já finalizadas e seus logs associados,
                    mantendo sessões ativas e pastas intactas.
                  </div>
                </div>
                <button
                  type="button"
                  className="pill-btn pill-btn--secondary pill-btn--xs"
                  disabled={
                    busy ||
                    storageBusy ||
                    !isTauri ||
                    (storageStats?.completed_chat_count ?? 0) === 0
                  }
                  onClick={() => onCleanStorage("completed_chats")}
                >
                  Limpar chats
                </button>
              </div>

              <div className="sheet-tool-row sheet-setting-row">
                <span className="sheet-tool-row__icon">
                  <Trash2 size={15} strokeWidth={1.7} aria-hidden="true" />
                </span>
                <div className="sheet-tool-row__content">
                  <div className="sheet-tool-row__head">
                    <span className="tool-code">Zerar todo o histórico</span>
                    <span className="tag">
                      {storageStats?.audit_count ?? snapshot.audit_total_count}
                    </span>
                  </div>
                  <div className="sheet-tool-row__desc">
                    Remove permanentemente todos os logs, chats, aprovações e
                    resíduos locais mantendo suas pastas autorizadas.
                  </div>
                </div>
                <button
                  type="button"
                  className="pill-btn pill-btn--danger pill-btn--xs"
                  disabled={
                    busy ||
                    storageBusy ||
                    !isTauri ||
                    ((storageStats?.audit_count ?? snapshot.audit_logs.length) ===
                      0 &&
                      (storageStats?.chat_count ?? snapshot.chat_sessions.length) ===
                        0)
                  }
                  onClick={() => onCleanStorage("all_history")}
                >
                  <Trash2 size={12} strokeWidth={1.8} />
                  Limpar tudo
                </button>
              </div>
            </div>
          </div>
        </div>
      </section>
    </div>
  );
}
