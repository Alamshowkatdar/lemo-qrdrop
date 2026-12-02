import { useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { QRCodeSVG } from "qrcode.react";
import "./App.css";

type SharedFile = { id: string; name: string; size: number; mime: string; targetDevice?: string | null };
type Transfer = { id: string; direction: "upload" | "download"; fileName: string; size: number; bytesTransferred: number; status: string; error?: string | null; deviceName?: string | null };
type Device = { id: string; name: string; kind: string; connected: boolean; lastSeen: number };
type SessionInfo = { active: boolean; token: string; url: string; port: number; inboxDir: string };

function deviceIcon(kind: string) {
  if (kind === "phone") return "📱";
  if (kind === "tablet") return "📲";
  if (kind === "desktop") return "💻";
  return "📶";
}

function fmtBytes(n: number) {
  if (!n) return "0 B";
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0, v = n;
  while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
  return `${v.toFixed(v >= 10 || i === 0 ? 0 : 1)} ${u[i]}`;
}

function App() {
  const [session, setSession] = useState<SessionInfo | null>(null);
  const [shared, setShared] = useState<SharedFile[]>([]);
  const [devices, setDevices] = useState<Device[]>([]);
  const [targetDevice, setTargetDevice] = useState("");
  const [transfers, setTransfers] = useState<Transfer[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [inboxInput, setInboxInput] = useState("");
  const [requireApproval, setRequireApproval] = useState(true);

  const refresh = async () => {
    try {
      const [s, sf, tr, dv, settings] = await Promise.all([
        invoke<SessionInfo>("get_session_info"),
        invoke<SharedFile[]>("list_shared_files"),
        invoke<Transfer[]>("list_transfers"),
        invoke<Device[]>("list_devices"),
        invoke<{ inboxDir: string; requireApproval: boolean }>("get_settings"),
      ]);
      const rank = (status: string) => status === "pending_approval" ? 0 : status === "in_progress" ? 1 : 2;
      setSession(s);
      setShared(sf);
      setTransfers(tr.sort((a, b) => rank(a.status) - rank(b.status)));
      setDevices(dv);
      setTargetDevice(prev => prev && !dv.some(d => d.id === prev) ? "" : prev);
      setInboxInput(s.inboxDir || "");
      setRequireApproval(settings.requireApproval);
    } catch (e) { console.error(e); }
  };

  useEffect(() => { refresh(); const t = setInterval(refresh, 2000); return () => clearInterval(t); }, []);

  const start = async () => {
    setBusy(true); setError(null);
    try { await invoke("start_session"); await refresh(); }
    catch (e: any) { setError(String(e?.message || e)); }
    finally { setBusy(false); }
  };

  const stop = async () => {
    setBusy(true); setError(null);
    try { await invoke("stop_session"); await refresh(); }
    catch (e: any) { setError(String(e?.message || e)); }
    finally { setBusy(false); }
  };

  const saveInbox = async () => {
    if (!inboxInput.trim()) return;
    try { await invoke("set_inbox_dir", { path: inboxInput.trim() }); await refresh(); }
    catch (e: any) { setError(String(e?.message || e)); }
  };

  const openInbox = async () => {
    try { await invoke("open_inbox"); }
    catch (e: any) { setError(String(e?.message || e)); }
  };

  const regenerate = async () => {
    setBusy(true); setError(null);
    try { await invoke("start_session"); await refresh(); }
    catch (e: any) { setError(String(e?.message || e)); }
    finally { setBusy(false); }
  };

  const pickInbox = async () => {
    try {
      const selected = await open({ directory: true, multiple: false });
      if (!selected || Array.isArray(selected)) return;
      setInboxInput(selected);
      await invoke("set_inbox_dir", { path: selected });
      await refresh();
    } catch (e: any) { setError(String(e?.message || e)); }
  };

  const addFiles = async (kind?: "image" | "video") => {
    try {
      const filters = kind === "image"
        ? [{ name: "Photos", extensions: ["jpg", "jpeg", "png", "gif", "webp", "heic", "bmp", "svg", "avif"] }]
        : kind === "video"
          ? [{ name: "Videos", extensions: ["mp4", "mov", "mkv", "webm", "avi", "m4v"] }]
          : undefined;
      const selected = await open({ multiple: true, directory: false, filters });
      if (!selected) return;
      const paths = Array.isArray(selected) ? selected : [selected];
      if (!paths.length) return;
      await invoke("add_shared_files", { paths, targetDevice: targetDevice || null });
      await refresh();
    } catch (e: any) { setError(String(e?.message || e)); }
  };

  const setFileTarget = async (id: string, device: string) => {
    try { await invoke("set_shared_file_target", { id, targetDevice: device || null }); await refresh(); }
    catch (e: any) { setError(String(e?.message || e)); }
  };

  const toggleApproval = async (enabled: boolean) => {
    setRequireApproval(enabled);
    try { await invoke("set_require_approval", { enabled }); await refresh(); }
    catch (e: any) { setError(String(e?.message || e)); }
  };

  const respondUpload = async (id: string, allow: boolean) => {
    try { await invoke("respond_upload", { id, allow }); await refresh(); }
    catch (e: any) { setError(String(e?.message || e)); }
  };

  const cancelTransfer = async (id: string) => {
    try { await invoke("cancel_transfer", { id }); await refresh(); }
    catch (e: any) { setError(String(e?.message || e)); }
  };

  const removeFile = async (id: string) => {
    try { await invoke("remove_shared_file", { id }); await refresh(); }
    catch (e: any) { setError(String(e?.message || e)); }
  };

  const qrValue = useMemo(() => session?.active ? session.url : "", [session]);
  const pendingApprovals = transfers.filter(t => t.status === "pending_approval" && t.direction === "upload");
  const onlineDevices = devices.filter(d => d.connected).length;
  const targetName = targetDevice ? devices.find(d => d.id === targetDevice)?.name || "device" : "everyone";
  const deviceName = (id?: string | null) => id ? devices.find(d => d.id === id)?.name || "device" : null;

  return (
    <main className="app">
      <header className="header">
        <div>
          <h1>lemo.QrDrop</h1>
          <p className="muted">LAN file transfer hub. Scan QR, no app install needed.</p>
        </div>
        <div className="row">
          {!session?.active ? (
            <button className="primary" onClick={start} disabled={busy}>{busy ? "Starting..." : "Start Session"}</button>
          ) : (
            <button className="danger" onClick={stop} disabled={busy}>{busy ? "Stopping..." : "Stop Session"}</button>
          )}
        </div>
      </header>

      {error && <div className="banner error">{error}</div>}

      <section className="panel devices-panel">
        <div className="row between">
          <div>
            <h2>Connected devices</h2>
            <p className="muted small">Devices that opened this session. Pick one to send files only to it, or share with everyone.</p>
          </div>
          <span className="muted small">{onlineDevices} online · {devices.length} known</span>
        </div>
        <div className="device-list">
          <button
            className={!targetDevice ? "device-card active" : "device-card"}
            onClick={() => setTargetDevice("")}
            type="button"
          >
            <span className="device-icon">◎</span>
            <span className="device-info">
              <strong>Everyone</strong>
              <span className="muted small">Any connected device</span>
            </span>
          </button>
          {devices.length === 0 ? (
            <div className="muted small device-empty">No devices yet. Scan the QR code with a phone to connect one.</div>
          ) : devices.map(d => (
            <button
              key={d.id}
              className={`device-card${targetDevice === d.id ? " active" : ""}${d.connected ? "" : " offline"}`}
              onClick={() => setTargetDevice(d.id)}
              type="button"
            >
              <span className="device-icon">{deviceIcon(d.kind)}</span>
              <span className="device-info">
                <strong>{d.name}</strong>
                <span className="muted small">{d.connected ? "Online" : "Offline"} · {d.kind}</span>
              </span>
            </button>
          ))}
        </div>
        <div className="meta-line">
          <span className={`status-dot ${targetDevice ? "on" : "off"}`} />
          New files will be shared with <strong>{targetName}</strong>.
        </div>
      </section>

      <section className="grid">
        <div className="panel qr-panel">
          <h2>Session QR</h2>
          {session?.active && qrValue ? (
            <>
              <div className="qr-wrap"><QRCodeSVG value={qrValue} size={220} bgColor="#ffffff" fgColor="#111318" includeMargin /></div>
              <div className="url-box"><code>{session.url}</code></div>
              <div className="row" style={{ marginTop: 10 }}>
                <button onClick={regenerate} disabled={busy}>New QR</button>
                <span className="muted small">Open the URL on a device on the same network.</span>
              </div>
            </>
          ) : (
            <div className="empty-state">Session not active. Start a session to generate a QR code.</div>
          )}
        </div>

        <div className="panel">
          <h2>Inbox</h2>
          <p className="muted small">Incoming uploads are saved here.</p>
          <div className="row">
            <input className="input" value={inboxInput} onChange={e => setInboxInput(e.target.value)} placeholder="Inbox directory path" />
            <button onClick={pickInbox}>Browse</button>
            <button onClick={saveInbox}>Save</button>
            <button onClick={openInbox}>Open</button>
          </div>
          <div className="meta-line"><span className="muted">Current:</span> <code className="path">{session?.inboxDir || "—"}</code></div>

          <h2 style={{ marginTop: 20 }}>Shared Files</h2>
          <p className="muted small">Files available for guests to download. Currently sharing with <strong>{targetName}</strong>.</p>
          <div className="row wrap">
            <button onClick={() => addFiles()}>Add Files</button>
            <button onClick={() => addFiles("image")}>Add Photos</button>
            <button onClick={() => addFiles("video")}>Add Videos</button>
          </div>
          <div className="list">
            {shared.length === 0 ? <div className="muted small">No shared files.</div> : shared.map(f => (
              <div className="list-item" key={f.id}>
                <div className="list-main">
                  <div className="name">{f.name}</div>
                  <div className="muted small">
                    {fmtBytes(f.size)} · {f.targetDevice ? `Only ${deviceName(f.targetDevice)}` : "All devices"}
                  </div>
                </div>
                <div className="row" style={{ gap: 8, flexShrink: 0 }}>
                  <select
                    className="input target-select"
                    value={f.targetDevice || ""}
                    onChange={e => setFileTarget(f.id, e.target.value)}
                    title="Who can see this file"
                  >
                    <option value="">All devices</option>
                    {devices.map(d => <option key={d.id} value={d.id}>{d.name}</option>)}
                  </select>
                  <button className="ghost" onClick={() => removeFile(f.id)}>Remove</button>
                </div>
              </div>
            ))}
          </div>
        </div>
      </section>

      <section className="panel">
        <h2>Upload approval</h2>
        <p className="muted small">
          Choose whether incoming files are accepted automatically or wait for your decision on this PC.
        </p>
        <div className="choice-row">
          <button
            className={requireApproval ? "choice-btn active" : "choice-btn"}
            onClick={() => toggleApproval(true)}
          >
            <strong>Ask before accepting</strong>
            <span className="muted small">Files wait for Accept / Deny. Safer default.</span>
          </button>
          <button
            className={!requireApproval ? "choice-btn active" : "choice-btn"}
            onClick={() => toggleApproval(false)}
          >
            <strong>Auto-accept</strong>
            <span className="muted small">Files save to the inbox immediately.</span>
          </button>
        </div>
        <div className="meta-line">
          <span className={`status-dot ${requireApproval ? "on" : "off"}`} />
          {requireApproval ? "Approval is required for incoming uploads." : "Uploads are auto-accepted."}
        </div>
      </section>

      <section className="panel">
        <h2>Transfers</h2>
        <div className="list">
          {transfers.length === 0 ? <div className="muted small">No transfers yet.</div> : transfers.map(t => {
            const pct = t.size ? Math.min(100, Math.round((t.bytesTransferred / t.size) * 100)) : (t.status === "completed" ? 100 : 0);
            return (
              <div className="list-item transfer" key={t.id}>
                <div className="list-main">
                  <div className="row between">
                    <div className="name">{t.fileName}</div>
                    <div className="row" style={{ gap: 8, flexShrink: 0 }}>
                      <span className={`badge ${t.status}`}>{t.direction} · {t.status === "pending_approval" ? "waiting for approval" : t.status}</span>
                      {(t.status === "pending_approval" || t.status === "in_progress") && (
                        <button className="ghost small-btn" onClick={() => cancelTransfer(t.id)}>Cancel</button>
                      )}
                    </div>
                  </div>
                  <div className="muted small">{t.deviceName ? `${t.deviceName} · ` : ""}{fmtBytes(t.bytesTransferred)} / {fmtBytes(t.size)} {t.error ? <span className="err"> · {t.error}</span> : null}</div>
                  <div className="progress"><div className="bar" style={{ width: `${pct}%` }} /></div>
                  {t.status === "pending_approval" && t.direction === "upload" && (
                    <div className="row" style={{ marginTop: 10 }}>
                      <button className="primary small-btn" onClick={() => respondUpload(t.id, true)}>Accept</button>
                      <button className="danger small-btn" onClick={() => respondUpload(t.id, false)}>Deny</button>
                    </div>
                  )}
                </div>
              </div>
            );
          })}
        </div>
      </section>

      {pendingApprovals.length > 0 && (
        <div className="modal-backdrop" role="dialog" aria-modal="true" aria-labelledby="approval-title">
          <div className="modal approval-modal">
            <div className="approval-icon">↓</div>
            <div>
              <h2 id="approval-title">Incoming file</h2>
              <p className="muted small">
                {pendingApprovals[0].deviceName
                  ? `${pendingApprovals[0].deviceName} wants to send this file to your PC.`
                  : "A device on your network wants to send this file to your PC."}
              </p>
            </div>
            <div className="approval-file">
              <div className="name">{pendingApprovals[0].fileName}</div>
              <div className="muted small">Waiting for your decision</div>
            </div>
            {pendingApprovals.length > 1 && (
              <div className="muted small">+{pendingApprovals.length - 1} more waiting</div>
            )}
            <div className="modal-actions">
              <button className="danger" onClick={() => respondUpload(pendingApprovals[0].id, false)}>Deny</button>
              <button className="primary" onClick={() => respondUpload(pendingApprovals[0].id, true)}>Accept</button>
            </div>
            <div className="muted small">
              {requireApproval ? "Uploads are paused until you decide." : "Uploads are auto-accepted."}
            </div>
          </div>
        </div>
      )}
    </main>
  );
}

export default App;
