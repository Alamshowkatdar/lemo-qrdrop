use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{RwLock, broadcast, oneshot};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub id: String,
    pub name: String,
    pub kind: String, // "phone" | "tablet" | "desktop" | "device"
    pub connected: bool,
    pub last_seen: u64, // epoch milliseconds
    #[serde(skip)]
    pub connections: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedFile {
    pub id: String,
    pub name: String,
    #[serde(skip)]
    pub path: String,
    pub size: u64,
    pub mime: String,
    /// None means every device can see/download this file.
    pub target_device: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transfer {
    pub id: String,
    pub direction: String, // "upload" | "download"
    pub file_name: String,
    pub size: u64,
    pub bytes_transferred: u64,
    pub status: String, // "in_progress" | "completed" | "failed"
    pub error: Option<String>,
    /// Client-supplied token for one download attempt. Used to reject browser
    /// retries of a download that was cancelled.
    #[serde(skip)]
    pub attempt_id: Option<String>,
    pub device_id: Option<String>,
    pub device_name: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub active: bool,
    pub token: String,
    pub url: String,
    pub port: u16,
    pub inbox_dir: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", content = "payload")]
pub enum WsEvent {
    #[serde(rename = "shared_files")]
    SharedFiles(Vec<SharedFile>),
    #[serde(rename = "shared_changed")]
    SharedChanged(()),
    #[serde(rename = "transfers")]
    Transfers(Vec<Transfer>),
    #[serde(rename = "session_expired")]
    SessionExpired(()),
}

#[derive(Clone)]
pub struct AppState {
    pub inner: Arc<RwLock<Inner>>,
    pub events: broadcast::Sender<WsEvent>,
}

pub struct Inner {
    pub active: bool,
    pub token: String,
    pub port: u16,
    pub inbox_dir: PathBuf,
    pub shared_files: HashMap<String, SharedFile>,
    pub devices: HashMap<String, Device>,
    pub transfers: HashMap<String, Transfer>,
    pub approvals: HashMap<String, oneshot::Sender<bool>>,
    pub cancellations: HashMap<String, CancellationToken>,
    pub cancelled_uploads: HashSet<String>,
    pub cancelled_downloads: HashSet<String>,
    pub require_approval: bool,
    pub shutdown_tx: Option<oneshot::Sender<()>>,
}

impl AppState {
    pub fn new(inbox_dir: PathBuf, require_approval: bool) -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            inner: Arc::new(RwLock::new(Inner {
                active: false,
                token: String::new(),
                port: 0,
                inbox_dir,
                shared_files: HashMap::new(),
                devices: HashMap::new(),
                transfers: HashMap::new(),
                approvals: HashMap::new(),
                cancellations: HashMap::new(),
                cancelled_uploads: HashSet::new(),
                cancelled_downloads: HashSet::new(),
                require_approval,
                shutdown_tx: None,
            })),
            events,
        }
    }
}

pub fn generate_token() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn lan_ip() -> String {
    local_ip_address::local_ip()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|_| "127.0.0.1".to_string())
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_is_128_bit_hex() {
        let token = generate_token();
        assert_eq!(token.len(), 32);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(token, generate_token());
    }

    #[test]
    fn lan_ip_falls_back_to_loopback_or_ip() {
        let ip = lan_ip();
        assert!(!ip.is_empty());
    }
}
