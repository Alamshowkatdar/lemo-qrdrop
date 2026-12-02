use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State, WebSocketUpgrade},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::path::PathBuf;
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    net::TcpListener,
    sync::oneshot,
};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::{io::ReaderStream, sync::CancellationToken};
use uuid::Uuid;

use crate::session::{
    AppState, Device, SessionInfo, SharedFile, Transfer, WsEvent, generate_token, lan_ip, now_ms,
};

const GUEST_HTML: &str = include_str!("guest.html");

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
    device: Option<String>,
}

#[derive(Deserialize)]
struct WsQuery {
    token: Option<String>,
    device: Option<String>,
    name: Option<String>,
}

pub async fn start_server(state: AppState, preferred_port: u16) -> Result<SessionInfo, String> {
    start_server_on(state, &lan_ip(), preferred_port).await
}

async fn start_server_on(
    state: AppState,
    ip: &str,
    preferred_port: u16,
) -> Result<SessionInfo, String> {
    // stop existing
    stop_server(&state).await;

    let token = generate_token();
    let listener = TcpListener::bind((ip, preferred_port))
        .await
        .or_else(|_| {
            std::net::TcpListener::bind((ip, 0))
                .map_err(|e| e.to_string())
                .and_then(|l| {
                    l.set_nonblocking(true).map_err(|e| e.to_string())?;
                    TcpListener::from_std(l).map_err(|e| e.to_string())
                })
        })
        .map_err(|e| format!("bind failed: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let inbox_dir = { state.inner.read().await.inbox_dir.clone() };
    fs::create_dir_all(&inbox_dir)
        .await
        .map_err(|e| e.to_string())?;

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    {
        let mut inner = state.inner.write().await;
        inner.active = true;
        inner.token = token.clone();
        inner.port = port;
        inner.transfers.clear();
        inner.approvals.clear();
        inner.cancellations.clear();
        inner.cancelled_uploads.clear();
        inner.cancelled_downloads.clear();
        inner.shutdown_tx = Some(shutdown_tx);
    }

    let app = router(state.clone());
    tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .ok();
    });

    let url = format!("http://{}:{}/s/{}", ip, port, token);
    Ok(SessionInfo {
        active: true,
        token,
        url,
        port,
        inbox_dir: inbox_dir.to_string_lossy().to_string(),
    })
}

pub async fn stop_server(state: &AppState) {
    let (tx, cancellations) = {
        let mut inner = state.inner.write().await;
        inner.active = false;
        inner.token.clear();
        inner.port = 0;
        inner.approvals.clear();
        inner.cancelled_uploads.clear();
        inner.cancelled_downloads.clear();
        for device in inner.devices.values_mut() {
            device.connected = false;
            device.connections = 0;
            device.last_seen = now_ms();
        }
        let cancellations = inner
            .cancellations
            .drain()
            .map(|(_, t)| t)
            .collect::<Vec<_>>();
        (inner.shutdown_tx.take(), cancellations)
    };
    if let Some(tx) = tx {
        let _ = tx.send(());
    }
    for token in cancellations {
        token.cancel();
    }
    let _ = state.events.send(WsEvent::SessionExpired(()));
}

fn router(state: AppState) -> Router {
    Router::new()
        .route("/s/{token}", get(guest_page))
        .route("/api/session", get(get_session))
        .route("/api/shared-files", get(list_shared))
        .route("/api/shared-files/{id}/download", get(download_shared))
        .route("/api/shared-files/{id}/view", get(view_shared))
        .route("/api/uploads", post(upload))
        .route("/api/transfers", get(list_transfers))
        .route("/api/transfers/{id}/cancel", post(cancel_transfer_http))
        .route("/api/ws", get(ws_handler))
        .layer(DefaultBodyLimit::max(1024 * 1024 * 1024 * 10)) // 10GB
        .with_state(state)
}

async fn check_token(state: &AppState, token: &str) -> bool {
    let inner = state.inner.read().await;
    inner.active && !token.is_empty() && inner.token == token
}

fn valid_transfer_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn requested_device(id: Option<&str>) -> Option<String> {
    id.map(str::trim)
        .filter(|id| valid_transfer_id(id))
        .map(ToString::to_string)
}

fn can_access(file: &SharedFile, device: Option<&str>) -> bool {
    match file.target_device.as_deref() {
        None => true,
        Some(target) => Some(target) == device,
    }
}

fn device_kind(user_agent: &str) -> &'static str {
    let ua = user_agent.to_ascii_lowercase();
    if ua.contains("ipad") || (ua.contains("android") && !ua.contains("mobile")) {
        "tablet"
    } else if ua.contains("iphone") || ua.contains("android") || ua.contains("mobile") {
        "phone"
    } else if ua.contains("windows") || ua.contains("macintosh") || ua.contains("linux") {
        "desktop"
    } else {
        "device"
    }
}

fn default_device_name(user_agent: &str) -> String {
    let ua = user_agent.to_ascii_lowercase();
    if ua.contains("iphone") {
        "iPhone".into()
    } else if ua.contains("ipad") {
        "iPad".into()
    } else if ua.contains("android") {
        "Android device".into()
    } else if ua.contains("windows") {
        "Windows PC".into()
    } else if ua.contains("macintosh") {
        "Mac".into()
    } else if ua.contains("linux") {
        "Linux PC".into()
    } else {
        "Guest device".into()
    }
}

async fn register_device(
    state: &AppState,
    device_id: &str,
    name: Option<String>,
    user_agent: &str,
) {
    let now = now_ms();
    let mut inner = state.inner.write().await;
    let entry = inner
        .devices
        .entry(device_id.to_string())
        .or_insert_with(|| Device {
            id: device_id.to_string(),
            name: default_device_name(user_agent),
            kind: device_kind(user_agent).to_string(),
            connected: true,
            last_seen: now,
            connections: 0,
        });
    entry.connections = entry.connections.saturating_add(1);
    entry.connected = true;
    entry.last_seen = now;
    entry.kind = device_kind(user_agent).to_string();
    if let Some(name) = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()) {
        entry.name = name.chars().take(48).collect();
    }
}

async fn unregister_device(state: &AppState, device_id: &str, session_token: &str) {
    let mut inner = state.inner.write().await;
    // Ignore disconnects from a previous QR/session.
    if inner.token != session_token {
        return;
    }
    if let Some(device) = inner.devices.get_mut(device_id) {
        device.connections = device.connections.saturating_sub(1);
        if device.connections == 0 {
            device.connected = false;
        }
        device.last_seen = now_ms();
    }
}

async fn lookup_device_name(state: &AppState, device_id: Option<&str>) -> Option<String> {
    let id = device_id?;
    state
        .inner
        .read()
        .await
        .devices
        .get(id)
        .map(|device| device.name.clone())
}

pub async fn cancel_transfer(state: &AppState, id: &str) -> bool {
    if !valid_transfer_id(id) {
        return false;
    }
    let (found, token) = {
        let mut inner = state.inner.write().await;
        let found = inner.transfers.contains_key(id);
        if found {
            let is_upload = inner
                .transfers
                .get(id)
                .map(|t| t.direction == "upload")
                .unwrap_or(false);
            let attempt = inner.transfers.get(id).and_then(|t| t.attempt_id.clone());
            if is_upload {
                // Remember the ID for the rest of the session so a late or
                // retried upload request with this ID cannot start again.
                if inner.cancelled_uploads.len() > 4096 {
                    inner.cancelled_uploads.clear();
                }
                inner.cancelled_uploads.insert(id.to_string());
            }
            if let Some(attempt) = attempt {
                // Block browser retries of this exact download attempt.
                if inner.cancelled_downloads.len() > 4096 {
                    inner.cancelled_downloads.clear();
                }
                inner.cancelled_downloads.insert(attempt);
            }
            inner.approvals.remove(id);
            if let Some(t) = inner.transfers.get_mut(id)
                && (t.status == "pending_approval" || t.status == "in_progress")
            {
                t.status = "cancelled".into();
                t.error = None;
            }
        } else {
            // The upload request may not have reached the server yet.
            if inner.cancelled_uploads.len() > 4096 {
                inner.cancelled_uploads.clear();
            }
            inner.cancelled_uploads.insert(id.to_string());
        }
        (found, inner.cancellations.remove(id))
    };
    if let Some(token) = token {
        token.cancel();
    }
    if found {
        broadcast_transfers(state).await;
    }
    true
}

async fn cancel_transfer_http(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<TokenQuery>,
) -> Response {
    let token = q.token.unwrap_or_default();
    if !check_token(&state, &token).await {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let device = requested_device(q.device.as_deref());
    {
        let inner = state.inner.read().await;
        if let Some(t) = inner.transfers.get(&id)
            && let Some(owner) = &t.device_id
            && Some(owner) != device.as_ref()
        {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({"ok": false, "error": "Not your transfer"})),
            )
                .into_response();
        }
    }
    if cancel_transfer(&state, &id).await {
        Json(serde_json::json!({"ok": true})).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"ok": false, "error": "Transfer not found"})),
        )
            .into_response()
    }
}

async fn guest_page(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    if !check_token(&state, &token).await {
        return (StatusCode::GONE, Html(expired_html())).into_response();
    }
    Html(GUEST_HTML.replace("__TOKEN__", &token)).into_response()
}

fn expired_html() -> String {
    "<!doctype html><html><body style='font-family:sans-serif;display:grid;place-items:center;height:100vh;margin:0;background:#111;color:#eee'><div><h2>Session ended</h2><p>Scan a new QR code from lemo.QrDrop.</p></div></body></html>".to_string()
}

async fn get_session(State(state): State<AppState>, Query(q): Query<TokenQuery>) -> Response {
    let token = q.token.unwrap_or_default();
    if !check_token(&state, &token).await {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"active": false})),
        )
            .into_response();
    }
    let require_approval = state.inner.read().await.require_approval;
    Json(serde_json::json!({"active": true, "requireApproval": require_approval})).into_response()
}

async fn list_shared(State(state): State<AppState>, Query(q): Query<TokenQuery>) -> Response {
    let token = q.token.unwrap_or_default();
    if !check_token(&state, &token).await {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let device = requested_device(q.device.as_deref());
    let files: Vec<SharedFile> = state
        .inner
        .read()
        .await
        .shared_files
        .values()
        .filter(|file| can_access(file, device.as_deref()))
        .cloned()
        .collect();
    Json(files).into_response()
}

async fn view_shared(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<TokenQuery>,
    headers: HeaderMap,
) -> Response {
    let token = q.token.unwrap_or_default();
    if !check_token(&state, &token).await {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let device = requested_device(q.device.as_deref());
    let file = { state.inner.read().await.shared_files.get(&id).cloned() };
    let Some(file) = file else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !can_access(&file, device.as_deref()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = PathBuf::from(&file.path);
    let Ok(mut f) = fs::File::open(&path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(meta) = f.metadata().await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let total = meta.len();
    let mime = mime_guess::from_path(&file.name).first_or_octet_stream();

    if let Some((start, end)) = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_range(v, total))
    {
        if f.seek(std::io::SeekFrom::Start(start)).await.is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        let len = end - start + 1;
        return Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_TYPE, mime.as_ref())
            .header(header::CONTENT_LENGTH, len.to_string())
            .header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{total}"),
            )
            .header(header::ACCEPT_RANGES, "bytes")
            .body(Body::from_stream(ReaderStream::new(f.take(len))))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime.as_ref())
        .header(header::CONTENT_LENGTH, total.to_string())
        .header(header::ACCEPT_RANGES, "bytes")
        .body(Body::from_stream(ReaderStream::new(f)))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn parse_range(value: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let value = value.trim().strip_prefix("bytes=")?;
    let first = value.split(',').next()?.trim();
    let (start_s, end_s) = first.split_once('-')?;
    let (start, end) = if start_s.is_empty() {
        let suffix: u64 = end_s.trim().parse().ok()?;
        if suffix == 0 {
            return None;
        }
        (total.saturating_sub(suffix), total - 1)
    } else {
        let start: u64 = start_s.trim().parse().ok()?;
        if start >= total {
            return None;
        }
        let end = if end_s.trim().is_empty() {
            total - 1
        } else {
            end_s.trim().parse::<u64>().ok()?.min(total - 1)
        };
        (start, end)
    };
    if start > end {
        return None;
    }
    Some((start, end))
}

#[derive(Deserialize)]
struct DownloadQuery {
    token: Option<String>,
    d: Option<String>,
    device: Option<String>,
}

async fn download_shared(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<DownloadQuery>,
) -> Response {
    let token = q.token.unwrap_or_default();
    if !check_token(&state, &token).await {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let attempt_id = q.d.filter(|d| valid_transfer_id(d));
    let device_id = requested_device(q.device.as_deref());
    // A browser may retry a download after the stream is cut. Remember which
    // download attempts were cancelled so those retries stay cancelled.
    if let Some(d) = attempt_id.as_deref()
        && state.inner.read().await.cancelled_downloads.contains(d)
    {
        return cancelled_response();
    }
    let file = { state.inner.read().await.shared_files.get(&id).cloned() };
    let Some(file) = file else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !can_access(&file, device_id.as_deref()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let device_name = lookup_device_name(&state, device_id.as_deref()).await;
    let path = PathBuf::from(&file.path);
    let Ok(f) = fs::File::open(&path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let meta_len = f.metadata().await.map(|m| m.len()).unwrap_or(file.size);

    let transfer_id = Uuid::new_v4().to_string();
    let cancel = CancellationToken::new();
    {
        let mut inner = state.inner.write().await;
        inner.transfers.insert(
            transfer_id.clone(),
            Transfer {
                id: transfer_id.clone(),
                direction: "download".into(),
                file_name: file.name.clone(),
                size: meta_len,
                bytes_transferred: 0,
                status: "in_progress".into(),
                error: None,
                attempt_id: attempt_id.clone(),
                device_id: device_id.clone(),
                device_name: device_name.clone(),
            },
        );
        inner
            .cancellations
            .insert(transfer_id.clone(), cancel.clone());
    }
    broadcast_transfers(&state).await;

    let (tx, rx) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(16);
    let state_stream = state.clone();
    let tid_stream = transfer_id.clone();
    let mut reader = f;
    tokio::spawn(async move {
        let mut buf = vec![0u8; 64 * 1024];
        let mut total = 0u64;
        let mut last_broadcast = std::time::Instant::now();
        loop {
            let read = tokio::select! {
                _ = cancel.cancelled() => {
                    state_stream
                        .inner
                        .write()
                        .await
                        .cancellations
                        .remove(&tid_stream);
                    return;
                }
                result = reader.read(&mut buf) => result,
            };
            match read {
                Ok(0) => break,
                Ok(n) => {
                    total += n as u64;
                    let should_emit =
                        last_broadcast.elapsed() >= std::time::Duration::from_millis(120);
                    let tid = tid_stream.clone();
                    let stream_state = state_stream.clone();
                    {
                        let mut inner = stream_state.inner.write().await;
                        if let Some(t) = inner.transfers.get_mut(&tid) {
                            t.bytes_transferred = total;
                        }
                    }
                    if should_emit {
                        last_broadcast = std::time::Instant::now();
                        broadcast_transfers(&stream_state).await;
                    }
                    let chunk = Ok(axum::body::Bytes::copy_from_slice(&buf[..n]));
                    let sent = tokio::select! {
                        _ = cancel.cancelled() => {
                            state_stream
                                .inner
                                .write()
                                .await
                                .cancellations
                                .remove(&tid_stream);
                            return;
                        }
                        result = tx.send(chunk) => result,
                    };
                    if sent.is_err() {
                        state_stream
                            .inner
                            .write()
                            .await
                            .cancellations
                            .remove(&tid_stream);
                        fail_transfer(&state_stream, &tid_stream, "Connection closed".into()).await;
                        return;
                    }
                }
                Err(e) => {
                    state_stream
                        .inner
                        .write()
                        .await
                        .cancellations
                        .remove(&tid_stream);
                    fail_transfer(&state_stream, &tid_stream, e.to_string()).await;
                    return;
                }
            }
        }
        state_stream
            .inner
            .write()
            .await
            .cancellations
            .remove(&tid_stream);
        complete_transfer(&state_stream, &tid_stream, total).await;
    });

    let mime = mime_guess::from_path(&file.name).first_or_octet_stream();
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime.as_ref())
        .header(header::CONTENT_LENGTH, meta_len.to_string())
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", file.name.replace('"', "_")),
        )
        .body(Body::from_stream(ReceiverStream::new(rx)))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn complete_transfer(state: &AppState, id: &str, total: u64) {
    let mut inner = state.inner.write().await;
    if let Some(t) = inner.transfers.get_mut(id)
        && t.status != "cancelled"
    {
        t.bytes_transferred = total;
        t.size = t.size.max(total);
        t.status = "completed".into();
        t.error = None;
    }
    drop(inner);
    broadcast_transfers(state).await;
}

async fn fail_transfer(state: &AppState, id: &str, error: String) {
    let mut inner = state.inner.write().await;
    if let Some(t) = inner.transfers.get_mut(id)
        && t.status != "cancelled"
    {
        t.status = "failed".into();
        t.error = Some(error);
    }
    drop(inner);
    broadcast_transfers(state).await;
}

fn requested_transfer_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-transfer-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| valid_transfer_id(s))
        .map(ToString::to_string)
}

fn cancelled_response() -> Response {
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({"ok": false, "error": "Cancelled"})),
    )
        .into_response()
}

async fn mark_cancelled(state: &AppState, id: &str) {
    let mut inner = state.inner.write().await;
    if let Some(t) = inner.transfers.get_mut(id) {
        t.status = "cancelled".into();
        t.error = None;
    }
    drop(inner);
    broadcast_transfers(state).await;
}

async fn upload(
    State(state): State<AppState>,
    Query(q): Query<TokenQuery>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Response {
    let token = q.token.unwrap_or_default();
    if !check_token(&state, &token).await {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let inbox = { state.inner.read().await.inbox_dir.clone() };
    let device_id = headers
        .get("x-device-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|id| requested_device(Some(id)));
    let device_name = lookup_device_name(&state, device_id.as_deref()).await;
    let requested_id = requested_transfer_id(&headers);
    if let Some(id) = requested_id.as_deref()
        && state.inner.read().await.cancelled_uploads.contains(id)
    {
        return cancelled_response();
    }
    let mut field_index = 0usize;
    let mut saved: Vec<String> = Vec::new();

    while let Ok(Some(field)) = multipart.next_field().await {
        let Some(filename) = field.file_name().map(|s| s.to_string()) else {
            continue;
        };
        let safe = sanitize_filename::sanitize(&filename);
        if safe.is_empty() {
            continue;
        }
        let dest = unique_path(&inbox, &safe).await;
        let final_name = dest
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        let require_approval = state.inner.read().await.require_approval;
        let prepared = {
            let mut inner = state.inner.write().await;
            let requested = if field_index == 0 {
                requested_id.clone().unwrap_or_default()
            } else {
                String::new()
            };
            // Reject the requested ID before the collision loop can replace it,
            // otherwise a retried upload would silently get a fresh ID and
            // reappear as a brand new transfer.
            if !requested.is_empty() && inner.cancelled_uploads.contains(&requested) {
                None
            } else {
                let mut id = requested;
                while id.is_empty()
                    || inner.transfers.contains_key(&id)
                    || inner.cancellations.contains_key(&id)
                {
                    id = Uuid::new_v4().to_string();
                }
                let cancel = CancellationToken::new();
                inner.cancellations.insert(id.clone(), cancel.clone());
                let approval_rx = if require_approval {
                    let (tx, rx) = oneshot::channel::<bool>();
                    inner.approvals.insert(id.clone(), tx);
                    Some(rx)
                } else {
                    None
                };
                inner.transfers.insert(
                    id.clone(),
                    Transfer {
                        id: id.clone(),
                        direction: "upload".into(),
                        file_name: final_name.clone(),
                        size: 0,
                        bytes_transferred: 0,
                        status: if require_approval {
                            "pending_approval".into()
                        } else {
                            "in_progress".into()
                        },
                        error: None,
                        attempt_id: None,
                        device_id: device_id.clone(),
                        device_name: device_name.clone(),
                    },
                );
                Some((id, cancel, approval_rx))
            }
        };
        let Some((transfer_id, cancel, approval_rx)) = prepared else {
            return cancelled_response();
        };
        field_index += 1;
        broadcast_transfers(&state).await;

        if let Some(rx) = approval_rx {
            let decision = tokio::select! {
                _ = cancel.cancelled() => None,
                res = tokio::time::timeout(std::time::Duration::from_secs(180), rx) => Some(res),
            };
            match decision {
                None => {
                    state.inner.write().await.approvals.remove(&transfer_id);
                    state.inner.write().await.cancellations.remove(&transfer_id);
                    mark_cancelled(&state, &transfer_id).await;
                    return cancelled_response();
                }
                Some(Ok(Ok(true))) => {
                    let mut inner = state.inner.write().await;
                    inner.approvals.remove(&transfer_id);
                    if let Some(t) = inner.transfers.get_mut(&transfer_id)
                        && t.status != "cancelled"
                    {
                        t.status = "in_progress".into();
                    }
                    drop(inner);
                    broadcast_transfers(&state).await;
                    if cancel.is_cancelled() {
                        state.inner.write().await.cancellations.remove(&transfer_id);
                        mark_cancelled(&state, &transfer_id).await;
                        return cancelled_response();
                    }
                }
                Some(Ok(Ok(false))) => {
                    let mut inner = state.inner.write().await;
                    inner.approvals.remove(&transfer_id);
                    inner.cancellations.remove(&transfer_id);
                    if let Some(t) = inner.transfers.get_mut(&transfer_id) {
                        t.status = "failed".into();
                        t.error = Some("Denied by host".into());
                    }
                    drop(inner);
                    broadcast_transfers(&state).await;
                    return (
                        StatusCode::FORBIDDEN,
                        Json(serde_json::json!({"ok": false, "error": "Denied by host"})),
                    )
                        .into_response();
                }
                Some(Ok(Err(_))) => {
                    if cancel.is_cancelled() {
                        state.inner.write().await.cancellations.remove(&transfer_id);
                        mark_cancelled(&state, &transfer_id).await;
                        return cancelled_response();
                    }
                    state.inner.write().await.approvals.remove(&transfer_id);
                    state.inner.write().await.cancellations.remove(&transfer_id);
                    fail_transfer(&state, &transfer_id, "Session ended".into()).await;
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(serde_json::json!({"ok": false, "error": "Session ended"})),
                    )
                        .into_response();
                }
                Some(Err(_)) => {
                    state.inner.write().await.approvals.remove(&transfer_id);
                    state.inner.write().await.cancellations.remove(&transfer_id);
                    fail_transfer(&state, &transfer_id, "Approval timed out".into()).await;
                    return (
                        StatusCode::REQUEST_TIMEOUT,
                        Json(serde_json::json!({"ok": false, "error": "Approval timed out"})),
                    )
                        .into_response();
                }
            }
        }

        match write_field(field, &dest, &state, &transfer_id, &cancel).await {
            Ok(size) => {
                let cancelled = cancel.is_cancelled();
                if cancelled {
                    let _ = fs::remove_file(&dest).await;
                }
                let mut inner = state.inner.write().await;
                if let Some(t) = inner.transfers.get_mut(&transfer_id)
                    && t.status != "cancelled"
                {
                    t.size = size;
                    t.bytes_transferred = size;
                    t.status = "completed".into();
                    t.error = None;
                }
                inner.cancellations.remove(&transfer_id);
                drop(inner);
                if !cancelled {
                    saved.push(final_name);
                }
            }
            Err(e) => {
                let cancelled = cancel.is_cancelled() || e == "Cancelled";
                if cancelled {
                    let _ = fs::remove_file(&dest).await;
                }
                let mut inner = state.inner.write().await;
                if let Some(t) = inner.transfers.get_mut(&transfer_id)
                    && t.status != "cancelled"
                {
                    t.status = if cancelled {
                        "cancelled".into()
                    } else {
                        "failed".into()
                    };
                    t.error = if cancelled { None } else { Some(e) };
                }
                inner.cancellations.remove(&transfer_id);
                drop(inner);
            }
        }
        broadcast_transfers(&state).await;
    }

    Json(serde_json::json!({"ok": true, "saved": saved})).into_response()
}

async fn write_field(
    mut field: axum::extract::multipart::Field<'_>,
    dest: &std::path::Path,
    state: &AppState,
    transfer_id: &str,
    cancel: &CancellationToken,
) -> Result<u64, String> {
    let mut f = fs::File::create(dest).await.map_err(|e| e.to_string())?;
    let mut total: u64 = 0;
    while let Some(chunk) = field.chunk().await.map_err(|e| e.to_string())? {
        if cancel.is_cancelled() {
            return Err("Cancelled".into());
        }
        f.write_all(&chunk).await.map_err(|e| e.to_string())?;
        total += chunk.len() as u64;
        let mut inner = state.inner.write().await;
        if let Some(t) = inner.transfers.get_mut(transfer_id) {
            t.bytes_transferred = total;
            t.size = total;
        }
        drop(inner);
        // Throttle progress broadcasts on uploads.
        if total % (256 * 1024) < 64 * 1024 {
            broadcast_transfers(state).await;
        }
    }
    if cancel.is_cancelled() {
        return Err("Cancelled".into());
    }
    f.flush().await.map_err(|e| e.to_string())?;
    Ok(total)
}

async fn unique_path(dir: &std::path::Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() {
        return p;
    }
    let stem = std::path::Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string();
    let ext = std::path::Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| format!(".{s}"))
        .unwrap_or_default();
    for i in 1..10000 {
        let cand = dir.join(format!("{stem} ({i}){ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    dir.join(format!("{stem}-{}{ext}", Uuid::new_v4()))
}

async fn list_transfers(State(state): State<AppState>, Query(q): Query<TokenQuery>) -> Response {
    let token = q.token.unwrap_or_default();
    if !check_token(&state, &token).await {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let device = requested_device(q.device.as_deref());
    let transfers: Vec<Transfer> = state
        .inner
        .read()
        .await
        .transfers
        .values()
        .filter(|t| match &t.device_id {
            None => true,
            Some(id) => Some(id) == device.as_ref(),
        })
        .cloned()
        .collect();
    Json(transfers).into_response()
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Query(q): Query<WsQuery>,
    headers: HeaderMap,
) -> Response {
    let token = q.token.unwrap_or_default();
    if !check_token(&state, &token).await {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let device = requested_device(q.device.as_deref());
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    if let Some(id) = device.as_deref() {
        register_device(&state, id, q.name, &user_agent).await;
    }
    let session_token = token.clone();
    ws.on_upgrade(move |socket| handle_ws(socket, state, device, session_token))
}

async fn handle_ws(
    socket: axum::extract::ws::WebSocket,
    state: AppState,
    device: Option<String>,
    session_token: String,
) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = state.events.subscribe();

    // initial snapshot, filtered to what this device may see
    let (files, transfers) = {
        let inner = state.inner.read().await;
        let device = device.as_deref();
        (
            inner
                .shared_files
                .values()
                .filter(|file| can_access(file, device))
                .cloned()
                .collect::<Vec<_>>(),
            inner
                .transfers
                .values()
                .filter(|t| match &t.device_id {
                    None => true,
                    Some(id) => Some(id.as_str()) == device,
                })
                .cloned()
                .collect::<Vec<_>>(),
        )
    };
    let _ = sender
        .send(axum::extract::ws::Message::Text(
            serde_json::to_string(&WsEvent::SharedFiles(files))
                .unwrap()
                .into(),
        ))
        .await;
    let _ = sender
        .send(axum::extract::ws::Message::Text(
            serde_json::to_string(&WsEvent::Transfers(transfers))
                .unwrap()
                .into(),
        ))
        .await;

    let send_device = device.clone();
    let mut send_task = tokio::spawn(async move {
        while let Ok(evt) = rx.recv().await {
            // Never leak another device's transfer list to this guest.
            let evt = match evt {
                WsEvent::Transfers(list) => WsEvent::Transfers(
                    list.into_iter()
                        .filter(|t| match &t.device_id {
                            None => true,
                            Some(id) => Some(id.as_str()) == send_device.as_deref(),
                        })
                        .collect(),
                ),
                other => other,
            };
            let Ok(msg) = serde_json::to_string(&evt) else {
                continue;
            };
            if sender
                .send(axum::extract::ws::Message::Text(msg.into()))
                .await
                .is_err()
            {
                break;
            }
        }
    });
    let mut recv_task =
        tokio::spawn(async move { while let Some(Ok(_)) = receiver.next().await {} });
    tokio::select! { _ = &mut send_task => recv_task.abort(), _ = &mut recv_task => send_task.abort() }

    if let Some(id) = device.as_deref() {
        unregister_device(&state, id, &session_token).await;
    }
}

pub async fn broadcast_transfers(state: &AppState) {
    let transfers: Vec<Transfer> = state
        .inner
        .read()
        .await
        .transfers
        .values()
        .cloned()
        .collect();
    let _ = state.events.send(WsEvent::Transfers(transfers));
}

pub async fn broadcast_shared(state: &AppState) {
    // Clients refetch with their own device filter so targeted files never
    // leak to other connected devices.
    let _ = state.events.send(WsEvent::SharedChanged(()));
}

#[cfg(test)]
mod tests {
    use super::{cancel_transfer, parse_range, start_server_on, stop_server};
    use crate::session::{AppState, SharedFile, Transfer};
    use tokio::fs;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_util::sync::CancellationToken;

    #[test]
    fn parses_byte_range() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("bytes=100-", 1000), Some((100, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
    }

    #[test]
    fn clamps_end_and_handles_multi_range() {
        assert_eq!(parse_range("bytes=900-2000", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=0-10, 20-30", 1000), Some((0, 10)));
    }

    #[test]
    fn rejects_invalid_ranges() {
        assert_eq!(parse_range("bytes=1000-", 1000), None);
        assert_eq!(parse_range("bytes=20-10", 1000), None);
        assert_eq!(parse_range("items=0-1", 1000), None);
        assert_eq!(parse_range("bytes=0-1", 0), None);
        assert_eq!(parse_range("bytes=-0", 1000), None);
    }

    #[tokio::test]
    async fn cancel_marks_transfer_and_signals_worker() {
        let state = AppState::new(std::env::temp_dir(), false);
        let token = CancellationToken::new();
        {
            let mut inner = state.inner.write().await;
            inner.transfers.insert(
                "upload-1".into(),
                Transfer {
                    id: "upload-1".into(),
                    direction: "upload".into(),
                    file_name: "photo.jpg".into(),
                    size: 100,
                    bytes_transferred: 25,
                    status: "in_progress".into(),
                    error: None,
                    attempt_id: None,
                    device_id: None,
                    device_name: None,
                },
            );
            inner.cancellations.insert("upload-1".into(), token.clone());
        }

        assert!(cancel_transfer(&state, "upload-1").await);
        assert!(token.is_cancelled());
        let inner = state.inner.read().await;
        assert_eq!(inner.transfers["upload-1"].status, "cancelled");
        assert!(!inner.cancellations.contains_key("upload-1"));
        // Cancelled IDs stay blocked for the session so a retried request with
        // the same ID cannot start over.
        assert!(inner.cancelled_uploads.contains("upload-1"));
        drop(inner);

        // A cancel can arrive before the upload request does. The intent is
        // remembered so a late request with that ID is rejected.
        assert!(cancel_transfer(&state, "late-upload").await);
        let inner = state.inner.read().await;
        assert!(inner.cancelled_uploads.contains("late-upload"));
        drop(inner);

        assert!(!cancel_transfer(&state, "bad id!").await);
    }

    async fn http_request(port: u16, path: &str, extra_headers: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n{extra_headers}\r\n"
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        String::from_utf8_lossy(&buf).to_string()
    }

    async fn http_post(port: u16, path: &str, extra_headers: &str, body: &[u8]) -> String {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Length: {}\r\n{extra_headers}\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(body).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        String::from_utf8_lossy(&buf).to_string()
    }

    #[tokio::test]
    async fn cancelled_upload_id_cannot_restart() {
        let dir = std::env::temp_dir().join(format!("lemo-qrdrop-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).await.unwrap();
        let state = AppState::new(dir.clone(), false);
        let info = start_server_on(state.clone(), "127.0.0.1", 0)
            .await
            .unwrap();
        let token = info.token.clone();
        let port = info.port;

        // Cancel arrives before the upload request does.
        assert!(cancel_transfer(&state, "blocked-upload").await);

        let boundary = "lemo-boundary";
        let body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"blocked.txt\"\r\nContent-Type: text/plain\r\n\r\nhello\r\n--{boundary}--\r\n"
        );
        let resp = http_post(
            port,
            &format!("/api/uploads?token={token}"),
            &format!(
                "X-Transfer-Id: blocked-upload\r\nContent-Type: multipart/form-data; boundary={boundary}\r\n"
            ),
            body.as_bytes(),
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 409"), "{resp}");
        assert!(state.inner.read().await.transfers.is_empty());
        assert!(!dir.join("blocked.txt").exists());

        stop_server(&state).await;
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn cancelled_download_attempt_is_rejected() {
        let dir = std::env::temp_dir().join(format!("lemo-qrdrop-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).await.unwrap();
        let file_path = dir.join("shared.bin");
        fs::write(&file_path, b"hello qrdrop").await.unwrap();

        let state = AppState::new(dir.clone(), false);
        let info = start_server_on(state.clone(), "127.0.0.1", 0)
            .await
            .unwrap();
        let token = info.token.clone();
        let port = info.port;
        let file_id = "shared-file".to_string();
        state.inner.write().await.shared_files.insert(
            file_id.clone(),
            SharedFile {
                id: file_id.clone(),
                name: "shared.bin".into(),
                path: file_path.to_string_lossy().to_string(),
                size: 12,
                mime: "application/octet-stream".into(),
                target_device: None,
            },
        );

        let transfer_id = "download-1".to_string();
        state.inner.write().await.transfers.insert(
            transfer_id.clone(),
            Transfer {
                id: transfer_id.clone(),
                direction: "download".into(),
                file_name: "shared.bin".into(),
                size: 12,
                bytes_transferred: 0,
                status: "in_progress".into(),
                error: None,
                attempt_id: Some("attempt-1".into()),
                device_id: None,
                device_name: None,
            },
        );
        assert!(cancel_transfer(&state, &transfer_id).await);

        let blocked = http_request(
            port,
            &format!("/api/shared-files/{file_id}/download?token={token}&d=attempt-1"),
            "",
        )
        .await;
        assert!(blocked.starts_with("HTTP/1.1 409"), "{blocked}");

        // A deliberate new download attempt is still allowed.
        let allowed = http_request(
            port,
            &format!("/api/shared-files/{file_id}/download?token={token}&d=attempt-2"),
            "",
        )
        .await;
        assert!(allowed.starts_with("HTTP/1.1 200"), "{allowed}");
        assert!(allowed.ends_with("hello qrdrop"));

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        stop_server(&state).await;
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn serves_gallery_list_and_ranged_view() {
        let dir = std::env::temp_dir().join(format!("lemo-qrdrop-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).await.unwrap();
        let file_path = dir.join("hello.txt");
        fs::write(&file_path, b"hello qrdrop").await.unwrap();

        let state = AppState::new(dir.clone(), false);
        let info = start_server_on(state.clone(), "127.0.0.1", 0)
            .await
            .unwrap();
        let token = info.token.clone();
        let port = info.port;
        let id = "test-file".to_string();
        state.inner.write().await.shared_files.insert(
            id.clone(),
            SharedFile {
                id: id.clone(),
                name: "hello.txt".into(),
                path: file_path.to_string_lossy().to_string(),
                size: 12,
                mime: "text/plain".into(),
                target_device: None,
            },
        );

        let guest = http_request(port, &format!("/s/{token}"), "").await;
        assert!(guest.starts_with("HTTP/1.1 200"));
        assert!(guest.contains("lemo.QrDrop"));
        assert!(guest.contains("From this PC"));

        let list = http_request(port, &format!("/api/shared-files?token={token}"), "").await;
        assert!(list.starts_with("HTTP/1.1 200"));
        assert!(list.contains("hello.txt"));

        let view = http_request(
            port,
            &format!("/api/shared-files/{id}/view?token={token}"),
            "Range: bytes=0-4\r\n",
        )
        .await;
        assert!(view.starts_with("HTTP/1.1 206"));
        assert!(view.to_lowercase().contains("content-range: bytes 0-4/12"));
        assert!(view.ends_with("hello"));

        stop_server(&state).await;
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn targeted_file_only_visible_to_selected_device() {
        let dir = std::env::temp_dir().join(format!("lemo-qrdrop-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).await.unwrap();
        let file_path = dir.join("note.txt");
        fs::write(&file_path, b"phone only").await.unwrap();

        let state = AppState::new(dir.clone(), false);
        let info = start_server_on(state.clone(), "127.0.0.1", 0)
            .await
            .unwrap();
        let token = info.token.clone();
        let port = info.port;
        let id = "targeted-file".to_string();
        state.inner.write().await.shared_files.insert(
            id.clone(),
            SharedFile {
                id: id.clone(),
                name: "note.txt".into(),
                path: file_path.to_string_lossy().to_string(),
                size: 10,
                mime: "text/plain".into(),
                target_device: Some("phone-a".into()),
            },
        );

        let mine = http_request(
            port,
            &format!("/api/shared-files?token={token}&device=phone-a"),
            "",
        )
        .await;
        assert!(mine.starts_with("HTTP/1.1 200"), "{mine}");
        assert!(mine.contains("note.txt"), "{mine}");

        let other = http_request(
            port,
            &format!("/api/shared-files?token={token}&device=phone-b"),
            "",
        )
        .await;
        assert!(other.starts_with("HTTP/1.1 200"), "{other}");
        assert!(!other.contains("note.txt"), "{other}");

        let view = http_request(
            port,
            &format!("/api/shared-files/{id}/view?token={token}&device=phone-b"),
            "",
        )
        .await;
        assert!(view.starts_with("HTTP/1.1 404"), "{view}");

        let download = http_request(
            port,
            &format!("/api/shared-files/{id}/download?token={token}&device=phone-b&d=attempt-1"),
            "",
        )
        .await;
        assert!(download.starts_with("HTTP/1.1 404"), "{download}");

        stop_server(&state).await;
        let _ = fs::remove_dir_all(&dir).await;
    }
}
