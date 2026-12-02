# lemo.QrDrop

Share files between your PC and any nearby device by scanning a QR code. The other device opens a browser page — no app install needed.

Built with Tauri 2, Rust, React, and TypeScript.

## Features

- **Receive files on your PC** — scan the QR, pick photos, videos, or any files on the phone, and they land in your inbox folder.
- **Send files from your PC** — add files to the shared list and download them from any device on the same network.
- **Connected devices & targeting** — the PC lists every device that opened the session. Pick a device to share a file only with it, or share with everyone. Each device keeps a stable ID and auto-detected name.
- **Photo & video gallery** — the QR page shows shared photos, videos, and files in a clean mobile browser with previews, video playback, search, and filters.
- **Phone-side picker** — big Photos, Videos, and Files buttons open the phone's own picker, then show selected items as thumbnails with checkboxes so you can send only what you want.
- **No install on the guest device** — the app serves a mobile-friendly web page over your local network.
- **Ephemeral sessions** — a new random token/URL each time you start a session. Stopping the app or session invalidates it.
- **Live progress & cancel** — uploads and downloads show progress on both sides, and either side can cancel an active transfer without deleting the shared file.
- **Upload approval popup** — incoming files wait for an Accept/Deny popup on the PC by default (toggleable).
- **Local only** — transfers stay on your LAN. No cloud, no accounts.

## How it works

1. Start the app and click **Start Session**.
2. Scan the QR code with a phone or open the URL on another PC on the same network.
3. Use the browser page to **send to PC** or **receive from PC**.

Incoming files are saved to the configured inbox folder. The default is `Downloads/lemo.QrDrop-Inbox`.

## Development

### Prerequisites

- Node.js 20+ (this project was developed with Node 26)
- Rust stable (1.90+)
- Tauri system dependencies for your OS

#### Linux (Arch)

```bash
sudo pacman -S --needed webkit2gtk-4.1 base-devel
```

#### Linux (Debian/Ubuntu)

```bash
sudo apt update
sudo apt install -y libwebkit2gtk-4.1-dev build-essential curl wget file \
  libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev
```

#### Windows

- Install [Microsoft Visual Studio C++ Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)
- Install [WebView2](https://developer.microsoft.com/microsoft-edge/webview2/) (usually already present on Windows 10/11)
- Install Rust: <https://www.rust-lang.org/tools/install>

### Run

```bash
npm install
npm run tauri dev
```

### Build

```bash
npm run tauri build
```

Bundles are written to `src-tauri/target/release/bundle/`.

- **Linux**: `.deb` and `.AppImage`
- **Windows**: `.msi` and `.exe` (NSIS)

## CI

`.github/workflows/release.yml` builds Linux and Windows installers on GitHub Actions. Pushing a tag like `v0.1.0` publishes a GitHub release with the build artifacts attached.

## Security notes

- The session URL contains a random 128-bit token.
- The server only listens while a session is active.
- Filenames are sanitized and duplicate names are auto-renamed.
- Uploaded files are treated as opaque bytes and never executed.
- This is a LAN tool. Do not expose the port to the public internet. Optional PIN and HTTPS are planned.

## Roadmap

See [`SPEC.md`](./SPEC.md) for the full product spec and planned features.

## License

MIT
