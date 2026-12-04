<p align="center">
  <img src="docs/brand/rehear-app-icon-256.png" width="128" height="128" alt="rehear. icon">
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/brand/rehear-logo-horizontal-off-white.svg">
    <img src="docs/brand/rehear-logo-horizontal-preto.svg" width="280" alt="rehear.">
  </picture>
</p>

<p align="center"><strong>Hear what just happened.</strong></p>

<p align="center">
  <a href="README.md">Português</a> · English
</p>

---

**rehear.** gives your PC a short memory for sound. It sits in the taskbar notification
area and keeps the last few minutes of system audio and microphone. When something is
worth keeping, a click or a shortcut saves what just happened: the last 30 seconds,
1 minute, 5 minutes or the whole buffer. Whatever is not saved expires.

This is the **Windows 10 22H2 / Windows 11** version (x64 and ARM64), written in Rust. It
follows the behaviour and architecture of the [Mac version](https://github.com/gaia-j/rehear-mac).

- **Retroactive:** decide what to keep after you hear it.
- **Two sources, in sync:** system and microphone on separate tracks, aligned on the same
  clock (QPC). Export mixed, separate or both, as M4A or WAV.
- **Unobtrusive:** just a tray icon, no main window, no taskbar button; few wake-ups per
  second and no UI loaded while only the tray is active.
- **Private:** everything stays local. No network, no account, no telemetry.
- **Native:** WASAPI (process or endpoint loopback) and Media Foundation (AAC and M4A). No
  Electron, no FFmpeg, no virtual driver.

## Contents

- [Requirements](#requirements)
- [Build](#build)
- [Install](#install)
- [Code signing](#code-signing)
- [Permissions](#permissions)
- [Usage](#usage)
- [Architecture](#architecture)
- [Tests](#tests)
- [Dependencies](#dependencies)
- [Validation status and limitations](#validation-status-and-limitations)

## Requirements

- Windows 10 22H2 or Windows 11, x64 or ARM64.
- To build:
  - stable Rust (1.80+), via `rustup`;
  - Visual Studio 2022 Build Tools with "Desktop development with C++" (MSVC and Windows
    SDK). The SDK provides `rc.exe`, used for icons and the manifest.
  - For ARM64: "MSVC ARM64 build tools" and `rustup target add aarch64-pc-windows-msvc`.
- Windows **N** editions need the *Media Feature Pack* (it provides the AAC encoder).

## Build

```powershell
git clone <this repository> rehear-win
cd rehear-win
cargo test --workspace                      # core + Media Foundation tests
cargo build --release -p rehear-windows     # target\release\rehear.exe
```

Both executables (x64 and ARM64), with optional signing:

```powershell
.\scripts\build-release.ps1
.\scripts\build-release.ps1 -CertThumbprint <certificate thumbprint>
```

`rehear-core` does not depend on Windows: `cargo test -p rehear-core` runs on any OS,
without audio hardware. `build-release.ps1` links the C runtime statically
(`RUSTFLAGS=-C target-feature=+crt-static`), so release builds need no Visual C++
Redistributable. To get the same for every `cargo build`, create `.cargo/config.toml`:

```toml
[target.'cfg(all(windows, target_env = "msvc"))']
rustflags = ["-C", "target-feature=+crt-static"]
```

The GitHub Actions workflow is in `docs/ci/github-actions-ci.yml`. To enable it, copy it to
`.github/workflows/ci.yml`.

## Install

`rehear.exe` is a single file, with no installer:

1. Copy it to a permanent folder, e.g. `%LOCALAPPDATA%\Programs\rehear\rehear.exe`.
2. Run it. The icon appears in the notification area (maybe under the `^` overflow; drag it
   onto the taskbar to keep it visible).
3. In **Ajustes… › Geral**, tick **Iniciar com o Windows**. This writes the `rehear` value
   under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`. Tick it again if you move the
   executable.

To uninstall: untick it, quit from the menu, and delete the executable, `%APPDATA%\rehear`
(settings) and `%LOCALAPPDATA%\rehear` (temporary files and log).

## Code signing

Unsigned executables downloaded from the internet trigger **SmartScreen** ("Windows
protected your PC"). To distribute:

- Sign with a code-signing certificate (OV or EV) using `signtool` from the Windows SDK,
  always with a timestamp:

  ```powershell
  signtool sign /sha1 <thumbprint> /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 rehear.exe
  ```

  `scripts\build-release.ps1 -CertThumbprint ...` does this.
- **EV** certificates get SmartScreen reputation immediately. With **OV**, the warning fades
  as more people download the file.
- **Azure Trusted Signing** is an alternative to owning a certificate.
- For personal use, an executable built on the same machine is not marked as downloaded
  and does not trigger SmartScreen.

## Permissions

- **Microphone:** Windows can block desktop apps in *Settings › Privacy & security ›
  Microphone*. Three switches matter:
  - "Microphone access" (for the device);
  - "Let apps access your microphone";
  - "Let desktop apps access your microphone".

  rehear. reads them from the registry (`CapabilityAccessManager\ConsentStore\microphone`)
  and also handles `E_ACCESSDENIED` when opening the device. When access is blocked, the
  menu and Ajustes show it, with a shortcut to `ms-settings:privacy-microphone`.
- **System audio:** no permission needed. WASAPI loopback captures what plays on the output.
- **Global shortcuts:** `RegisterHotKey`, no permission and no keyboard hook.

## Usage

Left- or right-click the icon:

- state and level of each source, available duration;
- **Save last 30 s / 1 min / 5 min / everything**;
- **Format** (M4A / WAV) and **Content** (mixed, separate, both);
- **Pause / Resume**, **Ajustes…**, **Open recordings folder**, **Quit**.

The icon shows the state: Sound Recall (capturing), pause, warning (error or microphone
blocked), down arrow (saving), check mark (saved). The light or dark variant follows the
taskbar theme. The tooltip reads, for example, "rehear. — 4:32 disponíveis". The UI is in
Brazilian Portuguese.

Default global shortcuts (configurable in **Ajustes › Atalhos**):

| Action | Shortcut |
|---|---|
| Save last 30 s | Ctrl+Alt+Shift+1 |
| Save last 1 min | Ctrl+Alt+Shift+2 |
| Save last 5 min | Ctrl+Alt+Shift+3 |
| Save whole buffer | Ctrl+Alt+Shift+0 |

Ctrl+Alt alone is avoided because it equals AltGr on many layouts. If another app already
owns a combination, rehear. marks it as "em uso" (in use).

Files go to `%USERPROFILE%\Music\rehear` (configurable), named like on the Mac:
`rehear 2026-12-04 11-23-45 - Mix.m4a`, `... - Sistema.m4a`, `... - Microfone.m4a`. After a
successful save, the saved audio leaves the buffer except its last 3 s. The next save does
not repeat the previous one, and it does not start on a hard cut either.

Settings live in `%APPDATA%\rehear\settings.ini` (`key=value` text).

## Architecture

```
capture thread (MMCSS "Pro Audio")  →  lock-free SPSC ring buffer  →  processing thread
  WASAPI, polled every 100 ms,           QPC timestamp per block          (waitable timer 1 s,
  only copies samples                                                       300 ms tolerance)
                                                                            → resample to 48 kHz (if needed)
                                                                            → drift correction
                                                                            → continuous AAC (Media Foundation)
                                                                            → ~10 s segments (RAM or disk)
                                                                            → expiry
export (own thread) → immutable snapshots → on-demand decoding → mix + limiter → WAV / M4A
```

Two crates:

- **`rehear-core`**: everything OS-independent, tested on any machine. The codec is behind
  a trait (`codec::Codec`), ready for a future `rehear-linux` with PipeWire and Opus.
- **`rehear-windows`**: WASAPI capture, Media Foundation codec and M4A, tray, menu,
  Ajustes, shortcuts, autostart and system events.

| Mac | Windows |
|---|---|
| Core Audio Process Tap | WASAPI **process loopback** (`ActivateAudioInterfaceAsync`, `PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE`): everything except rehear. itself. Windows 10 build 20348+ / Windows 11. On Windows 10 22H2 it falls back to the default output's endpoint loopback |
| AVAudioEngine | Shared-mode WASAPI with device selection |
| `mach_absolute_time` | `pu64QPCPosition` from `IAudioCaptureClient::GetBuffer` (QPC, 100 ns units) |
| ARRingBuffer.c | `rehear_core::ring`: same record layout, in Rust, with type-separated producer/consumer halves |
| AVAudioConverter (resample) | Asks WASAPI for 48 kHz (`AUTOCONVERTPCM`). If refused, uses the mix format and `rehear_core::resampler` (Kaiser-windowed sinc, zero time offset) |
| AVAudioConverter (AAC) | Media Foundation AAC MFTs, raw 1024-frame packets |
| AVAudioFile | `IMFSinkWriter` (M4A) and an in-house WAV writer (24-bit PCM, `WAVE_FORMAT_EXTENSIBLE`) |
| Core Audio listeners | `IMMNotificationClient` and `AUDCLNT_E_DEVICE_INVALIDATED` (new run) |
| NSWorkspace sleep/wake | `WM_POWERBROADCAST` (`PBT_APMSUSPEND` / `PBT_APMRESUMEAUTOMATIC`) |
| Carbon `RegisterEventHotKey` | `RegisterHotKey` |
| SMAppService | `HKCU\...\Run` |
| SwiftUI MenuBarExtra | `Shell_NotifyIconW` (version 4) and a Win32 menu |

Kept from the Mac version:

- **Nothing blocks the audio thread:** no allocation, lock, disk or encoding. A full ring
  drops and counts the block.
- **Time model:** inside a run, sample `k` is at `anchor + k/48000` on the QPC clock.
- **Same drift correction:**
  - exponential moving average of the error (α = 0.05);
  - one sample duplicated or dropped per block above 0.5 ms;
  - gaps above 50 ms become silence, or the overlap is discarded;
  - above 5 s, a new run starts.

  One difference: an overlap longer than one block is now discarded **in full**. On the
  Mac, the remainder under 50 ms was left to the 1-sample-per-block correction, which took
  tens of seconds. A test covers this.
- **Silent loopback:** WASAPI delivers no packets while nothing plays. The capture thread
  writes sample-less silence records up to ~100 ms before "now". When sound resumes it
  fills the exact gap, so the buffer tracks real time without new runs.
- **Continuous AAC per run:** the encoder + decoder latency is measured with an impulse at
  start-up. Decoding from mid-buffer uses 3 pre-roll packets.
- **Export never stops capture:** segments are immutable `Arc`s. A segment file that
  expires during an export is deleted when the last reference goes away.
- **Limiter:** instant attack, 150 ms release, −1 dBFS ceiling, then a clamp.
- **Clean-up:** each run uses `%LOCALAPPDATA%\rehear\Sessions\<uuid>`. Old sessions are
  deleted at start-up, the current one on quit (also at log-off, via `WM_ENDSESSION`).

**Energy:**

- Capture threads wake ~10×/s (1 s WASAPI buffer), not 100×/s.
- Processing runs in batches, once per second, on a coalescable waitable timer.
- The tooltip refreshes every 1 s while the buffer fills and every 5 s afterwards.
- Level meters and 4 Hz refresh only while the menu or Ajustes are open.
- The settings window exists only while open.

**UI choice:** tray and menu are Win32. Ajustes is plain Win32 with Common Controls v6
(tabs, trackbars, the native hot-key field, progress bars), per-monitor DPI v2 and the
system font. Reasons:

- no dependency and no runtime;
- native look on Windows 10 and 11;
- created on demand, so it costs nothing while only the tray is active.

Cross-platform toolkits would add megabytes and a rendering runtime for a window that is
rarely open. The Linux port needs its own tray/indicator integration anyway, and the shared
logic already lives in `rehear-core`.

## Tests

```powershell
cargo test --workspace
```

- **`rehear-core`** (47 tests, any OS, with a lossless test codec that requires pre-roll):
  - ring buffer (round trip, overflow, wrap-around, concurrency);
  - rolling buffer and expiry, disk mode;
  - sync with different rates and start times;
  - ±hundreds of ppm drift, gaps and overlaps;
  - export without clipping, continuity across segments;
  - discard after save with 3 s overlap;
  - settings.
- **`rehear-windows`** (Windows only, no audio device needed):
  - Media Foundation AAC delay measurement;
  - encoder/decoder round trip;
  - full pipeline with real AAC (±1 ms alignment);
  - M4A read back with the right duration.

## Dependencies

| Crate | Why |
|---|---|
| [`windows`](https://crates.io/crates/windows) + `windows-core` (Microsoft) | Official Windows API bindings. The only runtime dependency |
| [`embed-resource`](https://crates.io/crates/embed-resource) (build only) | Compiles the `.rc` (icons, manifest, version) with the SDK's `rc.exe`. Cargo cannot link resources by itself |

`rehear-core` has no dependencies.

## Validation status and limitations

- `rehear-core`: all 47 tests pass (Linux).
- `rehear-windows`: passes the compiler's type-check for `x86_64-pc-windows-msvc` and
  `aarch64-pc-windows-msvc`. API signatures were checked against `windows` 0.62.2.
  **Still to do on a Windows PC:** `cargo test --workspace` (Media Foundation tests) and a
  manual run with real audio. Things to watch:
  - whether process loopback starts on Windows 11 (on Windows 10 22H2 the fallback is
    expected; it is logged);
  - how a blocked microphone shows up (activation error or silence). Detection covers
    both: registry and `E_ACCESSDENIED`;
  - whether each AAC encoder output sample is exactly one packet (checked by a test).
- The Sound Recall SVGs referenced by the brief do not exist in the Mac repository. They
  were redrawn from the 36 px menu-bar template.
- With *Modern Standby*, Windows does not always send `PBT_APMSUSPEND`. The time gap on
  wake then opens a new run, and the buffer stays valid.
- Multichannel (5.1/7.1) only occurs in the fallback without `AUTOCONVERTPCM`. Capture then
  uses front left/right.
- Diagnostic log: `%LOCALAPPDATA%\rehear\rehear.log` (1 MB cap, local only).
