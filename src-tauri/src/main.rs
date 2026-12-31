#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use sync_core::config::ConfigStore;
use sync_core::engine::SyncEngine;
use sync_core::gdrive_api::{build_http_client, run_google_oauth_loopback, test_proxy_connectivity};
use sync_core::logger::AppLogger;
use sync_core::paths::detect_local_paths;
use sync_core::types::{
    AppConfig, DetectedPaths, LogEntry, NetworkStatus, NotifyMode, SyncStateSnapshot,
    SyncStatusCode, UpdateCheckResult,
};
use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt as AutostartExt};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;

const TRAY_ID: &str = "main-tray";
const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/LesMeilleurs/wps-gdrive-sync/releases/latest";

#[cfg(target_os = "macos")]
const ICON_MAC_TEMPLATE: &[u8] = include_bytes!("../icons/trayTemplate@2x.png");
#[cfg(target_os = "macos")]
const ICON_MAC_TEMPLATE_PAUSED: &[u8] = include_bytes!("../icons/trayTemplate-paused.png");
#[cfg(not(target_os = "macos"))]
const ICON_WIN_IDLE: &[u8] = include_bytes!("../icons/tray-win.png");
#[cfg(not(target_os = "macos"))]
const ICON_WIN_SYNCING: &[u8] = include_bytes!("../icons/tray-syncing.png");
#[cfg(not(target_os = "macos"))]
const ICON_WIN_PAUSED: &[u8] = include_bytes!("../icons/tray-paused.png");
#[cfg(not(target_os = "macos"))]
const ICON_WIN_ERROR: &[u8] = include_bytes!("../icons/tray-error.png");

struct AppState {
    config_store: Arc<ConfigStore>,
    logger: Arc<AppLogger>,
    engine: Arc<SyncEngine>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppInfo {
    version: String,
    platform: String,
    arch: String,
    log_file_path: String,
    config_file_path: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CredentialsImportResult {
    client_id: String,
    client_secret: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OAuthCommandResult {
    ok: bool,
    email: Option<String>,
    error: Option<String>,
}

fn select_tray_icon(status: &SyncStatusCode) -> Image<'static> {
    #[cfg(target_os = "macos")]
    {
        let bytes = match status {
            SyncStatusCode::Paused | SyncStatusCode::PausedLowData => ICON_MAC_TEMPLATE_PAUSED,
            _ => ICON_MAC_TEMPLATE,
        };
        Image::from_bytes(bytes).expect("valid macOS Retina tray template PNG")
    }
    #[cfg(not(target_os = "macos"))]
    {
        let bytes = match status {
            SyncStatusCode::Syncing | SyncStatusCode::Scanning => ICON_WIN_SYNCING,
            SyncStatusCode::Paused
            | SyncStatusCode::PausedLowData
            | SyncStatusCode::AwaitingDeleteConfirm => ICON_WIN_PAUSED,
            SyncStatusCode::Error => ICON_WIN_ERROR,
            _ => ICON_WIN_IDLE,
        };
        Image::from_bytes(bytes).expect("valid tray PNG")
    }
}

fn show_main_window(app: &AppHandle, tab: Option<&str>) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        if let Some(t) = tab {
            let _ = win.emit("ui:navigate", t);
        }
    }
}

fn apply_dock_visibility(app: &AppHandle, hide_dock: bool) {
    #[cfg(target_os = "macos")]
    {
        let policy = if hide_dock {
            tauri::ActivationPolicy::Accessory
        } else {
            tauri::ActivationPolicy::Regular
        };
        let _ = app.set_activation_policy(policy);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, hide_dock);
    }
}

fn apply_autostart(app: &AppHandle, enabled: bool, logger: &AppLogger) {
    let mgr = app.autolaunch();
    let res = if enabled { mgr.enable() } else { mgr.disable() };
    match res {
        Ok(_) => logger.info(format!("开机自启动已设置为：{}", if enabled { "开启" } else { "关闭" })),
        Err(e) => logger.warn(format!("设置开机自启动失败：{e}")),
    }
}

fn build_tray_menu(
    app: &AppHandle,
    snapshot: &SyncStateSnapshot,
    sync_enabled: bool,
) -> tauri::Result<Menu<tauri::Wry>> {
    let short_status: String = snapshot.status_message.chars().take(40).collect();
    let status_item = MenuItem::with_id(app, "tray_status", short_status, false, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let open_item = MenuItem::with_id(
        app,
        "tray_open",
        "打开主界面（查看进度与详情）",
        true,
        None::<&str>,
    )?;
    let sync_now_item = MenuItem::with_id(
        app,
        "tray_sync_now",
        "立即同步",
        sync_enabled && snapshot.status != SyncStatusCode::Syncing,
        None::<&str>,
    )?;
    let toggle_sync_item = CheckMenuItem::with_id(
        app,
        "tray_toggle_sync",
        "开启实时同步",
        true,
        sync_enabled,
        None::<&str>,
    )?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let settings_item = MenuItem::with_id(app, "tray_settings", "设置...", true, None::<&str>)?;
    let logs_item = MenuItem::with_id(app, "tray_logs", "查看同步日志", true, None::<&str>)?;
    let sep3 = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, "tray_quit", "退出 WPS Drive Sync", true, None::<&str>)?;

    Menu::with_items(
        app,
        &[
            &status_item,
            &sep1,
            &open_item,
            &sync_now_item,
            &toggle_sync_item,
            &sep2,
            &settings_item,
            &logs_item,
            &sep3,
            &quit_item,
        ],
    )
}

fn update_tray(app: &AppHandle, snapshot: &SyncStateSnapshot, sync_enabled: bool) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_icon(Some(select_tray_icon(&snapshot.status)));
        #[cfg(target_os = "macos")]
        {
            let _ = tray.set_icon_as_template(true);
            let title = match snapshot.status {
                SyncStatusCode::Syncing => format!(" {}%", snapshot.progress.percent),
                SyncStatusCode::Scanning => " …".to_string(),
                SyncStatusCode::AwaitingDeleteConfirm => " !".to_string(),
                _ => String::new(),
            };
            let _ = tray.set_title(Some(title));
        }

        let tooltip = match snapshot.status {
            SyncStatusCode::Syncing => {
                format!("WPS Drive Sync — 同步中 ({}%)", snapshot.progress.percent)
            }
            SyncStatusCode::Scanning => "WPS Drive Sync — 正在扫描变更...".to_string(),
            SyncStatusCode::Paused => "WPS Drive Sync — 同步已暂停".to_string(),
            SyncStatusCode::PausedLowData => "WPS Drive Sync — 低数据模式已暂停".to_string(),
            SyncStatusCode::AwaitingDeleteConfirm => {
                "WPS Drive Sync — 等待确认大批量删除".to_string()
            }
            SyncStatusCode::Error => "WPS Drive Sync — 同步出错".to_string(),
            SyncStatusCode::Idle => "WPS Drive Sync — 已同步".to_string(),
            _ => "WPS Drive Sync".to_string(),
        };
        let _ = tray.set_tooltip(Some(tooltip));

        if let Ok(menu) = build_tray_menu(app, snapshot, sync_enabled) {
            let _ = tray.set_menu(Some(menu));
        }
    }
}

fn maybe_notify(app: &AppHandle, mode: &NotifyMode, is_alert: bool, title: &str, body: &str) {
    let should = match mode {
        NotifyMode::Off => false,
        NotifyMode::ErrorsAndWarnings => is_alert,
        NotifyMode::All => true,
    };
    if should {
        let _ = app.notification().builder().title(title).body(body).show();
    }
}

// ==================== IPC Commands ====================

#[tauri::command]
fn get_app_info(app: AppHandle, state: State<'_, AppState>) -> AppInfo {
    AppInfo {
        version: app.package_info().version.to_string(),
        platform: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        log_file_path: state.logger.file_path().to_string_lossy().to_string(),
        config_file_path: state
            .config_store
            .config_path()
            .to_string_lossy()
            .to_string(),
    }
}

#[tauri::command]
fn get_config(state: State<'_, AppState>) -> AppConfig {
    state.config_store.get()
}

#[tauri::command]
async fn save_config(
    app: AppHandle,
    state: State<'_, AppState>,
    config: AppConfig,
) -> Result<AppConfig, String> {
    let prev = state.config_store.get();
    let updated = state.config_store.replace(config)?;

    if updated.launch_at_login != prev.launch_at_login {
        apply_autostart(&app, updated.launch_at_login, &state.logger);
    }
    if updated.hide_dock_icon != prev.hide_dock_icon {
        apply_dock_visibility(&app, updated.hide_dock_icon);
    }

    state.logger.info(format!(
        "配置已保存：syncEnabled={}, lowDataSync={}, pairs={}, mode={:?}, deletePolicy={:?}",
        updated.sync_enabled,
        updated.sync_in_low_data_mode,
        updated.pairs.len(),
        updated.gdrive_mode,
        updated.delete_policy
    ));

    state.engine.reload_configuration(updated.sync_enabled).await;
    update_tray(&app, &state.engine.snapshot(), updated.sync_enabled);
    Ok(updated)
}

#[tauri::command]
fn get_sync_state(state: State<'_, AppState>) -> SyncStateSnapshot {
    state.engine.snapshot()
}

#[tauri::command]
async fn trigger_sync(state: State<'_, AppState>) -> Result<bool, String> {
    Ok(state.engine.sync_now("ui_manual").await)
}

#[tauri::command]
async fn approve_pending_delete(
    created_at: String,
    state: State<'_, AppState>,
    pair_id: String,
) -> Result<bool, String> {
    if state
        .engine
        .snapshot()
        .pending_delete
        .map(|pd| pd.created_at)
        != Some(created_at.clone())
    {
        return Err("清单已变化，请重新核对".into());
    }
    Ok(state
        .engine
        .approve_pending_delete(&pair_id, &created_at)
        .await)
}

#[tauri::command]
fn cancel_pending_delete(state: State<'_, AppState>) {
    state.engine.cancel_pending_delete();
}

#[tauri::command]
fn skip_pending_delete(state: State<'_, AppState>) {
    state.engine.skip_pending_delete();
}

#[tauri::command]
async fn pull_pending_delete(
    state: State<'_, AppState>,
    pair_id: String,
) -> Result<usize, String> {
    state.engine.pull_pending_delete(&pair_id).await
}

#[tauri::command]
fn refresh_network(state: State<'_, AppState>) -> NetworkStatus {
    state.engine.refresh_network()
}

#[tauri::command]
fn detect_paths() -> DetectedPaths {
    detect_local_paths()
}

#[tauri::command]
fn create_bridge_source(parent: String, name: String) -> Result<String, String> {
    sync_core::bridge::create_source(&parent, &name)
}

#[tauri::command]
async fn preview_bridge(
    config: AppConfig,
    id: String,
) -> Result<sync_core::bridge::Preview, String> {
    tokio::task::spawn_blocking(move || {
        sync_core::bridge::validate(&config)?;
        sync_core::bridge::preview(&sync_core::config::sanitize_config(config), &id)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn pick_directory(app: AppHandle, title: String) -> Result<Option<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title(&title)
        .pick_folder(move |folder| {
            let path = folder.and_then(|f| f.into_path().ok()).map(|p| p.to_string_lossy().to_string());
            let _ = tx.send(path);
        });
    rx.await.map_err(|_| "选择目录被取消".to_string())
}

#[tauri::command]
async fn import_google_credentials(
    app: AppHandle,
) -> Result<Option<CredentialsImportResult>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("选择 Google Cloud OAuth credentials.json")
        .add_filter("JSON", &["json"])
        .pick_file(move |file| {
            let path = file.and_then(|f| f.into_path().ok());
            let _ = tx.send(path);
        });

    let Some(path) = rx.await.map_err(|_| "文件选择取消".to_string())? else {
        return Ok(None);
    };
    let text = fs::read_to_string(&path).map_err(|e| format!("读取凭据文件失败: {e}"))?;
    let val: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("解析 JSON 失败: {e}"))?;
    let block = val.get("installed").or_else(|| val.get("web")).unwrap_or(&val);
    let client_id = block
        .get("client_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "文件中缺少 client_id".to_string())?
        .to_string();
    let client_secret = block
        .get("client_secret")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "文件中缺少 client_secret".to_string())?
        .to_string();

    Ok(Some(CredentialsImportResult {
        client_id,
        client_secret,
    }))
}

#[tauri::command]
async fn authorize_google(
    app: AppHandle,
    state: State<'_, AppState>,
    client_id: String,
    client_secret: String,
    proxy_url: String,
) -> Result<OAuthCommandResult, String> {
    state.logger.info("启动 Google Drive OAuth 2.0 浏览器授权...");
    let app_for_open = app.clone();
    match run_google_oauth_loopback(&client_id, &client_secret, &proxy_url, move |url| {
        app_for_open
            .opener()
            .open_url(url, None::<&str>)
            .map_err(|e| format!("无法打开浏览器: {e}"))
    })
    .await
    {
        Ok(res) => {
            let _ = state.config_store.update_with(|c| {
                c.gdrive_mode = sync_core::types::GDriveMode::GoogleApi;
                c.proxy_url = proxy_url.trim().to_string();
                c.google_api.client_id = client_id.trim().to_string();
                c.google_api.client_secret = client_secret.trim().to_string();
                c.google_api.refresh_token = res.refresh_token.clone();
                c.google_api.account_email = res.account_email.clone();
            });
            state
                .logger
                .info(format!("Google Drive API 授权成功：{}", res.account_email));
            state.engine.reload_configuration(true).await;
            Ok(OAuthCommandResult {
                ok: true,
                email: Some(res.account_email),
                error: None,
            })
        }
        Err(err) => {
            state.logger.error(format!("Google 授权失败：{err}"));
            Ok(OAuthCommandResult {
                ok: false,
                email: None,
                error: Some(err),
            })
        }
    }
}

#[tauri::command]
async fn disconnect_google(state: State<'_, AppState>) -> Result<AppConfig, String> {
    let updated = state.config_store.update_with(|c| {
        c.google_api.refresh_token.clear();
        c.google_api.account_email.clear();
    })?;
    state.logger.info("已断开 Google Drive API 账号授权。");
    state.engine.reload_configuration(false).await;
    Ok(updated)
}

#[tauri::command]
async fn test_proxy(proxy_url: String) -> Result<String, String> {
    test_proxy_connectivity(&proxy_url).await
}

#[tauri::command]
async fn export_config_file(app: AppHandle, state: State<'_, AppState>) -> Result<bool, String> {
    let json = state.config_store.export_json(false)?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("导出配置文件（不包含 OAuth 密钥）")
        .set_file_name("wps-drive-sync-config.json")
        .add_filter("JSON", &["json"])
        .save_file(move |file| {
            let path = file.and_then(|f| f.into_path().ok());
            let _ = tx.send(path);
        });
    let Some(path) = rx.await.map_err(|_| "取消导出".to_string())? else {
        return Ok(false);
    };
    fs::write(&path, json).map_err(|e| format!("写入导出文件失败: {e}"))?;
    state
        .logger
        .info(format!("已导出配置至：{}", path.display()));
    Ok(true)
}

#[tauri::command]
async fn import_config_file(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<AppConfig>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("导入 WPS Drive Sync 配置文件")
        .add_filter("JSON", &["json"])
        .pick_file(move |file| {
            let path = file.and_then(|f| f.into_path().ok());
            let _ = tx.send(path);
        });
    let Some(path) = rx.await.map_err(|_| "取消导入".to_string())? else {
        return Ok(None);
    };
    let raw = fs::read_to_string(&path).map_err(|e| format!("读取配置文件失败: {e}"))?;
    let updated = state.config_store.import_json(&raw)?;
    state
        .logger
        .info(format!("已从 {} 导入配置。", path.display()));
    state.engine.reload_configuration(updated.sync_enabled).await;
    Ok(Some(updated))
}

#[tauri::command]
fn get_logs(state: State<'_, AppState>, limit: Option<usize>) -> Vec<LogEntry> {
    state.logger.get_entries(limit.unwrap_or(500))
}

#[tauri::command]
fn clear_logs(state: State<'_, AppState>) {
    state.logger.clear();
    state.logger.info("日志已清空。");
}

#[tauri::command]
fn reveal_in_folder(app: AppHandle, path: String) -> Result<(), String> {
    if path.is_empty() || !PathBuf::from(&path).exists() {
        return Err("路径不存在".to_string());
    }
    app.opener()
        .reveal_item_in_dir(path)
        .map_err(|e| format!("打开系统目录失败: {e}"))
}

#[tauri::command]
fn open_path(app: AppHandle, path: String) -> Result<(), String> {
    if path.is_empty() || !PathBuf::from(&path).exists() {
        return Err("目录不存在".to_string());
    }
    app.opener()
        .open_path(path, None::<&str>)
        .map_err(|e| format!("打开目录失败: {e}"))
}

#[tauri::command]
fn open_external_url(app: AppHandle, url: String) -> Result<(), String> {
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| format!("打开链接失败: {e}"))
}

#[tauri::command]
fn set_compact_mode(app: AppHandle, compact: bool) {
    if let Some(win) = app.get_webview_window("main") {
        let (w, h) = if compact { (420.0, 560.0) } else { (860.0, 650.0) };
        let _ = win.set_size(tauri::LogicalSize::new(w, h));
    }
}

#[derive(Deserialize)]
struct GitHubReleaseResp {
    tag_name: String,
    html_url: String,
    body: Option<String>,
}

fn parse_semver(v: &str) -> (u32, u32, u32) {
    let clean = v.trim().trim_start_matches('v');
    let mut parts = clean.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

#[tauri::command]
async fn check_for_updates(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<UpdateCheckResult, String> {
    let current = app.package_info().version.to_string();
    let proxy = state.config_store.get().proxy_url;
    let client = build_http_client(&proxy)?;
    let resp = client
        .get(GITHUB_LATEST_RELEASE_API)
        .header("User-Agent", format!("wps-drive-sync/{current}"))
        .send()
        .await
        .map_err(|e| format!("检查更新失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub API 返回状态 {}", resp.status()));
    }
    let rel: GitHubReleaseResp = resp
        .json()
        .await
        .map_err(|e| format!("解析版本信息失败: {e}"))?;
    let latest = rel.tag_name.trim_start_matches('v').to_string();
    let has_update = parse_semver(&latest) > parse_semver(&current);
    Ok(UpdateCheckResult {
        current_version: current,
        latest_version: latest,
        has_update,
        release_url: rel.html_url,
        release_notes: rel.body.unwrap_or_default(),
    })
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--hidden"]),
        ))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let data_dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| PathBuf::from("."));
            let resource_dir = app.path().resource_dir().ok();

            let config_store = Arc::new(ConfigStore::new(&data_dir));
            let logger = Arc::new(AppLogger::new(data_dir.join("logs"), "sync.log"));

            let engine =
                SyncEngine::new(Arc::clone(&config_store), Arc::clone(&logger), resource_dir);

            // Apply initial macOS Dock policy
            let cfg_now = config_store.get();
            if cfg_now.hide_dock_icon {
                apply_dock_visibility(app.handle(), true);
            }

            // Hide window if launched with --hidden (autostart)
            if std::env::args().any(|a| a == "--hidden") {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.hide();
                }
            }

            // Intercept close -> hide to tray
            if let Some(win) = app.get_webview_window("main") {
                let win_clone = win.clone();
                win.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = win_clone.hide();
                    }
                });
            }

            // Build system tray
            let init_snap = engine.snapshot();
            let init_menu = build_tray_menu(app.handle(), &init_snap, cfg_now.sync_enabled)?;
            #[allow(unused_mut)]
            let mut tray_builder = TrayIconBuilder::with_id(TRAY_ID)
                .icon(select_tray_icon(&init_snap.status))
                .menu(&init_menu)
                .tooltip("WPS Drive Sync")
                .show_menu_on_left_click(false)
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app_handle = tray.app_handle();
                        if let Some(win) = app_handle.get_webview_window("main") {
                            let visible = win.is_visible().unwrap_or(false);
                            let focused = win.is_focused().unwrap_or(false);
                            if visible && focused {
                                let _ = win.hide();
                            } else {
                                show_main_window(app_handle, Some("overview"));
                            }
                        }
                    }
                })
                .on_menu_event(|app_handle, event| {
                    let state = app_handle.state::<AppState>();
                    match event.id().as_ref() {
                        "tray_open" => show_main_window(app_handle, Some("overview")),
                        "tray_settings" => show_main_window(app_handle, Some("settings")),
                        "tray_logs" => show_main_window(app_handle, Some("logs")),
                        "tray_sync_now" => {
                            let eng = Arc::clone(&state.engine);
                            tauri::async_runtime::spawn(async move {
                                let _ = eng.sync_now("tray_manual").await;
                            });
                        }
                        "tray_toggle_sync" => {
                            let store = Arc::clone(&state.config_store);
                            let eng = Arc::clone(&state.engine);
                            let handle = app_handle.clone();
                            tauri::async_runtime::spawn(async move {
                                let next_enabled = !store.get().sync_enabled;
                                let _ = store.update_with(|c| c.sync_enabled = next_enabled);
                                eng.reload_configuration(next_enabled).await;
                                update_tray(&handle, &eng.snapshot(), next_enabled);
                            });
                        }
                        "tray_quit" => {
                            state.engine.stop();
                            app_handle.exit(0);
                        }
                        _ => {}
                    }
                });

            #[cfg(target_os = "macos")]
            {
                tray_builder = tray_builder.icon_as_template(true);
            }
            tray_builder.build(app)?;

            // Subscribe to engine state updates -> push to frontend, update tray, send notifications
            let mut state_rx = engine.subscribe();
            let app_handle_state = app.handle().clone();
            let store_for_events = Arc::clone(&config_store);
            tauri::async_runtime::spawn(async move {
                let mut last_status = SyncStatusCode::Unconfigured;
                loop {
                    let snapshot = match state_rx.recv().await {
                        Ok(value) => value,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    };
                    let cfg = store_for_events.get();
                    update_tray(&app_handle_state, &snapshot, cfg.sync_enabled);
                    let _ = app_handle_state.emit("sync:state", &snapshot);

                    if snapshot.status != last_status {
                        match snapshot.status {
                            SyncStatusCode::AwaitingDeleteConfirm => {
                                maybe_notify(
                                    &app_handle_state,
                                    &cfg.notify_mode,
                                    true,
                                    "WPS Drive Sync — 防误删确认",
                                    &snapshot.status_message,
                                );
                            }
                            SyncStatusCode::Error => {
                                maybe_notify(
                                    &app_handle_state,
                                    &cfg.notify_mode,
                                    true,
                                    "WPS Drive Sync — 同步出错",
                                    &snapshot.status_message,
                                );
                            }
                            SyncStatusCode::Idle
                                if matches!(
                                    last_status,
                                    SyncStatusCode::Syncing | SyncStatusCode::Scanning
                                ) =>
                            {
                                maybe_notify(
                                    &app_handle_state,
                                    &cfg.notify_mode,
                                    false,
                                    "WPS Drive Sync — 同步完成",
                                    &snapshot.stats.last_summary,
                                );
                            }
                            _ => {}
                        }
                        last_status = snapshot.status.clone();
                    }
                }
            });

            // Subscribe to live logs -> push to frontend
            let mut log_rx = logger.subscribe();
            let app_handle_log = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    let entry = match log_rx.recv().await {
                        Ok(value) => value,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    };
                    let _ = app_handle_log.emit("logs:entry", &entry);
                }
            });

            logger.info(format!(
                "WPS Drive Sync v{} (Tauri v2 / Rust) 已启动 ({}/{})",
                app.package_info().version,
                std::env::consts::OS,
                std::env::consts::ARCH
            ));

            let eng_start = Arc::clone(&engine);
            tauri::async_runtime::spawn(async move {
                eng_start.start().await;
            });

            app.manage(AppState {
                config_store,
                logger,
                engine,
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_app_info,
            get_config,
            save_config,
            get_sync_state,
            trigger_sync,
            approve_pending_delete,
            cancel_pending_delete,
            skip_pending_delete,
            pull_pending_delete,
            refresh_network,
            detect_paths,
            pick_directory,
            create_bridge_source,
            preview_bridge,
            import_google_credentials,
            authorize_google,
            disconnect_google,
            test_proxy,
            export_config_file,
            import_config_file,
            get_logs,
            clear_logs,
            reveal_in_folder,
            open_path,
            open_external_url,
            set_compact_mode,
            check_for_updates,
        ])
        .run(tauri::generate_context!())
        .expect("error while running WPS Drive Sync");
}
