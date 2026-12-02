mod server;
mod session;

use session::{AppState, SessionInfo, SharedFile};
use std::path::PathBuf;
use tauri::{Manager, State};
use tauri_plugin_opener::OpenerExt;

fn default_inbox(app: &tauri::AppHandle) -> PathBuf {
    app.path()
        .download_dir()
        .or_else(|_| app.path().app_data_dir())
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("lemo.QrDrop-Inbox")
}

fn settings_path(app: &tauri::AppHandle) -> Option<PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join("settings.json"))
}

fn load_inbox(app: &tauri::AppHandle) -> Option<PathBuf> {
    let data = std::fs::read_to_string(settings_path(app)?).ok()?;
    let v: serde_json::Value = serde_json::from_str(&data).ok()?;
    v.get("inboxDir").and_then(|s| s.as_str()).map(PathBuf::from)
}

fn save_inbox(app: &tauri::AppHandle, dir: &std::path::Path) -> Result<(), String> {
    let Some(p) = settings_path(app) else { return Ok(()) };
    if let Some(parent) = p.parent() { std::fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
    let data = serde_json::json!({ "inboxDir": dir.to_string_lossy() });
    std::fs::write(p, serde_json::to_string_pretty(&data).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

#[tauri::command]
async fn start_session(state: State<'_, AppState>, app: tauri::AppHandle) -> Result<SessionInfo, String> {
    let inbox = { state.inner.read().await.inbox_dir.clone() };
    let inbox = if inbox.as_os_str().is_empty() { default_inbox(&app) } else { inbox };
    {
        let mut inner = state.inner.write().await;
        inner.inbox_dir = inbox;
    }
    server::start_server(state.inner().clone(), 0).await
}

#[tauri::command]
async fn stop_session(state: State<'_, AppState>) -> Result<(), String> {
    server::stop_server(state.inner()).await;
    Ok(())
}

#[tauri::command]
async fn get_session_info(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let inner = state.inner.read().await;
    let ip = session::lan_ip();
    let url = if inner.active && inner.port > 0 {
        format!("http://{}:{}/s/{}", ip, inner.port, inner.token)
    } else { String::new() };
    Ok(serde_json::json!({
        "active": inner.active,
        "token": inner.token,
        "url": url,
        "port": inner.port,
        "inboxDir": inner.inbox_dir.to_string_lossy(),
    }))
}

#[tauri::command]
async fn get_settings(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let inner = state.inner.read().await;
    Ok(serde_json::json!({ "inboxDir": inner.inbox_dir.to_string_lossy() }))
}

#[tauri::command]
async fn set_inbox_dir(state: State<'_, AppState>, app: tauri::AppHandle, path: String) -> Result<(), String> {
    let p = PathBuf::from(path);
    tokio::fs::create_dir_all(&p).await.map_err(|e| e.to_string())?;
    save_inbox(&app, &p)?;
    let mut inner = state.inner.write().await;
    inner.inbox_dir = p;
    Ok(())
}

#[tauri::command]
async fn open_inbox(state: State<'_, AppState>, app: tauri::AppHandle) -> Result<(), String> {
    let path = state.inner.read().await.inbox_dir.clone();
    app.opener()
        .open_path(path.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn add_shared_files(state: State<'_, AppState>, paths: Vec<String>) -> Result<Vec<SharedFile>, String> {
    let mut added = Vec::new();
    {
        let mut inner = state.inner.write().await;
        for p in paths {
            let path = PathBuf::from(&p);
            let Ok(meta) = std::fs::metadata(&path) else { continue };
            if !meta.is_file() { continue; }
            let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
            let id = uuid::Uuid::new_v4().to_string();
            let file = SharedFile { id: id.clone(), name, path: p, size: meta.len() };
            inner.shared_files.insert(id, file.clone());
            added.push(file);
        }
    }
    server::broadcast_shared(state.inner()).await;
    Ok(added)
}

#[tauri::command]
async fn remove_shared_file(state: State<'_, AppState>, id: String) -> Result<(), String> {
    {
        let mut inner = state.inner.write().await;
        inner.shared_files.remove(&id);
    }
    server::broadcast_shared(state.inner()).await;
    Ok(())
}

#[tauri::command]
async fn list_shared_files(state: State<'_, AppState>) -> Result<Vec<SharedFile>, String> {
    let inner = state.inner.read().await;
    Ok(inner.shared_files.values().cloned().collect())
}

#[tauri::command]
async fn list_transfers(state: State<'_, AppState>) -> Result<Vec<session::Transfer>, String> {
    let inner = state.inner.read().await;
    Ok(inner.transfers.values().cloned().collect())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let handle = app.handle();
            let inbox = load_inbox(&handle).unwrap_or_else(|| default_inbox(&handle));
            app.manage(AppState::new(inbox));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            start_session,
            stop_session,
            get_session_info,
            get_settings,
            set_inbox_dir,
            open_inbox,
            add_shared_files,
            remove_shared_file,
            list_shared_files,
            list_transfers,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
