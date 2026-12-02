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
    app.path()
        .app_config_dir()
        .ok()
        .map(|d| d.join("settings.json"))
}

fn read_settings(app: &tauri::AppHandle) -> serde_json::Value {
    settings_path(app)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| serde_json::json!({}))
}

fn write_settings(app: &tauri::AppHandle, value: &serde_json::Value) -> Result<(), String> {
    let Some(p) = settings_path(app) else {
        return Ok(());
    };
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(
        p,
        serde_json::to_string_pretty(value).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())
}

fn load_inbox(app: &tauri::AppHandle) -> Option<PathBuf> {
    read_settings(app)
        .get("inboxDir")
        .and_then(|s| s.as_str())
        .map(PathBuf::from)
}

fn load_require_approval(app: &tauri::AppHandle) -> Option<bool> {
    read_settings(app)
        .get("requireApproval")
        .and_then(|b| b.as_bool())
}

fn save_inbox(app: &tauri::AppHandle, dir: &std::path::Path) -> Result<(), String> {
    let mut v = read_settings(app);
    v["inboxDir"] = serde_json::json!(dir.to_string_lossy());
    write_settings(app, &v)
}

fn save_require_approval(app: &tauri::AppHandle, enabled: bool) -> Result<(), String> {
    let mut v = read_settings(app);
    v["requireApproval"] = serde_json::json!(enabled);
    write_settings(app, &v)
}

#[tauri::command]
async fn start_session(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<SessionInfo, String> {
    let inbox = { state.inner.read().await.inbox_dir.clone() };
    let inbox = if inbox.as_os_str().is_empty() {
        default_inbox(&app)
    } else {
        inbox
    };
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
    } else {
        String::new()
    };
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
    Ok(serde_json::json!({
        "inboxDir": inner.inbox_dir.to_string_lossy(),
        "requireApproval": inner.require_approval,
    }))
}

#[tauri::command]
async fn set_require_approval(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    enabled: bool,
) -> Result<(), String> {
    save_require_approval(&app, enabled)?;
    let mut inner = state.inner.write().await;
    inner.require_approval = enabled;
    Ok(())
}

#[tauri::command]
async fn respond_upload(state: State<'_, AppState>, id: String, allow: bool) -> Result<(), String> {
    let tx = { state.inner.write().await.approvals.remove(&id) };
    let Some(tx) = tx else {
        return Err("No pending approval for this transfer".into());
    };
    {
        let mut inner = state.inner.write().await;
        if let Some(t) = inner.transfers.get_mut(&id) {
            t.status = if allow {
                "in_progress".into()
            } else {
                "failed".into()
            };
            if !allow {
                t.error = Some("Denied by host".into());
            }
        }
    }
    server::broadcast_transfers(state.inner()).await;
    if tx.send(allow).is_err() {
        let mut inner = state.inner.write().await;
        if let Some(t) = inner.transfers.get_mut(&id) {
            t.status = "failed".into();
            t.error = Some("Uploader disconnected".into());
        }
        drop(inner);
        server::broadcast_transfers(state.inner()).await;
        return Err("Uploader disconnected".to_string());
    }
    Ok(())
}

#[tauri::command]
async fn cancel_transfer(state: State<'_, AppState>, id: String) -> Result<(), String> {
    if server::cancel_transfer(state.inner(), &id).await {
        Ok(())
    } else {
        Err("Transfer not found".into())
    }
}

#[tauri::command]
async fn set_inbox_dir(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    path: String,
) -> Result<(), String> {
    let p = PathBuf::from(path);
    tokio::fs::create_dir_all(&p)
        .await
        .map_err(|e| e.to_string())?;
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
async fn add_shared_files(
    state: State<'_, AppState>,
    paths: Vec<String>,
    target_device: Option<String>,
) -> Result<Vec<SharedFile>, String> {
    let target_device = target_device.filter(|id| !id.trim().is_empty());
    let mut added = Vec::new();
    {
        let mut inner = state.inner.write().await;
        for p in paths {
            let path = PathBuf::from(&p);
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let id = uuid::Uuid::new_v4().to_string();
            let mime = mime_guess::from_path(&name)
                .first_or_octet_stream()
                .to_string();
            let file = SharedFile {
                id: id.clone(),
                name,
                path: p,
                size: meta.len(),
                mime,
                target_device: target_device.clone(),
            };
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
async fn set_shared_file_target(
    state: State<'_, AppState>,
    id: String,
    target_device: Option<String>,
) -> Result<(), String> {
    {
        let mut inner = state.inner.write().await;
        let Some(file) = inner.shared_files.get_mut(&id) else {
            return Err("Shared file not found".into());
        };
        file.target_device = target_device.filter(|value| !value.trim().is_empty());
    }
    server::broadcast_shared(state.inner()).await;
    Ok(())
}

#[tauri::command]
async fn list_devices(state: State<'_, AppState>) -> Result<Vec<session::Device>, String> {
    let inner = state.inner.read().await;
    let mut devices: Vec<session::Device> = inner.devices.values().cloned().collect();
    devices.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(devices)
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
            let inbox = load_inbox(handle).unwrap_or_else(|| default_inbox(handle));
            let require_approval = load_require_approval(handle).unwrap_or(true);
            app.manage(AppState::new(inbox, require_approval));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            start_session,
            stop_session,
            get_session_info,
            get_settings,
            set_inbox_dir,
            set_require_approval,
            respond_upload,
            cancel_transfer,
            open_inbox,
            add_shared_files,
            remove_shared_file,
            list_shared_files,
            set_shared_file_target,
            list_devices,
            list_transfers,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
