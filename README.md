<p align="center">
  <img src="assets/capstan-icon.png" alt="Capstan Icon" width="112" />
</p>

<h1 align="center">Capstan</h1>

<p align="center">
  <strong>A lightweight, high-performance native desktop screen recorder written in Rust.</strong>
</p>

<p align="center">
  <a href="https://github.com/AftermathLK/capstan/releases"><img src="https://img.shields.io/github/v/release/AftermathLK/capstan?include_prereleases&style=flat-square&color=41C8FF" alt="Release" /></a>
  <a href="https://github.com/AftermathLK/capstan/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/AftermathLK/capstan/ci.yml?style=flat-square" alt="CI" /></a>
  <a href="LICENSE-MIT"><img src="https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-blue?style=flat-square" alt="License" /></a>
</p>

> **Public Beta (`v0.1.0-beta.1`):** Currently targeting **Windows 10 (1903+) & Windows 11** via native Windows Graphics Capture (WGC) and WASAPI, with clean backend traits (`CaptureBackend`, `AudioBackend`, `EncoderBackend`) designed so Linux/Wayland (`PipeWire` + `xdg-desktop-portal`) support can be added cleanly.

---

## Why Capstan?

Most screen recorders are either bloated Electron/WebView wrappers or heavy broadcast suites that take a dozen clicks just to grab a quick clip. **Capstan** compiles to a single ~9.5 MB native Rust binary with a sleek, hovering vertical micro-dock that stays out of your way—and out of your recordings.

---

## Features

### Capture & Framing
- **Full Monitor Capture** with multi-monitor display selection.
- **Window Capture** to cleanly record a specific application window.
- **Live region capture** keeps the desktop and dock visible. The outline and dimensions follow the pointer one pixel at a time. Press `1` for freeform, `2` for 16:9, `3` for 9:16 or `4` for square. Release to confirm or use Esc or right-click to cancel. On release, Capstan rounds odd widths and heights down by one pixel for video encoding.
- **Capture exclusion** uses `WDA_EXCLUDEFROMCAPTURE` by default when the dock can overlap the recorded area. The recording panel shows whether the dock is outside the selected region or excluded by Windows.

### Vertical Floating Micro-Dock & Controls
- **Compact, resizable dock** with a dark Material-inspired theme, coral Record button and mint highlights for active controls. The timer and audio meters have dedicated space so the controls stay in place when recording starts.
- **Move and resize** by dragging the dots at the top or the diagonal grip at the bottom left. Double-click the dots to snap to the right edge. Double-click the resize grip to reset the current view to its default size. The dock starts at 52 × 368 logical pixels and shrinks to 44 × 312. Capstan remembers the dock and Settings sizes separately.
- **Visibility during recording** is controlled by **Settings → Recording → Keep dock visible while recording**. This is on by default, including when recording starts from the tray. Use the minus button to hide the dock manually, left-click the tray icon to toggle it, or right-click for the recording menu.
- **Region selection** leaves the dock on screen. When the dock is clear of the crop, Capstan can leave it visible without asking Windows to hide it from capture. If the dock disappears on a mirrored or remote display, turn off **Settings → Recording → Exclude dock from video** and move it outside the region before recording.
- **Drift-Free Pause / Resume:** A shared start/stop/pause-gated monotonic clock (`RecordingClock`) freezes and resumes video and all audio tracks in lockstep into a single continuous file.
- **Auto-Stop Failsafe:** Configurable maximum active recording duration (default **30 minutes**, adjustable `Off` / `15m` / `30m` / `60m` / custom up to `480m`) monitored by a background watchdog so unattended recordings never fill your disk.
- **Cursor & Visual Cues:** Toggleable cursor capture, soft cursor highlight halo, and left/right click-ripple animations.
- **3-Second Pre-Roll Countdown:** Toggleable transparent, click-through countdown overlay.
- **Global Hotkeys & System Tray:** Customizable shortcuts (defaults: `Ctrl+Shift+R` Start/Stop, `Ctrl+Shift+P` Pause/Resume, `Ctrl+Shift+S` Region Select), custom tray icon with live Recording/Paused status badge, and minimize-to-tray support.

### Audio Routing
- **Independent System Audio (WASAPI Loopback) & Microphone** device selectors, live volume sliders, mute toggles, and real-time VU meters.
- **Multi-Track Container Output:** Records Track 0 (`Mixed Audio`) alongside separate `System Audio` and `Microphone` tracks in `.mkv` / `.mp4` so levels can be adjusted later in any video editor.

### Output Formats & Post-Processing
- **Crash-Safe `.mkv` Recording + Optional Auto-Remux to `.mp4`:** Writes flushed Matroska clusters while recording, then optionally stream-copy remuxes to `+faststart` `.mp4` on stop.
- **Hardware-Accelerated Encoding:** Auto-detects `h264_nvenc` / `hevc_nvenc`, `h264_qsv` / `hevc_qsv`, and `h264_amf` / `hevc_amf` with software `libx264` / `libx265` fallback.
- **Target File Size Mode (Share-Ready):** Automatic bitrate & resolution calculator with 2-pass H.264 encoding for `10 MB`, `25 MB`, `50 MB`, or custom MB caps (ideal for Discord/email).
- **Web & Documentation Exports:** VP9 + Opus `.webm` and 2-pass palette-optimized `.gif`.
- **In-App Quick Trim:** Start/End trim sliders immediately after stopping so dead air can be snipped without opening an external editor.

---

## Quick Start

### 1. Install FFmpeg
Capstan uses a managed `ffmpeg` sidecar (checks next to `capstan.exe` first, then `PATH`):
```powershell
winget install Gyan.FFmpeg
```

### 2. Download or Build
- **Prebuilt Beta Binary:** Grab the latest `.zip` from [GitHub Releases](https://github.com/AftermathLK/capstan/releases) and run `capstan.exe`.
- **Build from Source:**
  ```powershell
  git clone https://github.com/AftermathLK/capstan.git
  cd capstan
  cargo run --release
  ```

### Verification & Tests
```powershell
# Run unit & live Win32 overlay tests
cargo test

# On an interactive Windows desktop, include picker timing and transparency checks
cargo test --release --locked region_overlay -- --include-ignored --nocapture --test-threads=1

# Run headless end-to-end verification (captures MKV + exercises all export pipelines)
cargo run -- --self-test --duration 3 --with-audio --pause-test --test-postprocess
```

The sustained drag test sends 120 single-pixel moves over one second. It counts updates submitted to Windows DirectComposition and measures the time to handle each message. The number of frames you see also depends on your display and the desktop compositor.

---

## Architecture

```text
src/
├── main.rs                  # Entrypoint, CLI self-test, eframe (wgpu) bootstrap
├── app.rs                   # Recording engine & session coordinator
├── clock.rs                 # Shared A/V start/stop/pause-gated monotonic clock
├── config.rs                # Persistent TOML settings
├── capture/                 # CaptureBackend trait, WGC Windows backend, cursor halo/ripples
├── audio/                   # AudioBackend trait, WASAPI loopback/mic, 20ms multi-track mixer
├── encoder/                 # EncoderBackend trait, HW encoder prober, named-pipe FFmpeg muxer
├── postprocess/             # Async worker: MKV->MP4 remux, quick-trim, 2-pass target-MB, WebM, GIF
└── ui/                      # Resizable dock, theme, live region overlay, countdown, trim UI, tray/hotkeys
```

---

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).

---

## Support

If Capstan saves you time or you enjoy using it, consider supporting development on Ko-fi:

[![Support me on Ko-fi](https://img.shields.io/badge/Support%20on-Ko--fi-FF5E5B?style=for-the-badge&logo=ko-fi&logoColor=white)](https://ko-fi.com/aftermathlk)
