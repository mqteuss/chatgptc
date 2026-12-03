#![cfg_attr(test, allow(dead_code))]

mod browser_tool;
mod build_engine;
mod context_engine;
mod db;
mod desktop_tool;
mod diagnostics;
mod fs_tools;
mod git_engine;
mod job_object;
mod mcp_server;
mod models;
mod patch;
mod pty_manager;
mod roblox_mcp;
mod security;
mod snapshots;
mod state;
mod tool_cache;
mod tunnel;

#[cfg(not(test))]
mod tauri_shell {
    use std::net::TcpListener;
    use std::path::Path;
    use std::sync::Arc;

    use tauri::{
        AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder, WindowEvent,
        menu::{Menu, MenuItem},
        tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    };
    use tokio_util::sync::CancellationToken;

    use crate::browser_tool::PreviewStore;
    use crate::db::Database;
    use crate::desktop_tool::{DesktopControlTracker, start_escape_hotkey_monitor};
    use crate::fs_tools::{canonical_folder_display, collect_workspace_diff};
    use crate::mcp_server;
    use crate::models::{
        AppSnapshot, ApprovalMode, AuditLogPage, CleanStorageResult, McpCredentials, StorageStats,
        WorkspaceDiffSnapshot,
    };
    use crate::pty_manager::PtyManager;
    use crate::roblox_mcp::RobloxMcpBridge;
    use crate::security::ApprovalHub;
    use crate::state::AppCore;
    use crate::tool_cache::ToolCache;
    use crate::tunnel::TunnelManager;

    pub struct ManagedApp {
    pub core: Arc<AppCore>,
    pub cancel: CancellationToken,
}

fn ensure_main_window(window: &tauri::WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("Operacao administrativa permitida apenas na janela principal.".to_string());
    }
    Ok(())
}

#[tauri::command]
async fn get_app_snapshot(state: State<'_, ManagedApp>) -> Result<AppSnapshot, String> {
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_mcp_credentials(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
) -> Result<McpCredentials, String> {
    ensure_main_window(&window)?;
    state.core.credentials().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn add_workspace_folder(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
    path: String,
) -> Result<AppSnapshot, String> {
    ensure_main_window(&window)?;
    let p = Path::new(&path);
    if !p.exists() || !p.is_dir() {
        return Err("O caminho selecionado nao e uma pasta valida.".to_string());
    }
    let canon = canonical_folder_display(p).map_err(|e| e.to_string())?;
    let name = Path::new(&canon)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| canon.clone());
    state
        .core
        .db
        .add_workspace(&canon, &name)
        .map_err(|e| e.to_string())?;
    state.core.cache.bump_workspace(None);
    state.core.notify_ui();
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn toggle_workspace_folder(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
    id: i64,
    enabled: bool,
) -> Result<AppSnapshot, String> {
    ensure_main_window(&window)?;
    state
        .core
        .db
        .toggle_workspace(id, enabled)
        .map_err(|e| e.to_string())?;
    state.core.cache.bump_workspace(None);
    state.core.notify_ui();
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_active_workspace_folder(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
    id: i64,
) -> Result<AppSnapshot, String> {
    ensure_main_window(&window)?;
    state
        .core
        .db
        .set_active_workspace(id)
        .map_err(|e| e.to_string())?;
    state.core.cache.bump_workspace(None);
    state.core.notify_ui();
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn remove_workspace_folder(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
    id: i64,
) -> Result<AppSnapshot, String> {
    ensure_main_window(&window)?;
    state
        .core
        .db
        .remove_workspace(id)
        .map_err(|e| e.to_string())?;
    state.core.cache.bump_workspace(None);
    state.core.notify_ui();
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_approval_mode(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
    mode: ApprovalMode,
) -> Result<AppSnapshot, String> {
    ensure_main_window(&window)?;
    state
        .core
        .db
        .set_setting("approval_mode", mode.as_str())
        .map_err(|e| e.to_string())?;
    state.core.notify_ui();
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_armed(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
    armed: bool,
) -> Result<AppSnapshot, String> {
    ensure_main_window(&window)?;
    state
        .core
        .db
        .set_setting("armed", if armed { "true" } else { "false" })
        .map_err(|e| e.to_string())?;
    state.core.notify_ui();
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn start_tunnel(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
) -> Result<AppSnapshot, String> {
    ensure_main_window(&window)?;
    let token = state
        .core
        .db
        .capability_token()
        .map_err(|e| e.to_string())?;
    state
        .core
        .tunnel
        .start(token)
        .await
        .map_err(|e| e.to_string())?;
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn stop_tunnel(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
) -> Result<AppSnapshot, String> {
    ensure_main_window(&window)?;
    state.core.tunnel.stop().await;
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn regenerate_capability_token(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
) -> Result<AppSnapshot, String> {
    ensure_main_window(&window)?;
    let new_token = state
        .core
        .db
        .regenerate_capability_token()
        .map_err(|e| e.to_string())?;
    state.core.tunnel.update_token(&new_token).await;
    state.core.previews.clear().await;
    state.core.notify_ui();
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn resolve_approval(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
    id: i64,
    approved: bool,
    remember_prefix: Option<bool>,
) -> Result<AppSnapshot, String> {
    ensure_main_window(&window)?;
    let resolved_opt = state
        .core
        .db
        .resolve_approval(id, approved)
        .map_err(|e| e.to_string())?;
    if let Some(item) = resolved_opt {
        if approved && remember_prefix.unwrap_or(false)
            && item.status == "approved"
            && (item.tool_name == "exec_command" || item.tool_name == "project_ops")
            && item.risk_level != "high"
        {
            if let Some(cmd) =
                crate::mcp_server::extract_exec_command_from_detail_json(&item.detail_json)
            {
                if let Some(prefix) = crate::security::extract_command_prefix(&cmd) {
                    let _ = state.core.db.add_approved_prefix(&prefix);
                }
            }
        }
        state.core.approvals.notify_resolution(id, approved).await;
    }
    state.core.notify_ui();
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn revert_turn_changes(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
    turn_id: i64,
) -> Result<AppSnapshot, String> {
    ensure_main_window(&window)?;
    let core = Arc::clone(&state.core);
    tokio::task::spawn_blocking(move || core.revert_turn_changes(turn_id))
        .await
        .map_err(|e| format!("Falha ao reverter turno: {e}"))?
        .map_err(|e| e.to_string())?;
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn kill_pty_session(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
    session_id: u64,
) -> Result<AppSnapshot, String> {
    ensure_main_window(&window)?;
    state
        .core
        .pty
        .kill_session(session_id)
        .await
        .map_err(|e| e.to_string())?;
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn clear_audit_history(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
) -> Result<AppSnapshot, String> {
    ensure_main_window(&window)?;
    let db = Arc::clone(&state.core.db);
    tokio::task::spawn_blocking(move || db.clear_audit_logs())
        .await
        .map_err(|e| format!("Falha ao limpar historico: {e}"))?
        .map_err(|e| e.to_string())?;
    state.core.cache.bump_workspace(None);
    state.core.notify_ui();
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn load_older_audit_logs(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
    before_id: i64,
    limit: Option<usize>,
) -> Result<AuditLogPage, String> {
    ensure_main_window(&window)?;
    let page_size = limit.unwrap_or(80).clamp(1, 200);
    state
        .core
        .db
        .list_audit_logs_before(before_id, page_size)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_workspace_diff(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
) -> Result<WorkspaceDiffSnapshot, String> {
    ensure_main_window(&window)?;
    let workspaces = state.core.db.list_workspaces().map_err(|e| e.to_string())?;
    collect_workspace_diff(&workspaces)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn stop_computer_use(state: State<'_, ManagedApp>) -> Result<AppSnapshot, String> {
    state.core.desktop.force_abort();
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn resume_computer_use(state: State<'_, ManagedApp>) -> Result<AppSnapshot, String> {
    state.core.desktop.clear_abort();
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn rename_chat_session(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
    chat_id: i64,
    title: String,
) -> Result<AppSnapshot, String> {
    ensure_main_window(&window)?;
    state
        .core
        .db
        .rename_chat_session(chat_id, &title)
        .map_err(|e| e.to_string())?;
    state.core.notify_ui();
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn delete_chat_session(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
    chat_id: i64,
) -> Result<AppSnapshot, String> {
    ensure_main_window(&window)?;
    state
        .core
        .db
        .delete_chat_session(chat_id)
        .map_err(|e| e.to_string())?;
    state.core.cache.bump_workspace(None);
    state.core.notify_ui();
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn clear_finished_pty_sessions(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
) -> Result<AppSnapshot, String> {
    ensure_main_window(&window)?;
    state.core.pty.clear_finished().await;
    state.core.snapshot().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_storage_stats(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
) -> Result<StorageStats, String> {
    ensure_main_window(&window)?;
    let finished_pty = state
        .core
        .pty
        .list_sessions()
        .await
        .into_iter()
        .filter(|s| !s.alive)
        .count();
    let db = Arc::clone(&state.core.db);
    tokio::task::spawn_blocking(move || db.storage_stats(finished_pty))
        .await
        .map_err(|e| format!("Falha ao consultar armazenamento: {e}"))?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn clean_app_storage(
    window: tauri::WebviewWindow,
    state: State<'_, ManagedApp>,
    scope: String,
) -> Result<CleanStorageResult, String> {
    ensure_main_window(&window)?;
    state.core.pty.clear_finished().await;
    let db = Arc::clone(&state.core.db);
    let temp_root = std::env::temp_dir();
    let stats = tokio::task::spawn_blocking(move || -> anyhow::Result<StorageStats> {
        db.clean_storage_scope(&scope, &temp_root)?;
        db.storage_stats(0)
    })
    .await
    .map_err(|e| format!("Falha na limpeza: {e}"))?
    .map_err(|e| e.to_string())?;
    state.core.cache.bump_workspace(None);
    state.core.notify_ui();
    let snapshot = state.core.snapshot().await.map_err(|e| e.to_string())?;
    Ok(CleanStorageResult { stats, snapshot })
}

fn bind_mcp_listener() -> anyhow::Result<(TcpListener, u16)> {
    let listener = match TcpListener::bind("127.0.0.1:47921") {
        Ok(l) => l,
        Err(_) => TcpListener::bind("127.0.0.1:0")?,
    };
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    Ok((listener, port))
}

#[cfg(windows)]
fn configure_hud_window_noactivate(win: &tauri::WebviewWindow) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, SetWindowLongPtrW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };
    if let Ok(raw) = win.hwnd() {
        let hwnd = raw.0 as HWND;
        unsafe {
            let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(
                hwnd,
                GWL_EXSTYLE,
                cur | (WS_EX_NOACTIVATE as isize) | (WS_EX_TOOLWINDOW as isize),
            );
        }
    }
}

#[cfg(windows)]
fn set_hud_visible_noactivate(win: &tauri::WebviewWindow, visible: bool) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNOACTIVATE, ShowWindow};
    if let Ok(raw) = win.hwnd() {
        let hwnd = raw.0 as HWND;
        unsafe {
            ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }
}

fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let show_item = MenuItem::with_id(app, "show", "Abrir ChatGPT Code", true, None::<&str>)?;
    let toggle_arm = MenuItem::with_id(app, "toggle_arm", "Alternar Ativo/Pausado", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", "Encerrar", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show_item, &toggle_arm, &quit_item])?;

    let mut builder = TrayIconBuilder::new()
        .menu(&menu)
        .tooltip("ChatGPT Code")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
            "toggle_arm" => {
                let state = app.state::<ManagedApp>();
                let current = state.core.db.is_armed().unwrap_or(true);
                let _ = state
                    .core
                    .db
                    .set_setting("armed", if current { "false" } else { "true" });
                state.core.notify_ui();
            }
            "quit" => {
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let state = handle.state::<ManagedApp>();
                    state.cancel.cancel();
                    state.core.tunnel.stop().await;
                    state.core.pty.shutdown_all().await;
                    crate::browser_tool::global_browser_pool().shutdown().await;
                    state.core.roblox.shutdown().await;
                    handle.exit(0);
                });
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let app = tray.app_handle();
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    builder.build(app)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "chatgpt_code=info".into()),
        )
        .init();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let app_data_dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| std::env::temp_dir().join("chatgpt-code"));
            let db_path = app_data_dir.join("gpt_code.db");
            let db = Arc::new(Database::open(&db_path)?);
            if let Ok(rec) = crate::snapshots::recover_incomplete_transactions(&db) {
                if rec.recovered_transactions > 0 || !rec.conflicts.is_empty() {
                    tracing::warn!(
                        recovered = rec.recovered_transactions,
                        rolled_back_files = rec.rolled_back_files,
                        untouched_files = rec.untouched_files,
                        cleaned_temp_files = rec.cleaned_temp_files,
                        conflicts = rec.conflicts.len(),
                        "Recovered incomplete crash transactions on startup"
                    );
                }
            }
            let token = db.capability_token()?;
            let (std_listener, mcp_port) = bind_mcp_listener()?;

            let desktop = Arc::new(DesktopControlTracker::new(None));
            let app_handle = app.handle().clone();
            let hud_desktop = Arc::clone(&desktop);
            let last_hud_visible = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let emit_change: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                let st = hud_desktop.status();
                let prev = last_hud_visible.swap(st.active, std::sync::atomic::Ordering::AcqRel);
                if st.active != prev {
                    if let Some(hud) = app_handle.get_webview_window("computer-hud") {
                        #[cfg(windows)]
                        set_hud_visible_noactivate(&hud, st.active);
                        #[cfg(not(windows))]
                        {
                            if st.active {
                                let _ = hud.show();
                            } else {
                                let _ = hud.hide();
                            }
                        }
                    }
                }
                let _ = app_handle.emit("app-state-changed", ());
            });
            desktop.set_on_change(Some(Arc::clone(&emit_change)));

            let pty = Arc::new(PtyManager::new(Some(Arc::clone(&emit_change))));
            pty.attach_db(Arc::clone(&db));
            let reaped = tauri::async_runtime::block_on(pty.cleanup_orphans());
            if reaped > 0 {
                tracing::warn!(reaped, "Reaped orphaned background processes from previous run");
            }
            let tunnel = Arc::new(TunnelManager::new(
                mcp_port,
                &token,
                Arc::clone(&emit_change),
            ));

            tauri::async_runtime::block_on(tunnel.mark_starting());

            let core = Arc::new(AppCore {
                db,
                approvals: Arc::new(ApprovalHub::new()),
                pty,
                tunnel,
                previews: Arc::new(PreviewStore::new()),
                desktop: Arc::clone(&desktop),
                cache: Arc::new(ToolCache::new()),
                diagnostics: Arc::new(crate::diagnostics::DiagnosticsTracker::new()),
                roblox: Arc::new(RobloxMcpBridge::new()),
                tx_lock: Arc::new(std::sync::Mutex::new(())),
                mcp_port,
                emit_change,
            });

            if app.get_webview_window("computer-hud").is_none() {
                let mut hud_builder = WebviewWindowBuilder::new(
                    app,
                    "computer-hud",
                    WebviewUrl::App("index.html?view=computer-hud".into()),
                )
                .title("Computer Use")
                .inner_size(412.0, 52.0)
                .decorations(false)
                .transparent(true)
                .shadow(false)
                .resizable(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .focused(false)
                .visible(false);

                if let Ok(Some(mon)) = app.primary_monitor() {
                    let scale = mon.scale_factor();
                    let logical_w = (mon.size().width as f64) / scale;
                    let logical_x =
                        (mon.position().x as f64) / scale + ((logical_w - 412.0) / 2.0).max(0.0);
                    let logical_y = (mon.position().y as f64) / scale + 14.0;
                    hud_builder = hud_builder.position(logical_x, logical_y);
                }
                if let Ok(hud) = hud_builder.build() {
                    #[cfg(windows)]
                    configure_hud_window_noactivate(&hud);
                }
            }

            let cancel = CancellationToken::new();
            let tokio_listener = tauri::async_runtime::block_on(async move {
                tokio::net::TcpListener::from_std(std_listener)
            })?;
            let server_core = Arc::clone(&core);
            let server_cancel = cancel.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = mcp_server::start_http_server_with_listener(
                    server_core,
                    tokio_listener,
                    server_cancel,
                )
                .await
                {
                    tracing::error!("Erro no servidor MCP HTTP: {e}");
                }
            });

            // Auto-start Cloudflare Quick Tunnel right on boot so the splash screen lifts once connected.
            let boot_tunnel = Arc::clone(&core.tunnel);
            let boot_token = token.clone();
            tauri::async_runtime::spawn(async move {
                let _ = boot_tunnel.start(boot_token).await;
            });

            start_escape_hotkey_monitor(Arc::clone(&desktop));

            let expiry_desktop = Arc::clone(&desktop);
            let expiry_cancel = cancel.clone();
            tauri::async_runtime::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
                loop {
                    tokio::select! {
                        _ = expiry_cancel.cancelled() => break,
                        _ = interval.tick() => {
                            let _ = expiry_desktop.tick_expiry();
                        }
                    }
                }
            });

            app.manage(ManagedApp { core, cancel });
            setup_tray(app.handle())?;

            if let Some(main_win) = app.get_webview_window("main") {
                if let Some(icon) = app.default_window_icon().cloned() {
                    let _ = main_win.set_icon(icon);
                }
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                // Keep running quietly in Windows tray instead of dropping the Quick Tunnel URL.
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_app_snapshot,
            get_mcp_credentials,
            add_workspace_folder,
            toggle_workspace_folder,
            set_active_workspace_folder,
            remove_workspace_folder,
            set_approval_mode,
            set_armed,
            start_tunnel,
            stop_tunnel,
            regenerate_capability_token,
            resolve_approval,
            revert_turn_changes,
            kill_pty_session,
            clear_audit_history,
            load_older_audit_logs,
            get_workspace_diff,
            stop_computer_use,
            resume_computer_use,
            rename_chat_session,
            delete_chat_session,
            clear_finished_pty_sessions,
            get_storage_stats,
            clean_app_storage,
        ])
        .build(tauri::generate_context!())
        .expect("erro ao construir ChatGPT Code")
        .run(|app_handle, event| {
            if let tauri::RunEvent::Exit = event {
                if let Some(managed) = app_handle.try_state::<ManagedApp>() {
                    managed.cancel.cancel();
                    tauri::async_runtime::block_on(managed.core.pty.shutdown_all());
                }
            }
        });
    }
}

#[cfg(not(test))]
pub use tauri_shell::run;
