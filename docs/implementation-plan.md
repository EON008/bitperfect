# Phased Implementation Plan & Technical Contracts (`bitperfect`)

| Field | Value |
|---|---|
| **Author / Role** | **Lead Systems Architect** |
| **Target Reviewer** | **Main Engineer Agent** |
| **Document Status** | `Architecture Baseline v1.1 — Approved by Main Engineer` |
| **Related Docs** | [README](./README.md) · [Architecture](./architecture.md) · [Audio Pipeline](./audio-pipeline.md) · [Verification](./verification-and-testing.md) |

---

## 1. Phased Execution Roadmap

Every phase ends with **hard verification exit criteria**. Do not begin Phase N+1 until Phase N passes all automated and manual gates.

### Phase 0 — Workspace Bootstrap & Tooling
- **Scope:** Initialize Git repo, Cargo workspace (`crates/bp-engine`, `crates/bp-library`, `crates/bp-cli`, `src-tauri`), strict workspace clippy lints (`unwrap_used` / `expect_used` denied in `bp-engine` render paths), `.rustfmt.toml`, and GitHub Actions Windows (`windows-latest`) CI skeleton.
- **Deliverables:** Compiling empty workspace (`cargo check --workspace`), pinned MSRV (`Rust 1.85+` for headless crates `bp-engine` / `bp-library` / `bp-cli`, `Rust 1.92+` for `src-tauri` matching `tauri 2.13.1`), Windows SDK & MSVC toolchain verification script.
- **Exit Criteria:** `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` pass cleanly on Windows x64.

---

### Phase 1 — Headless Bit-Perfect Engine & CLI (`bp-engine`, `bp-cli`)
- **Scope:** Prove bit-perfect playback, gapless switching, and real-time stability headlessly — **zero Tauri/UI code**.
- **Deliverables:**
  1. `bp-engine::core`: `SampleFormat`, `StreamSpec`, `TrackRef`, `SignalPathReport`, `EngineError`, `PlaybackState`.
  2. `bp-engine::decoder`: Symphonia `v0.6.x` demuxer/decoder, exact integer planar-to-interleaved packers (`I16`, `I24P`, `I24In32` with `<< 8`, `I32`, `F32`), sample-accurate seeking, corrupt-packet isolation.
  3. `bp-engine::pipeline`: Fixed `128 × 128 KiB` `AudioBlock` pool (`ready_rb` / `free_rb`), monotonic `generation: u64` seek/flush, Control Thread state machine (`PausedLocked` / `PausedReleased`), Decode Thread with 8-second next-track lookahead, read-only atomic telemetry.
  4. `bp-engine::output::wasapi`: Direct `windows` crate WASAPI Exclusive Event-Driven + Polling fallback + opt-in Shared fallback, `IsFormatSupported` negotiation matrix, `AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED` recovery, mandatory pre-fill before `Start()`, dual-handle `WaitForMultipleObjects`, `IAudioClock`, MMCSS `"Pro Audio"`, `IMMNotificationClient` Device Watcher thread.
  5. `bp-engine::verify` & `bp-cli`:
     - `bp-cli devices` — list Windows render endpoints and probe exclusive capabilities.
     - `bp-cli play <files...>` — headless bit-perfect queue player printing live `SignalPathReport` + xruns.
     - `bp-cli verify` — deterministic SHA-256 bit-exactness verification runner.
- **Exit Criteria:**
  - `bp-cli verify` passes 100% across 16-bit, 24-bit (`I24P` and `I24In32`), and 32-bit fixtures.
  - Zero-alloc guard test passes on the render step.
  - Real DAC playback verified gaplessly across same-rate FLACs and cleanly across mixed-rate (`44.1 → 96 → 192 → 44.1 kHz`) transitions with `0 xruns`.

---

### Phase 2 — Tauri v2 Desktop Shell & Minimal UI (`src-tauri`, `ui/`)
- **Scope:** Wrap `bp-engine` in a thin, low-overhead Tauri v2 desktop application with strict COM/IPC isolation.
- **Deliverables:**
  1. Thin `src-tauri` command layer (`play`, `pause`, `resume`, `stop`, `seek`, `set_queue`, `list_devices`, `select_device`, `set_output_config`, `subscribe_telemetry`).
  2. Visibility-gated `tauri::ipc::Channel<PlaybackSnapshot>` emitter (15–20 Hz while playing & visible; 0 Hz when minimized).
  3. Native `tauri::DragDropEvent::Drop` for drag-and-drop files/folders into queue.
  4. Windows OS integration: `SystemMediaTransportControls` (SMTC), System Tray, global media shortcuts, `SetThreadExecutionState` sleep inhibitor, optional "Destroy WebView2 on Tray" Pure Audio Mode.
  5. Minimal UI: transport controls, seekbar, queue list, device & output-mode picker, live **Signal Path Inspector** popover showing full `SignalPathReport`.
- **Exit Criteria:**
  - Playback telemetry stays smooth with `< 1%` idle CPU overhead; minimizing to tray stops WebView2 wakeups.
  - Closing/reopening WebView2 in Pure Audio Mode causes `0` audio glitches or xruns.
  - SMTC media keys and USB DAC hot-plug recovery work cleanly.

---

### Phase 3 — Library Database, Watcher, CUE Sheets & Audiophile UX (`bp-library`)
- **Scope:** Turn the queue player into a fast, local-first lossless library manager.
- **Deliverables:**
  1. SQLite (`rusqlite`, WAL mode + FTS5) database with schema migrations.
  2. Background recursive scanner + `notify` incremental filesystem watcher.
  3. `lofty` metadata extraction (ID3v2, Vorbis, MP4/ALAC, WAV RIFF) + cover art extraction, deduplication by SHA-256, resizing (`512x512` WebP/JPEG), served via `art://localhost/<sha256>`.
  4. Multi-encoding `.cue` sheet parser (`chardetng` + `encoding_rs`) mapping single-file FLAC/WAV rips to virtual tracks with gapless intra-file transitions.
  5. Bounded **Compressed RAM Preload** (`256–512 MiB` configurable cap) and configurable `PausedReleased` idle timer.
  6. Library UI: Albums / Artists / Folders / Playlists views + instant FTS5 search.
- **Exit Criteria:**
  - Scanning 10,000 lossless tracks completes smoothly without causing xruns during concurrent WASAPI Exclusive playback.
  - Shift-JIS and UTF-8 BOM `.cue` sheets parse and play gaplessly.

---

### Phase 4 — DSD (DoP v1.1) & ASIO Backend (`bp-output-asio`)
- **Scope:** Native audiophile DSD playback and optional ASIO driver support.
- **Deliverables:**
  1. Pure-Rust `.dsf` and `.dff` parser + **DoP v1.1** packer over WASAPI Exclusive (`DSD64` → `176.4 kHz`, `DSD128` → `352.8 kHz`, `DSD256` → `705.6 kHz`) with forced `LockedUnity` volume guard.
  2. Optional feature-gated crate `crates/bp-output-asio` (`--features asio`) running on a dedicated `COM STA` thread supporting bit-perfect PCM and Native DSD (`kASIODSDFormat`).
- **Exit Criteria:**
  - DoP bit-exact test verifies alternating `0x05`/`0xFA` markers and exact bit order for both DSF (LSB-first) and DFF (MSB-first) inputs.
  - Default workspace builds compile cleanly without ASIO SDK installed.

---

## 2. Core Rust API Contracts (`bp-engine`)

```rust
/// Implemented by WASAPI Exclusive, WASAPI Shared, MockOutput (tests), and Phase 4 ASIO.
pub trait AudioOutput: Send + 'static {
    fn enumerate_devices(&self) -> Result<Vec<AudioDeviceInfo>, EngineError>;

    /// Negotiate bit-exact or lossless zero-padded hardware format.
    /// MUST NOT silently resample or fall back to Shared mode.
    fn negotiate_format(
        &self,
        device_id: &str,
        requested: StreamSpec,
        policy: OutputPolicy,
    ) -> Result<NegotiatedFormat, EngineError>;

    /// Spawn/open an exclusive render session reading from `ready_rb` and returning to `free_rb`.
    fn open_session(
        &mut self,
        config: SessionConfig,
        channels: RenderChannels,
        telemetry: Arc<AtomicTelemetry>,
        events_tx: crossbeam_channel::Sender<RenderEvent>,
    ) -> Result<Box<dyn OutputSession>, (EngineError, RenderChannels)>;
}

pub trait OutputSession: Send {
    fn signal_stop(&self); // Signals Windows `stop_event` immediately (lock-free)
    fn pause_locked(&mut self) -> Result<u64, EngineError>; // Dispatches RenderCommand to MTA Render Thread
    fn resume_locked(&mut self) -> Result<(), EngineError>; // Dispatches RenderCommand to MTA Render Thread
    fn flush_stale_blocks(&mut self, min_gen: u64) -> Result<(), EngineError>;
    fn close_and_join(self: Box<Self>) -> Result<RenderChannels, EngineError>;
}

pub enum EngineCommand {
    SetQueue { tracks: Vec<TrackRef>, start_index: usize },
    Play,
    Pause { release_immediately: bool },
    Resume,
    Stop,
    Next,
    Previous,
    Seek { target_frame: u64 },
    SelectDevice { device_id: String, policy: OutputPolicy },
    SetConfig(EngineConfig),
    Shutdown,
}
```

---

## 3. SQLite Library Schema (`bp-library`, WAL Mode)

```mermaid
erDiagram
    LIBRARY_ROOTS ||--o{ TRACKS : contains
    COVER_ART ||--o{ ALBUMS : illustrates
    ARTISTS ||--o{ ALBUMS : creates
    ALBUMS ||--o{ TRACKS : groups
    CUE_SHEETS ||--o{ TRACKS : defines_virtual
    PLAYLISTS ||--o{ PLAYLIST_ITEMS : contains
    TRACKS ||--o{ PLAYLIST_ITEMS : referenced_by
```

```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;

CREATE TABLE library_roots (
    id              INTEGER PRIMARY KEY,
    path            TEXT NOT NULL UNIQUE,
    enabled         INTEGER NOT NULL DEFAULT 1,
    last_scanned_at INTEGER
);

CREATE TABLE cover_art (
    sha256          TEXT PRIMARY KEY,
    mime_type       TEXT NOT NULL,
    width           INTEGER NOT NULL,
    height          INTEGER NOT NULL,
    cache_rel_path  TEXT NOT NULL
);

CREATE TABLE artists (
    id              INTEGER PRIMARY KEY,
    name            TEXT NOT NULL UNIQUE COLLATE NOCASE,
    sort_name       TEXT NOT NULL
);

CREATE TABLE albums (
    id              INTEGER PRIMARY KEY,
    title           TEXT NOT NULL,
    album_artist_id INTEGER REFERENCES artists(id),
    release_year    INTEGER,
    cover_sha256    TEXT REFERENCES cover_art(sha256),
    UNIQUE(title, album_artist_id, release_year)
);

CREATE TABLE cue_sheets (
    id              INTEGER PRIMARY KEY,
    cue_path        TEXT NOT NULL UNIQUE,
    mtime_secs      INTEGER NOT NULL,
    encoding_used   TEXT NOT NULL
);

CREATE TABLE tracks (
    id              INTEGER PRIMARY KEY,
    root_id         INTEGER NOT NULL REFERENCES library_roots(id) ON DELETE CASCADE,
    file_path       TEXT NOT NULL,
    file_size       INTEGER NOT NULL,
    mtime_secs      INTEGER NOT NULL,
    cue_sheet_id    INTEGER REFERENCES cue_sheets(id) ON DELETE CASCADE,
    cue_track_num   INTEGER,
    start_frame     INTEGER NOT NULL DEFAULT 0,
    end_frame       INTEGER, -- NULL = decode through EOF
    title           TEXT NOT NULL,
    artist_id       INTEGER REFERENCES artists(id),
    album_id        INTEGER REFERENCES albums(id),
    track_number    INTEGER,
    disc_number     INTEGER,
    codec           TEXT NOT NULL,
    lossless        INTEGER NOT NULL,
    sample_rate     INTEGER NOT NULL,
    bits_per_sample INTEGER NOT NULL,
    channels        INTEGER NOT NULL,
    channel_mask    INTEGER NOT NULL,
    total_frames    INTEGER NOT NULL,
    duration_ms     INTEGER NOT NULL,
    UNIQUE(file_path, start_frame)
);

CREATE TABLE playlists (
    id              INTEGER PRIMARY KEY,
    name            TEXT NOT NULL,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);

CREATE TABLE playlist_items (
    playlist_id     INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    position        INTEGER NOT NULL,
    track_id        INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    PRIMARY KEY (playlist_id, position)
);

-- Instant full-text search across title, album, and artist (maintained synchronously by library store)
CREATE VIRTUAL TABLE tracks_fts USING fts5(
    title, album_title, artist_name
);
```

---

## 4. Tauri v2 IPC Contract Reference

| Command (`invoke`) | Request Payload | Response Payload |
|---|---|---|
| `engine_subscribe` | `on_event: Channel<PlaybackSnapshot>` | `PlaybackSnapshot` (initial state) |
| `engine_list_devices` | `{}` | `Vec<AudioDeviceInfo>` |
| `engine_select_device` | `{ device_id, policy: OutputPolicy }` | `()` |
| `engine_set_queue` | `{ items: Vec<TrackRef>, start_index }` | `()` |
| `engine_play` / `engine_pause` / `engine_resume` / `engine_stop` | `{}` (or `{ release_immediately }` for pause) | `()` |
| `engine_seek` | `{ target_frame: u64 }` | `()` |
| `engine_set_config` | `EngineConfig` (clock-lock silence, RAM preload cap, pause-release delay, latency tier) | `()` |
| `library_add_root` / `library_scan` | `{ path }` / `{ root_id? }` | `ScanJobId` |
| `library_query_albums` / `library_search` | `{ query, limit, offset }` | `Vec<AlbumSummary>` / `Vec<TrackRow>` |

**`PlaybackSnapshot` (sent over `Channel`, ~15–20 Hz while visible & playing):**
```rust
#[derive(Clone, Debug, Serialize)]
pub struct PlaybackSnapshot {
    pub state: PlaybackState,
    pub active_track_id: Option<u64>,
    pub position_frames: u64,
    pub total_frames: u64,
    pub xrun_count: u64,
    pub peak_l: f32, // Read-only UI tap computed from integer peak / max_int
    pub peak_r: f32,
    pub signal_path: Option<SignalPathReport>,
    pub last_error: Option<UiError>,
}
```

---

## 5. Crate Dependency Manifest

| Crate | Workspace Member | Role | License |
|---|---|---|---|
| `windows` | `bp-engine`, `src-tauri` | Direct COM, WASAPI, MMCSS, SMTC, `SetThreadExecutionState` bindings | MIT / Apache-2.0 |
| `symphonia` (`0.6.x`) | `bp-engine` | Pure-Rust demuxing & lossless/lossy decoding (`flac`, `pcm`, `alac`, `aiff`, `wav`, etc.) | MPL-2.0 |
| `rtrb` | `bp-engine` | Wait-free SPSC ring buffers (`ready_rb` / `free_rb`) | MIT / Apache-2.0 |
| `crossbeam-channel` | `bp-engine`, `src-tauri` | Multi-producer command & event channels for Control Thread | MIT / Apache-2.0 |
| `bitflags` | `bp-engine` | `BlockFlags` & channel mask helpers | MIT / Apache-2.0 |
| `thiserror` | `bp-engine`, `bp-library` | Structured typed error enums | MIT / Apache-2.0 |
| `serde` / `serde_json` | all | IPC & config serialization | MIT / Apache-2.0 |
| `sha2` | `bp-engine`, `bp-library` | Bit-exact verification hashes & cover art deduplication | MIT / Apache-2.0 |
| `rusqlite` (`bundled`) | `bp-library` | Embedded SQLite with WAL + FTS5 | MIT |
| `lofty` | `bp-library` | Audio tag & cover art extraction | MIT / Apache-2.0 |
| `notify` | `bp-library` | Incremental filesystem watcher | CC0 / Artistic-2.0 |
| `chardetng` + `encoding_rs` | `bp-library` | Non-UTF-8 `.cue` sheet encoding detection | MIT / Apache-2.0 |
| `image` | `bp-library` | Cover art thumbnail resizing & WebP/JPEG encoding | MIT / Apache-2.0 |
| `tauri` (`v2.x`) + plugins | `src-tauri` | Desktop shell, `Channel`, custom protocol, tray, global shortcuts | MIT / Apache-2.0 |
| `ndsd-asio-sys` *(Phase 4, opt-in)* | `bp-output-asio` | Optional ASIO + Native DSD bindings | Steinberg GPLv3 / Proprietary |

---

## 6. Technical Risk Register

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| USB DAC rejects packed 24-bit (`I24P`) | **High** | Playback fails on common XMOS/Amanero DACs | Ordered `IsFormatSupported` probe falls back cleanly to `I24In32` (`<< 8`, bit-perfect). |
| UAC2 / Realtek driver deadlocks on event handle | **Medium** | Hang at playback start | Mandatory pre-fill before `Start()`, dual-handle wait (`stop_event`), and per-device `Polling` fallback toggle. |
| DAC relay click/cut-off on sample-rate switch | **High** | Clipped intro transient on `44.1 → 96 kHz` | Configurable `clock_lock_silence_ms` (`0–300 ms`, default `100 ms`) inserted after hardware reopen. |
| COM apartment violation from Tauri/Tokio | **Medium** | `RPC_E_CHANGED_MODE` crashes or deadlocks | Strict dedicated OS threads (`MTA` WASAPI / `STA` ASIO); `bp-engine` has zero Tokio dependency. |
| Single-file hi-res CUE album exhausts RAM | **Medium** | OOM on 8–16 GB machines | Compressed-byte preload capped at `512 MiB` with automatic buffered-stream fallback. |
| Corrupt FLAC/CUE files in user library | **High** | Scanner or decoder panic | Bounded decode-error skip count, `chardetng` CUE fallback, per-file error quarantine in SQLite. |

---

## 7. Open Product Decisions (Confirm Before Phase 0 / Phase 2)

| Decision | Architect Default | Options |
|---|---|---|
| **UI Framework** | **SolidJS + TypeScript + Vite** (lowest runtime/reactive overhead) | React, Svelte, Vanilla TS |
| **DoP v1.1 Timing** | Phase 4 (alongside ASIO) | Pull DoP over WASAPI into Phase 3 |
| **Repository License** | Dual **MIT / Apache-2.0** (core), optional GPLv3 feature for ASIO | GPLv3 whole-repo, Proprietary |
| **Additional Lossless Codecs** | FLAC, WAV, ALAC, AIFF in v1 | Add WavPack (`.wv`) / Monkey's Audio (`.ape`) in Phase 3 |