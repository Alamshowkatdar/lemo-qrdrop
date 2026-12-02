use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State, WebSocketUpgrade},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::path::PathBuf;
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::oneshot,
};
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

use crate::session::{
    AppState, SessionInfo, SharedFile, Transfer, WsEvent, generate_token, lan_ip,
};

const GUEST_HTML: &str = include_str!("guest.html");

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

pub async fn start_server(state: AppState, preferred_port: u16) -> Result<SessionInfo, String> {
    // stop existing
    stop_server(&state).await;

    let token = generate_token();
    let ip = lan_ip();
    let listener = TcpListener::bind((ip.as_str(), preferred_port))
        .await
        .or_else(|_| {
            std::net::TcpListener::bind((ip.as_str(), 0))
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
        inner.shared_files.clear();
        inner.transfers.clear();
        inner.approvals.clear();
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
    let tx = {
        let mut inner = state.inner.write().await;
        inner.active = false;
        inner.token.clear();
        inner.port = 0;
        inner.approvals.clear();
        inner.shutdown_tx.take()
    };
    if let Some(tx) = tx {
        let _ = tx.send(());
    }
    let _ = state.events.send(WsEvent::SessionExpired(()));
}

fn router(state: AppState) -> Router {
    Router::new()
        .route("/s/{token}", get(guest_page))
        .route("/api/session", get(get_session))
        .route("/api/shared-files", get(list_shared))
        .route("/api/shared-files/{id}/download", get(download_shared))
        .route("/api/uploads", post(upload))
        .route("/api/transfers", get(list_transfers))
        .route("/api/ws", get(ws_handler))
        .layer(DefaultBodyLimit::max(1024 * 1024 * 1024 * 10)) // 10GB
        .with_state(state)
}

async fn check_token(state: &AppState, token: &str) -> bool {
    let inner = state.inner.read().await;
    inner.active && !token.is_empty() && inner.token == token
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
    let files: Vec<SharedFile> = state
        .inner
        .read()
        .await
        .shared_files
        .values()
        .cloned()
        .collect();
    Json(files).into_response()
}

async fn download_shared(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<TokenQuery>,
) -> Response {
    let token = q.token.unwrap_or_default();
    if !check_token(&state, &token).await {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let file = { state.inner.read().await.shared_files.get(&id).cloned() };
    let Some(file) = file else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = PathBuf::from(&file.path);
    let Ok(f) = fs::File::open(&path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let meta_len = f.metadata().await.map(|m| m.len()).unwrap_or(file.size);

    let transfer_id = Uuid::new_v4().to_string();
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
            },
        );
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
            match reader.read(&mut buf).await {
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
                    if tx
                        .send(Ok(axum::body::Bytes::copy_from_slice(&buf[..n])))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                Err(e) => {
                    fail_transfer(&state_stream, &tid_stream, e.to_string()).await;
                    return;
                }
            }
        }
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
    if let Some(t) = inner.transfers.get_mut(id) {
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
    if let Some(t) = inner.transfers.get_mut(id) {
        t.status = "failed".into();
        t.error = Some(error);
    }
    drop(inner);
    broadcast_transfers(state).await;
}

async fn upload(
    State(state): State<AppState>,
    Query(q): Query<TokenQuery>,
    mut multipart: Multipart,
) -> Response {
    let token = q.token.unwrap_or_default();
    if !check_token(&state, &token).await {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let inbox = { state.inner.read().await.inbox_dir.clone() };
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

        let transfer_id = Uuid::new_v4().to_string();
        let require_approval = state.inner.read().await.require_approval;
        let approval_rx = if require_approval {
            let (tx, rx) = oneshot::channel::<bool>();
            {
                let mut inner = state.inner.write().await;
                inner.transfers.insert(
                    transfer_id.clone(),
                    Transfer {
                        id: transfer_id.clone(),
                        direction: "upload".into(),
                        file_name: final_name.clone(),
                        size: 0,
                        bytes_transferred: 0,
                        status: "pending_approval".into(),
                        error: None,
                    },
                );
                inner.approvals.insert(transfer_id.clone(), tx);
            }
            Some(rx)
        } else {
            {
                let mut inner = state.inner.write().await;
                inner.transfers.insert(
                    transfer_id.clone(),
                    Transfer {
                        id: transfer_id.clone(),
                        direction: "upload".into(),
                        file_name: final_name.clone(),
                        size: 0,
                        bytes_transferred: 0,
                        status: "in_progress".into(),
                        error: None,
                    },
                );
            }
            None
        };
        broadcast_transfers(&state).await;

        if let Some(rx) = approval_rx {
            match tokio::time::timeout(std::time::Duration::from_secs(180), rx).await {
                Ok(Ok(true)) => {
                    let mut inner = state.inner.write().await;
                    inner.approvals.remove(&transfer_id);
                    if let Some(t) = inner.transfers.get_mut(&transfer_id) {
                        t.status = "in_progress".into();
                    }
                    drop(inner);
                    broadcast_transfers(&state).await;
                }
                Ok(Ok(false)) => {
                    fail_transfer(&state, &transfer_id, "Denied by host".into()).await;
                    return (
                        StatusCode::FORBIDDEN,
                        Json(serde_json::json!({"ok": false, "error": "Denied by host"})),
                    )
                        .into_response();
                }
                _ => {
                    fail_transfer(&state, &transfer_id, "Approval timed out".into()).await;
                    return (
                        StatusCode::REQUEST_TIMEOUT,
                        Json(serde_json::json!({"ok": false, "error": "Approval timed out"})),
                    )
                        .into_response();
                }
            }
        }

        match write_field(field, &dest, &state, &transfer_id).await {
            Ok(size) => {
                let mut inner = state.inner.write().await;
                if let Some(t) = inner.transfers.get_mut(&transfer_id) {
                    t.size = size;
                    t.bytes_transferred = size;
                    t.status = "completed".into();
                }
                saved.push(final_name);
            }
            Err(e) => {
                let mut inner = state.inner.write().await;
                if let Some(t) = inner.transfers.get_mut(&transfer_id) {
                    t.status = "failed".into();
                    t.error = Some(e);
                }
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
) -> Result<u64, String> {
    let mut f = fs::File::create(dest).await.map_err(|e| e.to_string())?;
    let mut total: u64 = 0;
    while let Some(chunk) = field.chunk().await.map_err(|e| e.to_string())? {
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
    let transfers: Vec<Transfer> = state
        .inner
        .read()
        .await
        .transfers
        .values()
        .cloned()
        .collect();
    Json(transfers).into_response()
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Query(q): Query<TokenQuery>,
) -> Response {
    let token = q.token.unwrap_or_default();
    if !check_token(&state, &token).await {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    ws.on_upgrade(move |socket| handle_ws(socket, state))
}

async fn handle_ws(socket: axum::extract::ws::WebSocket, state: AppState) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = state.events.subscribe();

    // initial snapshot
    let (files, transfers) = {
        let inner = state.inner.read().await;
        (
            inner.shared_files.values().cloned().collect::<Vec<_>>(),
            inner.transfers.values().cloned().collect::<Vec<_>>(),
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

    let mut send_task = tokio::spawn(async move {
        while let Ok(evt) = rx.recv().await {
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
    let files: Vec<SharedFile> = state
        .inner
        .read()
        .await
        .shared_files
        .values()
        .cloned()
        .collect();
    let _ = state.events.send(WsEvent::SharedFiles(files));
}
