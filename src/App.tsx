import { useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { QRCodeSVG } from "qrcode.react";
import "./App.css";

type SharedFile = { id: string; name: string; size: number; mime: string };
type Transfer = { id: string; direction: "upload" | "download"; fileName: string; size: number; bytesTransferred: number; status: string; error?: string | null };
type SessionInfo = { active: boolean; token: string; url: string; port: number; inboxDir: string };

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
  const [transfers, setTransfers] = useState<Transfer[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [inboxInput, setInboxInput] = useState("");
  const [requireApproval, setRequireApproval] = useState(true);

  const refresh = async () => {
    try {
      const [s, sf, tr, settings] = await Promise.all([
        invoke<SessionInfo>("get_session_info"),
        invoke<SharedFile[]>("list_shared_files"),
        invoke<Transfer[]>("list_transfers"),
        invoke<{ inboxDir: string; requireApproval: boolean }>("get_settings"),
      ]);
      const rank = (status: string) => status === "pending_approval" ? 0 : status === "in_progress" ? 1 : 2;
      setSession(s);
      setShared(sf);
      setTransfers(tr.sort((a, b) => rank(a.status) - rank(b.status)));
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
      await invoke("add_shared_files", { paths });
      await refresh();
    } catch (e: any) { setError(String(e?.message || e)); }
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

  const removeFile = async (id: string) => {
    try { await invoke("remove_shared_file", { id }); await refresh(); }
    catch (e: any) { setError(String(e?.message || e)); }
  };

  const qrValue = useMemo(() => session?.active ? session.url : "", [session]);
  const pendingApprovals = transfers.filter(t => t.status === "pending_approval" && t.direction === "upload");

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
          <p className="muted small">Files available for guests to download.</p>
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
                  <div className="muted small">{fmtBytes(f.size)}</div>
                </div>
                <button className="ghost" onClick={() => removeFile(f.id)}>Remove</button>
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
                    <span className={`badge ${t.status}`}>{t.direction} · {t.status === "pending_approval" ? "waiting for approval" : t.status}</span>
                  </div>
                  <div className="muted small">{fmtBytes(t.bytesTransferred)} / {fmtBytes(t.size)} {t.error ? <span className="err"> · {t.error}</span> : null}</div>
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
              <p className="muted small">A device on your network wants to send this file to your PC.</p>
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
