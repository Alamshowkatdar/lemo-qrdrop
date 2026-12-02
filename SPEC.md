# lemo.QrDrop — Product Spec (Draft)

## Summary
lemo.QrDrop is a desktop app that runs on a PC and lets nearby users transfer files to/from that PC by scanning a QR code. The other device uses a browser-based UI—no app install required.

**MVP target:** LAN-only, bidirectional transfer, ephemeral sessions.

## Goals
- Make local file transfer fast and frictionless: scan QR, open page, send/receive files.
- Avoid requiring an app install on the secondary device.
- Keep the PC in control of what is shared and where incoming files are saved.

## Non-goals (MVP)
- Internet/NAT traversal or relay-based remote transfers.
- User accounts, cloud sync, or persistent shared libraries.
- End-to-end encrypted multi-user collaboration.
- Mobile/secondary-device native app.

## Key Decisions (Confirmed Defaults)
| Area | Decision |
|---|---|
| Network scope | LAN/local network only |
| Direction | Bidirectional (upload to PC, download from PC) |
| Session | Ephemeral; active while app runs; new QR/token per session |
| Stack | Tauri + React/TypeScript (desktop shell + web UI) |
| Install on other device | None; browser UI via QR URL |
| Incoming file location | Configurable inbox folder (default: app-chosen Downloads/subfolder) |
| Upload approval | Auto-accept in MVP; optional PC approval as MVP+1 |

## Primary Users & Use Cases
- **PC owner/host:** Wants to quickly receive photos/files from phone or let someone download files from their PC.
- **Guest/device user:** Scans QR and uses phone/laptop browser to upload or download without installing anything.

**Core use cases:**
1. Phone → PC: scan QR, select files in browser, upload to PC inbox.
2. PC → Phone: host selects files to share, guest scans QR, downloads selected files.
3. Multi-file transfer with visible progress and completion status.

## UX Flow

### Host (PC app)
1. Launch app.
2. App starts local transfer server and shows:
   - QR code containing session URL (e.g. `http://<lan-ip>:<port>/s/<token>`)
   - Session status (active, connected clients, transfer activity)
   - Inbox folder setting
   - Shared files list / “Share files” action
3. Host can:
   - Add/remove files available for download
   - Open inbox folder
   - Stop session / quit app (invalidates session)
4. Incoming transfers appear in a transfer list with progress, filename, size, sender label (generic), and status.

### Guest (Browser UI, mobile-friendly)
1. Scan QR code.
2. Browser opens session page over LAN.
3. Page shows two clear actions:
   - **Send to PC**: file picker / drag-drop, upload progress
   - **Receive from PC**: list of host-shared files, download buttons
4. Transfer progress and success/error states are shown inline.
5. If session expires, page shows a clear “Session ended / scan new QR” message.

### Key UI States
- Session starting / ready / error (port bind, network unavailable)
- No shared files available
- Upload in progress / completed / failed / canceled
- Download ready / in progress / failed
- Session expired

## Functional Requirements

### MVP
- **F1. Session creation:** Generate cryptographically random session token on app start/session start.
- **F2. QR display:** Render QR for LAN-accessible session URL.
- **F3. Local web server:** Serve guest UI and transfer endpoints on local network.
- **F4. Upload:** Guest can upload one or more files to PC inbox via browser.
- **F5. Download:** Host can share selected files; guest can download them via browser.
- **F6. Transfer progress:** Show per-file progress and status on both host and guest UIs.
- **F7. Session lifecycle:** Session valid only while active; stopping app/session invalidates token.
- **F8. Inbox configuration:** Host can choose/change inbox folder; app persists setting locally.
- **F9. Basic safety:** Prevent path traversal, sanitize filenames, avoid overwriting by auto-renaming.

### MVP+1 / Later
- PC approval prompt for incoming uploads.
- Optional PIN displayed on PC and required in browser.
- Transfer history.
- Folder/zip download.
- Clipboard/text sharing.
- Internet mode via relay with stronger auth/E2E encryption.
- Device-name labels and per-device permissions.

## Non-functional Requirements
- **Usability:** Guest flow works on modern mobile browsers without install.
- **Performance:** Stream/chunk large files; avoid loading whole files into memory.
- **Reliability:** Clear failure states; resumable transfers are a stretch goal, not MVP.
- **Security:** Unguessable token, local-network exposure only in MVP, session expiry on stop.
- **Privacy:** No cloud dependency in MVP; transfers stay on local network.

## Proposed Architecture

### High-level
- **Tauri desktop app (host):** React/TS frontend for host UI; Rust backend for native capabilities.
- **Embedded/local HTTP server:** Serves guest web UI and handles transfer APIs/WebSocket events.
- **Shared session state:** In-memory session/token, shared file registry, transfer status.

### Components
1. **Host UI (React/TS)**
   - QR/session panel, inbox settings, shared-file manager, transfer activity.
2. **Tauri/Rust backend**
   - Session/token management
   - Local HTTP server lifecycle
   - Filesystem access (inbox, shared file reads/writes)
   - Transfer orchestration and event emission
3. **Guest Web UI (React/TS or lightweight static bundle)**
   - Upload/download interface served by local server
   - Progress updates via WebSocket/SSE/polling (WebSocket preferred)

### Data/State (MVP, in-memory + local settings)
- `Session { id, token, port, created_at, expires_on_stop }`
- `SharedFile { id, path, name, size, added_at }`
- `Transfer { id, direction, file_name, size, bytes_transferred, status, error? }`
- `Settings { inbox_dir }` persisted via Tauri store/config.

## API / Protocol Sketch (MVP)
> Exact routes may change during implementation; this defines intent.

### Guest-facing HTTP
- `GET /s/:token` — guest web app shell.
- `GET /api/session` — session validity + capabilities (auth via token/cookie).
- `GET /api/shared-files` — list downloadable files.
- `GET /api/shared-files/:id/download` — stream download.
- `POST /api/uploads` — multipart/chunked upload to inbox.
- `GET /api/transfers` — transfer status (or WS events).

### Realtime
- `WS /api/ws` — transfer progress, shared-file list updates, session expiry.

### Host/Tauri commands (internal)
- `start_session()`, `stop_session()`
- `get_session_info()` (includes QR URL)
- `set_inbox_dir(path)`, `get_settings()`
- `add_shared_files(paths[])`, `remove_shared_file(id)`
- `list_transfers()`

## Security & Safety Considerations
- **Token:** 128-bit+ random, URL-safe; reject invalid/expired tokens.
- **Network exposure:** Bind for LAN access; clearly indicate session is active on local network.
- **File safety:** Sanitize names, prevent directory traversal, enforce unique destination names.
- **Resource limits:** Max concurrent transfers / file size warnings (configurable later).
- **MIME/type handling:** Treat as opaque bytes for MVP; do not execute uploaded files.
- **CORS/origin:** Restrict to session origin where applicable.
- **Future hardening:** HTTPS on LAN is tricky; evaluate self-signed/cert strategy post-MVP. Optional PIN/approval before remote-mode.

## Edge Cases & Risks
- **LAN IP changes / multiple interfaces:** QR URL may be unreachable; provide interface selection or detect best LAN IP.
- **Firewall blocks inbound port:** App should detect and surface actionable error.
- **Phone and PC on different networks:** QR scan opens but cannot connect; show troubleshooting hint.
- **Large files / mobile browser limits:** Use streaming/chunked uploads; test iOS/Android browsers.
- **Duplicate filenames:** Auto-rename (`file (1).ext`).
- **Disk full / permission errors:** Fail gracefully with visible error.
- **Session token leakage:** Short-lived session, regenerate on restart; optional manual “New QR”.

## Milestones

### M0 — Spec & Design (this phase)
- Finalize MVP scope, UX states, and API sketch.
- Decide UI layout and component structure.

### M1 — Project Scaffold
- Initialize Tauri + React/TS app.
- Basic host window with placeholder session panel.

### M2 — LAN Session + Guest UI
- Start local server, generate token, show QR.
- Guest page loads on same LAN and validates session.

### M3 — File Transfers
- Guest upload to inbox with progress.
- Host-shared file download with progress.
- Transfer status on both UIs.

### M4 — Polish & Hardening
- Inbox settings persistence, error states, filename safety.
- Manual QA on Windows + Android/iOS browser.
- Package/build desktop app.

## Open Questions
- Should MVP support **multiple simultaneous guest devices**? (Recommended: yes, basic support.)
- Should host be able to **revoke/regenerate QR** without restarting app? (Recommended: yes.)
- Should we support **drag-drop on host** for sharing files in MVP?
- Initial target OS for first packaged build: Windows first, or macOS/Linux too?
- Do we need **transfer size limits** or warnings in MVP?
