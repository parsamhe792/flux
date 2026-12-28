# Flux

**A simple, Mac-like download manager for Windows.**

Flux is a small, focused download manager with a frosted Liquid-Glass
interface (Dark & Light modes), macOS-style window controls, an optional
lightweight Chrome/Edge/Brave extension, and a real multi-connection
download engine under the hood.

> **Status: early beta (v0.1.0).** Flux already downloads real files and is
> used daily by its author, but it is young software. Expect rough edges,
> and please report them (see [Feedback](#feedback)).

## Download

Grab the latest installer or portable zip from
[GitHub Releases](../../releases).

- **Installer** (`Flux-Setup.exe`) — recommended (includes the browser extension inside!).
- **Portable** (`Flux-Portable.zip`) — unzip anywhere and run `Flux.exe`. Keep `aria2c.exe` next to it.
- **Browser Extension** (`Flux-Extension.zip`, already bundled inside `Flux-Setup.exe` and `Flux-Portable.zip`).

Flux is not code-signed yet, so Windows SmartScreen may warn on first run.
Choose **More info → Run anyway** if you trust the download source.

## Features

- **Segmented downloading** — up to **8 parallel connections per file**
  (via the bundled [aria2](https://aria2.github.io/) engine), with
  automatic fallback to a single connection when a server doesn't support
  range requests.
- **Pause / resume** — interrupted downloads continue from where they
  stopped. Reopening Flux never auto-resumes; downloads wait until you
  press Play.
- **Speed limit** — presets from 100 KB/s to 10 MB/s plus a custom value,
  applied immediately, even mid-download, and remembered across restarts.
- **System tray** — closing the window during a download asks whether to
  minimize to the tray (downloading continues in the background) or close
  completely (downloads stop and can be resumed later).
- **Completion notification** — a Windows notification when a download
  finishes while Flux is hidden or unfocused; clicking it brings Flux back.
- **Cancel confirmation** — cancelling an active download always asks
  first, so a misclick can't kill a nearly-finished file.
- **Browser extension (Chrome / Edge / Brave)** — right-click **"Download with Flux"**, automatic file download handoff (forwarding cookies & referer, with automatic fallback to Chrome if Flux is closed), and a floating glass download button on direct HTML5 web videos.
- **Frosted Liquid-Glass UI** — Dark Midnight Glass & Light Icy Alpine modes, live speed sparkline, `Ctrl+V` smart paste, and centered macOS traffic-light window controls.
- **Open file / Show in folder & custom download folder** — pick where files save and open completed files directly in Windows Explorer.
- **Single-instance & clean shutdown** — reopening Flux focuses the running tray window instead of spawning a duplicate engine.
- **No accounts, no telemetry.** Direct HTTP/HTTPS links and direct HTML5 videos (adaptive HLS/YouTube streams are not bundled to keep Flux ultra-lightweight).

## Browser Extension Setup (Chrome / Edge / Brave)

Just click the **puzzle icon (🧩)** in Flux's left bar for the built-in 3-step guide:

1. Open `chrome://extensions` (or `edge://extensions`) and enable **Developer mode** (top-right).
2. In Flux, click **Open Extension Folder** — Windows Explorer opens with the `extension` folder already highlighted.
3. **Drag & drop** that `extension` folder straight onto the Chrome extensions page — Flux immediately shows **Connected ✓**!

## Tech stack

- [Tauri 2](https://tauri.app/) (Rust shell, Windows WebView2)
- [React](https://react.dev/) + [TypeScript](https://www.typescriptlang.org/) + [Vite](https://vitejs.dev/)
- [aria2](https://aria2.github.io/) as the download engine, run as a
  sidecar process and driven over its JSON-RPC interface on `127.0.0.1`
  with a per-launch random secret.

## Build from source

### Prerequisites (Windows)

- [Node.js](https://nodejs.org/) LTS
- [Rust](https://rustup.rs/) stable with the MSVC toolchain
  (`x86_64-pc-windows-msvc`)
- Visual Studio Build Tools with the **Desktop development with C++**
  workload (includes the Windows SDK)
- WebView2 runtime (preinstalled on up-to-date Windows 10/11)

### aria2 sidecar

Flux bundles the official aria2 binary; it is not committed to this repo.

1. Download the aria2 Windows 64-bit release
   (`aria2-1.37.0-win-64bit-build1.zip`) from
   [aria2 releases](https://github.com/aria2/aria2/releases).
2. Take `aria2c.exe` from the zip, rename it to
   `aria2c-x86_64-pc-windows-msvc.exe`, and place it in
   `src-tauri/binaries/`.

### Run / build

```powershell
npm install
npm run tauri dev     # development
npm run tauri build   # NSIS installer in src-tauri/target/release/bundle/nsis/
```

The frontend can also run in a plain browser (`npm run dev`) in demo mode,
or against an aria2c you started manually — copy `.env.example` to `.env`
and adjust.

## Roadmap

- **Auto-update via GitHub Releases** — Flux will check for new signed
  releases and ask before installing; it will never close itself during an
  active download. (Tauri updater plugin + signing keys land here.)
- Download queue with concurrent-download limits
- Open file / open folder actions, per-download options
- Friendlier errors for expired links and duplicate filenames
- Code signing to remove the SmartScreen warning

## Feedback

Found a bug or have an idea? Please open an
[issue](../../issues) — include your Windows version, what you did, and a
screenshot if something looks wrong. Feature requests are welcome too.

## License

Flux's own code is released under the [MIT License](LICENSE).

### Third-party

Flux ships with an unmodified [aria2](https://aria2.github.io/) binary as
a separate executable. aria2 is licensed under the
[GNU GPLv2](https://github.com/aria2/aria2/blob/master/COPYING); its source
code is available from the [aria2 project](https://github.com/aria2/aria2).
