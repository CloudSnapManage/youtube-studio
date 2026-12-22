# Installation

## 1. Prerequisites

| Dependency | Notes |
| --- | --- |
| Linux (Wayland or X11) | Tested on Omarchy/Arch with Wayland. |
| Rust stable + Cargo | `rustup` toolchain; tested with 1.100.1. |
| Tauri 2 system libs | `webkit2gtk-4.1`, `gtk3`, `libsoup3`, `ayatana-appindicator`/StatusNotifier (Quickshell tray works), `librsvg`, `patchelf` for packaging. |
| FFmpeg + FFprobe | Media preparation/mixing/verification. |
| yt-dlp | Asset acquisition. |
| Hyperframes CLI | `~/.local/bin/hyperframes` (v0.10.51 tested); primary renderer. |
| OpenCode | Local service configured at `~/.config/opencode/service.json` with at least one usable model. |
| Qwen3-TTS env | `/home/shrijan/qwen3-tts-env/bin/python` with `qwen-tts` 0.1.1, torch, transformers 4.57.3, soundfile and the cached `Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign` model. No packages are installed by the studio. |
| Python 3 + Pillow | Thumbnail generation (`python/thumbnail.py`). |
| Hermes (optional) | For WhatsApp notifications; `hermes send --list whatsapp` should list a target. |

## 2. Build from source

```bash
cd /home/shrijan/Projects/youtube-studio
cargo build --release -p studio-server -p youtube-studio
```

Binaries: `target/release/studio-daemon` and `target/release/youtube-studio`.

## 3. Run directly (no install)

```bash
./target/release/studio-daemon serve        # loopback 127.0.0.1:47821, data in ~/.local/share/youtube-studio
./target/release/studio-daemon open         # opens tokenized UI URL in browser
./target/release/youtube-studio             # native tray app (attaches to/spawns daemon)
```

Environment overrides: `STUDIO_DATA_DIR`, `STUDIO_PORT`, `STUDIO_DAEMON_BIN` (desktop shell), `RUST_LOG`.

## 4. Per-user install (recommended)

```bash
./packaging/install-local.sh
```

This script:

1. builds release binaries,
2. installs `studio-daemon` and `youtube-studio` into `~/.local/bin`,
3. copies `frontend/`, `python/`, `assets/` and the app icon into `~/.local/share/youtube-studio/app`,
4. installs `youtube-studio.desktop` into `~/.local/share/applications` (with Open Studio in Browser and Stop Studio Daemon actions).

It does **not** install systemd units or the Hermes plugin. Start the daemon with `studio-daemon serve` or install the optional user unit below, then launch **YouTube Studio** from the app launcher.

### Optional: systemd user service

```bash
mkdir -p ~/.config/systemd/user
cp packaging/studio-daemon.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now studio-daemon.service
```

The service uses `%h/.local/bin/studio-daemon serve` and restarts on failure. Logs go to the journal and `<data-dir>/logs/daemon.log`.

## 5. Desktop app behaviour

- On launch, `youtube-studio` checks `<data-dir>/daemon.json` and `/api/health`; if no daemon is running it spawns `studio-daemon serve` and waits for health.
- Closing the window hides it to the tray; the daemon keeps running. Tray menu: **Open Studio** (show window) and **Quit YouTube Studio** (shuts the daemon down via `/api/shutdown`).
- The native window loads the same loopback UI with a bearer token.

## 6. Configuration after install

1. Open **Diagnostics** → Refresh dependencies; verify ffmpeg, yt-dlp, hyperframes, hermes, opencode, qwen3-tts, GPU.
2. **Settings**: choose the default engine mode. In **Settings → OpenCode**, search the models listed by OpenCode, tick the trusted ones (or press **Use** on one) and select the active studio model — live productions cannot start without one, and the OpenCode default is never used silently. Also review the research budget (`research.timeout_seconds`, `research.max_sources`, tool policy) and Qwen python/model/device/dtype, Hyperframes fps/quality, YouTube visibility (default `unlisted`).
3. **Voice Personas**: test a sample to confirm local Qwen3-TTS works on your GPU.
4. **YouTube** (optional): place the OAuth client secret JSON somewhere private (mode 0600), set `youtube.client_secret_path`, click **Connect YouTube** in Diagnostics, complete consent in the browser. The redirect URI must be `http://127.0.0.1:47822/oauth2callback`.
5. **Hermes** (optional): set `hermes.enabled=true`, `hermes.target=whatsapp:<Name>`, and click **Test** in Diagnostics. For inbound WhatsApp commands, review and manually install `packaging/hermes-studio-bridge/` per its README.

## 7. Data and uninstall

- Data lives in `~/.local/share/youtube-studio` (DB, artifacts, projects, downloads, samples, backups, logs, secrets, `api-token`).
- To uninstall the per-user install: remove `~/.local/bin/{studio-daemon,youtube-studio}`, `~/.local/share/applications/youtube-studio.desktop`, and optionally the app resources under `~/.local/share/youtube-studio/app`. Your projects/artifacts remain in the data directory unless you delete it.
- Back up with **Diagnostics → Backup database** before major changes; keep `artifacts/` and `projects/` if you want to retain media.
