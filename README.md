# bitperfect

[![Windows CI](https://github.com/EON008/bitperfect/actions/workflows/ci.yml/badge.svg)](https://github.com/EON008/bitperfect/actions/workflows/ci.yml)
[![Platform: Windows 10/11](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078D6)](#installation-from-source)
[![Built with Rust & Tauri v2](https://img.shields.io/badge/stack-Rust%20%7C%20Tauri%20v2%20%7C%20SolidJS-orange)](#installation-from-source)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](./LICENSE)

**A Windows audio-only music player engineered for verified bit-perfect playback.**

`bitperfect` bypasses the Windows audio mixer via **WASAPI Exclusive Mode** and delivers lossless audio directly to your DAC at its native sample rate, bit depth, and channel layout — with zero silent resampling, zero forced float conversions, and a built-in cryptographic verification suite.

> **Pre-Release Status:** No prebuilt Windows installers or GitHub Releases are published yet. You can build and run both the desktop app and the headless CLI from source using the instructions below.

---

## Features

- **True Bit-Perfect Output (WASAPI Exclusive)**
  - Event-driven exclusive mode with automatic hardware buffer alignment, plus a timer-polling fallback for legacy drivers.
  - Native integer sample lanes (`16-bit`, `24-bit packed`, `24-in-32` zero-padded, `32-bit`) — never silently resamples or degrades integer PCM through `f32`.
  - Optional WASAPI Shared fallback is strictly opt-in and explicitly marked as non-bit-perfect.
- **Honest Live Signal Path**
  - Inspect the exact active audio chain in real time (`BIT-PERFECT`, `LOSSLESS ZERO-PAD`, or `NON-BIT-PERFECT`), including codec, container, negotiated hardware rate/format, buffer size, and xrun count.
- **Gapless & Mixed-Rate Playback**
  - Sample-accurate gapless transitions between same-format tracks.
  - Clean hardware drain, native sample-rate switching, and configurable DAC clock-lock silence (`0–300 ms`) on mixed-rate transitions.
  - Optional compressed-file RAM preload to eliminate disk/NAS I/O jitter.
- **Audio Formats & CUE Sheets**
  - **Lossless PCM:** FLAC, WAV, ALAC, AIFF, CAF.
  - **DSD:** `.dsf` and `.dff` via **DoP v1.1** over WASAPI Exclusive (with locked unity volume), plus an optional `--features asio` backend crate.
  - **CUE Sheets:** Virtual track playback for single-file album rips with automatic encoding detection (UTF-8, Shift-JIS, GBK, Windows-1252).
  - **Lossy:** MP3, AAC, Vorbis (clearly badged in the Signal Path inspector).
- **Local Library & Windows Integration**
  - Fast SQLite (WAL + FTS5) music library with live folder watching, tag extraction, and cached cover art.
  - Windows **SMTC** media-key & lock-screen support, drag-and-drop queueing, sleep prevention during playback, System Tray with low-footprint tray mode, and configurable **auto-release DAC on pause** so other apps regain audio when paused.
- **Headless CLI & Bit-Exact Verification (`bp-cli`)**
  - Play queues from the terminal, inspect DAC exclusive capabilities, or run `bp-cli verify` to prove bit-exact SHA-256 parity across 16/24/32-bit and DoP test fixtures.

---

## Installation (From Source)

Prebuilt releases are not available yet. Follow the steps below to build `bitperfect` locally on Windows.

### Prerequisites

- **OS:** Windows 10 or Windows 11 (64-bit / `x86_64`)
- **C++ Build Tools:** [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with the **Desktop development with C++** workload and Windows 10/11 SDK
- **Rust:** Stable MSVC toolchain (`1.92+`, `x86_64-pc-windows-msvc`) via [rustup](https://rustup.rs/)
- **Node.js & pnpm:** Node.js `22+` and `pnpm 9+` (required for the SolidJS desktop UI)
- **WebView2 Runtime:** Pre-installed on Windows 11 (available from Microsoft for Windows 10)

### 1. Clone the Repository

```powershell
git clone https://github.com/EON008/bitperfect.git
cd bitperfect
```

### 2. Build the Desktop UI

```powershell
cd ui
pnpm install --frozen-lockfile
pnpm build
cd ..
```

### 3. Build & Run the Desktop App

```powershell
# Run the Tauri desktop app (release build recommended for real-time audio)
cargo run --release -p bitperfect-desktop
```

To build the standalone executable without launching it:

```powershell
cargo build --release -p bitperfect-desktop
# Output binary: target\release\bitperfect-desktop.exe
```

### 4. Build the Headless CLI Only (No Node.js / UI Required)

If you only want the command-line player and verification tool:

```powershell
cargo build --release -p bp-cli
# Output binary: target\release\bp-cli.exe
```

#### Optional ASIO Support

ASIO output lives in an isolated optional crate (`crates/bp-output-asio`, licensed under `GPL-3.0-or-later`). To compile `bp-cli` with ASIO enabled:

```powershell
cargo build --release -p bp-cli --features asio
```

---

## Windows Audio Setup (Required for Exclusive Mode)

Before playing in WASAPI Exclusive Mode, verify that Windows permits exclusive device control on your DAC:

1. Open **Windows Settings → System → Sound → More sound settings** (or run `mmsys.cpl`).
2. Select your DAC / audio output device → click **Properties**.
3. Open the **Advanced** tab and ensure **"Allow applications to take exclusive control of this device"** is checked.
4. Click **OK**.

> **Note:** While `bitperfect` is actively playing in Exclusive Mode, other Windows applications cannot output audio to that same DAC. When you pause playback, `bitperfect` can automatically release the device after a short idle delay so browser/system audio resumes immediately.

---

## Headless CLI Quick Start (`bp-cli`)

List active Windows audio endpoints and inspect supported exclusive sample rates/formats:

```powershell
cargo run --release -p bp-cli -- devices
```

Play one or more tracks bit-perfectly:

```powershell
cargo run --release -p bp-cli -- play "D:\Music\01-Track.flac" "D:\Music\02-Track.flac"
```

Useful playback flags:

| Flag | Description |
|---|---|
| `--device <id-or-name>` | Select a specific DAC by endpoint ID or substring of its name |
| `--tier low\|balanced\|safe` | Choose WASAPI exclusive buffer latency tier (default: `balanced`) |
| `--silence-ms <0..300>` | Insert digital silence after sample-rate switches for DAC relay lock (default: `100`) |
| `--poll` | Use WASAPI Exclusive timer-polling mode for legacy drivers with broken event signaling |
| `--shared` | Opt in to WASAPI Shared mode (explicitly marked `NON-BIT-PERFECT`) |

Run the built-in deterministic SHA-256 bit-exactness verification suite:

```powershell
cargo run --release -p bp-cli -- verify
```

---

## Development & Quality Checks

Run the same verification pipeline used in Windows CI:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run --release -p bp-cli -- verify
```

For live frontend iteration alongside the Tauri backend:

```powershell
cd ui
pnpm dev
```

---

## Architecture & Engineering Documentation

Internal design specs, real-time threading invariants, WASAPI Exclusive state machines, SQLite schema, and test protocols live in [`docs/`](./docs/README.md):

- [Documentation Index & Bit-Perfect Invariants](./docs/README.md)
- [System Architecture](./docs/architecture.md)
- [Audio Pipeline & WASAPI Specification](./docs/audio-pipeline.md)
- [Implementation Plan & Contracts](./docs/implementation-plan.md)
- [Verification & Testing Protocol](./docs/verification-and-testing.md)

---

## License

The core `bitperfect` workspace (`bp-engine`, `bp-library`, `bp-cli`, `src-tauri`, and `ui`) is licensed under the **[MIT License](./LICENSE)**.

The optional ASIO backend crate (`crates/bp-output-asio`, disabled by default) is separately licensed under **GPL-3.0-or-later** to remain compatible with Steinberg's open-source ASIO SDK terms.