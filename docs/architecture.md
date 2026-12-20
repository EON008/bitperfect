# System Architecture Specification (`bitperfect`)

| Field | Value |
|---|---|
| **Author / Role** | **Lead Systems Architect** |
| **Target Reviewer** | **Main Engineer Agent** |
| **Document Status** | `Architecture Baseline v1.1 — Approved by Main Engineer` |
| **Related Docs** | [README](./README.md) Â· [Audio Pipeline](./audio-pipeline.md) Â· [Implementation Plan](./implementation-plan.md) Â· [Verification](./verification-and-testing.md) |

---

## 1. High-Level System Topology

`bitperfect` enforces a strict **unidirectional control / headless core** boundary. The Tauri v2 shell and WebView2 frontend act exclusively as a thin presentation and OS-integration layer; all decoding, buffering, format negotiation, clocking, and hardware interaction execute inside native Rust OS threads in `bp-engine`.

```mermaid
flowchart TB
    subgraph UI["WebView2 Frontend (ui/)"]
        VIEW["Minimal UI (Queue, Library, Signal Path Inspector)"]
    end

    subgraph HOST["Tauri v2 Host (src-tauri/)"]
        IPC["Tauri Commands (invoke) â€” Coarse Control Only"]
        CHAN["Telemetry Emitter (Channel at 15-20 Hz, visibility-gated)"]
        ART["Custom Protocol Handler (art://localhost/{sha256})"]
        WINOS["Windows Integration (SMTC, Tray, Hotkeys, Power Lock)"]
    end

    subgraph ENGINE["Headless Audio Engine (crates/bp-engine)"]
        CTRL["Control Thread (State Machine + Queue + Device Policy)"]
        DEC["Decode + I/O Thread (Symphonia + Encoded RAM Cache + CUE)"]
        POOL["Zero-Alloc AudioBlock Pool (ready_rb + free_rb SPSC)"]
        RT["Audio Render Thread (COM MTA + MMCSS Pro Audio)"]
        WATCH["Device Watcher Thread (COM MTA + IMMNotificationClient)"]
        ATOM["Atomic Telemetry (pos, xruns, peak tap, state)"]
    end

    subgraph OUTPUT["Windows Audio Endpoints"]
        WASAPI["WASAPI Exclusive (Primary: Event-Driven + Polling Fallback)"]
        SHARED["WASAPI Shared (Opt-in Fallback: Non-Bit-Perfect)"]
        ASIO["ASIO Backend (Phase 4 Feature: PCM + Native DSD)"]
    end

    subgraph LIBRARY["Library Subsystem (crates/bp-library)"]
        SCAN["Scanner & FS Watcher (notify + lofty + CUE parser)"]
        SQLITE["SQLite Database (WAL Mode + FTS5)"]
    end

    VIEW -->|"invoke"| IPC
    CHAN -->|"IPC Channel"| VIEW
    VIEW -->|"art:// image request"| ART
    IPC -->|"crossbeam::Sender"| CTRL
    ATOM -->|"wait-free atomic load"| CHAN
    CTRL -->|"control msgs"| DEC
    CTRL -->|"session lifecycle"| RT
    WATCH -->|"DeviceEvent"| CTRL
    DEC -->|"filled AudioBlock"| POOL
    POOL -->|"wait-free pop"| RT
    RT -->|"returned empty AudioBlock"| POOL
    RT --> WASAPI
    RT --> SHARED
    RT --> ASIO
    CTRL --> WINOS
    IPC --> SCAN
    SCAN --> SQLITE
    ART --> SQLITE
```

---

## 2. Workspace Crate Layout & Dependency Boundaries

### 2.1 Directory Structure (Phases 1â€“3)

```text
bitperfect/
â”œâ”€â”€ Cargo.toml                  # Workspace manifest + shared lints/dependencies
â”œâ”€â”€ docs/                       # Architecture, pipeline, plan, and verification specs
â”œâ”€â”€ crates/
â”‚   â”œâ”€â”€ bp-engine/              # Headless real-time audio engine (ZERO Tauri/UI deps)
â”‚   â”‚   â””â”€â”€ src/
â”‚   â”‚       â”œâ”€â”€ core/           # SampleFormat, StreamSpec, TrackRef, SignalPathReport, EngineError
â”‚   â”‚       â”œâ”€â”€ decoder/        # Symphonia wrapper, integer packers, CUE slicer, encoded RAM cache
â”‚   â”‚       â”œâ”€â”€ output/         # AudioOutput trait, WASAPI Exclusive/Shared, device enumerator/watcher
â”‚   â”‚       â”œâ”€â”€ pipeline/       # AudioBlock pool, Control Thread, Decode Thread, Render Thread
â”‚   â”‚       â””â”€â”€ verify/         # Deterministic fixture generator & bit-exact verification harness
â”‚   â”œâ”€â”€ bp-library/             # SQLite (WAL), folder scanner, notify watcher, lofty tags, CUE parser, art cache
â”‚   â””â”€â”€ bp-cli/                 # Thin headless CLI: `bp-cli play`, `bp-cli devices`, `bp-cli verify`
â”œâ”€â”€ src-tauri/                  # Thin Tauri v2 desktop host: commands, Channel, art://, SMTC, tray
â””â”€â”€ ui/                         # Lightweight TypeScript frontend (SolidJS recommended)
```

*(In Phase 4, `crates/bp-output-asio/` is added as an optional workspace crate behind `--features asio`, keeping Steinberg ASIO SDK dependencies and licensing completely isolated from the default build.)*

### 2.2 Dependency Graph Rules

```mermaid
flowchart LR
    TAURI["src-tauri"] --> ENGINE["bp-engine"]
    TAURI --> LIB["bp-library"]
    CLI["bp-cli"] --> ENGINE
    CLI -.->|"optional inspection"| LIB
    LIB -->|"shared metadata types only"| ENGINE
```

**Hard Boundary Rules:**
1. `bp-engine` **MUST NOT** depend on `tauri`, `tokio`, `rusqlite`, or `lofty`. (It stays synchronous, lean, deterministic, and fast to compile.)
2. `bp-cli` MUST be able to play audio bit-perfectly and run full SHA-256 bit-exactness verification without compiling WebView2 or Tauri.
3. `src-tauri` contains **no** audio DSP, format negotiation, or decoding logic â€” it translates IPC commands into `EngineHandle` calls and forwards snapshots.

---

## 3. Core Dataflow: Zero-Alloc Pooled `AudioBlock` Architecture

### 3.1 Why Pooled `AudioBlock`s Instead of a Raw Byte Ring Buffer

A raw `rtrb<u8>` ring buffer paired with a sideband `TrackEpoch` queue has three fatal failure modes in a bit-perfect player:
- **Partial-frame corruption:** Any read/write not aligned to `block_align` (e.g., 6 bytes for stereo `I24P`) permanently shifts sample boundaries and swaps channels.
- **Metadata/sample desync on seek:** Flushing PCM bytes without atomically flushing matching epoch markers breaks gapless boundaries.
- **RT thread deallocation:** Recreating an `Arc`-backed `rtrb` on a format change risks running `free()` on the real-time thread.

### 3.2 Dual-SPSC Pool Design

We pre-allocate a fixed pool of `AudioBlock` slots **once** at engine initialization and circulate ownership across two wait-free SPSC queues (`rtrb::RingBuffer<AudioBlock>`):

```rust
bitflags::bitflags! {
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct BlockFlags: u8 {
        const END_OF_TRACK        = 0b0001; // Last block belonging to `track_id`
        const FORMAT_CHANGE_NEXT  = 0b0010; // Next track has a different StreamSpec; drain & reconfigure
        const END_OF_QUEUE        = 0b0100; // Queue exhausted after this block
        const SILENCE_PAD         = 0b1000; // DAC clock-lock silence block
    }
}

pub struct AudioBlock {
    pub generation: u64,        // Monotonic epoch bumped on every seek/stop/reconfigure
    pub track_id: u64,          // Queue item identifier
    pub spec: StreamSpec,       // Exact sample rate, SampleFormat, channels, dwChannelMask
    pub start_frame: u64,       // Track-relative frame offset of frame 0 in `data`
    pub frame_count: usize,     // Valid interleaved frames in `data` (<= max frames for spec)
    pub flags: BlockFlags,
    pub data: Box<[u8]>,        // Fixed capacity allocated once (e.g., 131,072 bytes)
}
```

**Pool Sizing Math:**
- Fixed `data` slot size: **`131,072 bytes` (128 KiB)** per block.
  - At `44.1 kHz / 16-bit stereo` (4 B/frame): `32,768 frames` (~743 ms per block; capped at e.g. 4,096 frames / ~93 ms active fill per block for responsive seeks).
  - At `384 kHz / 24-in-32 stereo` (8 B/frame): `16,384 frames` (~42.6 ms per block).
  - At `192 kHz / 24-in-32 7.1` (32 B/frame): `4,096 frames` (~21.3 ms per block).
- Pool count: **`128 blocks` = `16 MiB` total fixed heap**, allocated once on engine startup and never reallocated across sample-rate switches.
- **Invariant:** `AudioBlock` instances are **never dropped** during active playback â€” the Render Thread always pushes spent blocks back to `free_rb`, and the Decode Thread pops empty slots from `free_rb`.

### 3.3 Sequence Diagrams: Gapless, Mixed-Rate, and Seek

```mermaid
sequenceDiagram
    participant CTRL as Control Thread
    participant DEC as Decode Thread
    participant RB as ready_rb / free_rb
    participant RT as Audio Render Thread
    participant DAC as WASAPI Exclusive

    Note over DEC,RT: Normal Playback & Gapless (Same StreamSpec)
    DEC->>RB: pop empty AudioBlock from free_rb
    DEC->>DEC: decode Track A (44.1k/24) + pack integer frames
    DEC->>RB: push AudioBlock(gen=1, track=A, END_OF_TRACK) to ready_rb
    Note over DEC: Pre-opened Track B has identical StreamSpec
    DEC->>RB: push AudioBlock(gen=1, track=B, start_frame=0) to ready_rb
    RT->>RB: pop Track A final block -> write to WASAPI
    RT->>RB: pop Track B first block -> write seamlessly (0 gap, no reset)
    RT->>RB: return spent blocks to free_rb

    Note over DEC,DAC: Mixed-Rate Transition (44.1k/16 -> 96k/24)
    DEC->>RB: push AudioBlock(gen=1, track=B, END_OF_TRACK | FORMAT_CHANGE_NEXT)
    DEC->>CTRL: Notify FormatChangePending(new_spec = 96k/24)
    RT->>DAC: drain remaining frames + wait IAudioClock >= final_audio_frame
    RT->>CTRL: Notify DrainComplete(gen=1)
    CTRL->>RT: close_and_join() -> returns RenderChannels
    RT->>DAC: Stop -> Release IAudioClient -> CoUninitialize
    CTRL->>RT: open_session(new_spec = 96k/24, RenderChannels, clock_lock_ms)
    RT->>DAC: CoInitializeEx(MTA) -> Init(96k/24) -> Pre-fill -> Start
    CTRL->>DEC: ResumeDecode(gen=2)

    Note over CTRL,RT: O(1) Seek (Playing or PausedLocked)
    CTRL->>CTRL: atomic_gen.fetch_add(1) -> gen=3
    CTRL->>DEC: Seek(track=B, target_frame, gen=3)
    CTRL->>RT: RenderCommand::FlushStaleBlocks(gen=3) (if PausedLocked)
    RT->>RB: pop blocks where block.generation < 3 -> immediately recycle to free_rb
    DEC->>RB: push fresh AudioBlock(gen=3, start_frame=target_frame)
```

---

## 4. Control Thread State Machine

The Control Thread is the single source of truth for playback lifecycle. All external actions (UI commands, SMTC media keys, device hot-plug notifications, EOF drains) serialize through its `crossbeam-channel` inbox.

```mermaid
stateDiagram-v2
    [*] --> Stopped

    Stopped --> Loading: Play(track)
    Loading --> Playing: StreamOpened & Prebuffered
    Loading --> Error: FormatRejected / FileError

    Playing --> PausedLocked: Pause()
    PausedLocked --> Playing: Resume() [instant]
    PausedLocked --> PausedReleased: IdleTimerExpired / ReleaseOnPause
    PausedReleased --> Loading: Resume() [re-acquire DAC at saved frame]

    Playing --> Reconfiguring: FormatChangeNext / DeviceChanged
    Reconfiguring --> Playing: NewStreamOpened
    Reconfiguring --> Error: NewFormatUnsupported

    Playing --> DeviceLost: AUDCLNT_E_DEVICE_INVALIDATED
    PausedLocked --> DeviceLost: DeviceRemoved
    DeviceLost --> Loading: TargetDeviceReconnected (auto-recover)
    DeviceLost --> Stopped: Stop()

    Playing --> Stopped: Stop() / EndOfQueue
    PausedLocked --> Stopped: Stop()
    PausedReleased --> Stopped: Stop()
    Error --> Stopped: ClearError() / Stop()
    Error --> Loading: Play(other_track) / SelectDevice()
```

### Key State Design Note: `PausedLocked` vs. `PausedReleased`
In WASAPI Exclusive mode, `IAudioClient::Stop()` retains the exclusive hardware handle, muting browsers, calls, and system notifications while music is paused.
- **`PausedLocked`:** Hardware stays open; `Resume()` is instantaneous (< 20 ms).
- **`PausedReleased`:** After a configurable idle delay (default: `10 s`, configurable `0 s` = immediate or `Never`), the Control Thread cleanly closes `IAudioClient` and records the exact `IAudioClock` frame position. Other Windows apps immediately regain audio access; clicking `Resume()` transparently re-acquires the DAC and resumes from the exact frame.

---

## 5. Threading & Windows COM Apartment Matrix

| OS Thread | Spawned By | COM Apartment | OS Priority | Allowed Operations | Strictly Forbidden |
|---|---|---|---|---|---|
| **Main / UI Thread** | Tauri v2 | `STA` (WebView2/OLE) | Normal | Window events, IPC dispatch, SMTC/Tray | Direct WASAPI/ASIO calls, file decoding, blocking I/O |
| **Tokio Async Pool** | Tauri v2 | **Unspecified** | Normal | Async Tauri commands, forwarding to `crossbeam` | **Any** COM / WASAPI / ASIO initialization or call |
| **Control Thread** | `bp-engine` (`std::thread`) | None | Above Normal | State machine, queue management, spawning/stopping sessions | Blocking inside audio callbacks, decoding PCM |
| **Decode + I/O Thread** | `bp-engine` (`std::thread`) | None | Normal | File reads, compressed RAM preload, Symphonia decode, integer packing | Holding locks shared with Render Thread |
| **WASAPI Render Thread** | `bp-engine` (`std::thread`) | **`MTA`** (`COINIT_MULTITHREADED`) | **MMCSS `"Pro Audio"`** | `WaitForMultipleObjects`, `GetBuffer`/`ReleaseBuffer`, `IAudioClock`, atomic loads/stores | Heap alloc/free, `Mutex`, logging, file I/O, IPC |
| **Device Watcher Thread** | `bp-engine` (`std::thread`) | **`MTA`** (`COINIT_MULTITHREADED`) | Normal | `IMMDeviceEnumerator`, `IMMNotificationClient` event forwarding | Blocking `IAudioClient` teardown inside RPC callback |
| **ASIO Thread** *(Phase 4)* | `bp-output-asio` (`std::thread`) | **`STA`** (`COINIT_APARTMENTTHREADED`) | **MMCSS `"Pro Audio"`** | ASIO driver COM load, `bufferSwitch` callback | Sharing COM objects across apartments |
| **Library Worker Pool** | `bp-library` | None | Below Normal | Folder walk, `notify` watcher, `lofty` tags, SQLite WAL writes, cover resize | Blocking Control/Decode threads |

---

## 6. Tauri v2 Host, IPC & Security Architecture

### 6.1 IPC Performance Rules
1. **Zero PCM over IPC:** Raw audio frames never cross into WebView2.
2. **Throttled `Channel` Telemetry:** On UI mount, the frontend registers a single `tauri::ipc::Channel<PlaybackSnapshot>`. A lightweight emitter reads `bp-engine`'s atomic telemetry at **15â€“20 Hz** only while `state == Playing` and the window is visible/unminimized. On discrete state transitions (track change, format change, error), an immediate snapshot is pushed.
3. **Native Drag-and-Drop:** Use `tauri::DragDropEvent::Drop` on the Rust window handler so dropped folders/files resolve to native `PathBuf`s directly without passing browser `File` blobs through WebView2.
4. **Album Art Protocol (`art://`):** Register `register_uri_scheme_protocol("art", ...)` serving pre-resized thumbnails (`512x512` WebP/JPEG) from `%LOCALAPPDATA%\bitperfect\cache\art\<sha256>`. Never send base64 images inside JSON responses.

### 6.2 Windows Desktop Integration
- **SMTC (`SystemMediaTransportControls`):** Syncs Play/Pause/Next/Prev media keys, track metadata, and thumbnail with Windows shell/lock screen via the `windows` crate.
- **Power Management:** Calls `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)` while in `Playing` state (cleared on `Paused*`/`Stopped`) so Windows never sleeps mid-album.
- **System Tray & "Pure Audio Mode":** Closing the main window minimizes to tray; an optional **"Destroy WebView2 on Tray"** preference tears down the WebView2 `WebviewWindow` during unattended listening (saving ~80–150 MB RAM and eliminating Chromium background timers) while keeping a minimal hidden Win32 helper/owner `HWND` alive so SMTC media keys and tray actions remain active until the WebView2 window is recreated.
- **Minimal Tauri v2 Capabilities:** Grant only core window/tray/shortcut permissions; do **not** enable broad `fs:allow-read` scopes in WebView2 because all audio file access happens inside Rust.

---

## 7. Architect Review Checkpoints (Signed Off)

1. **Pool Capacity:** Confirmed `128 × 128 KiB` (`16 MiB`) fixed `AudioBlock` pool covers worst-case `384 kHz / 24-in-32` (~5.45 s), `DSD256 DoP` (~2.97 s), and `192 kHz 7.1` (~2.73 s) without excessive overhead; `OutputSession::close_and_join` and failed `open_session` MUST return `RenderChannels` so the pool is never dropped across format changes.
2. **Decode Lookahead:** Confirmed pre-opening the next track at `< 8 s` remaining, with compressed RAM preloading (`<= 512 MiB`, shared by canonical path across CUE tracks) offloaded to a dedicated **Prefetch I/O Thread** so slow SMB/HDD reads never stall the Decode Thread.
3. **COM Teardown Ordering:** Confirmed Render Thread owns all COM lifecycle (`PauseLocked`/`ResumeLocked`/`IAudioEndpointVolume` dispatched via `RenderCommand`) and releases `IAudioClient` *before* `CoUninitialize()` runs on that same thread.