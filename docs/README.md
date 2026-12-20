# `bitperfect` — System Architecture & Engineering Documentation

| Field | Value |
|---|---|
| **Project** | `bitperfect` (Windows Audio-Only Bit-Perfect Music Player) |
| **Author / Role** | **Lead Systems Architect** |
| **Target Reviewer** | **Main Engineer Agent** |
| **Document Status** | `Architecture Baseline v1.1 — Approved by Main Engineer` |
| **Target Platform** | Windows 10 / 11 (`x86_64-pc-windows-msvc`) |
| **Core Stack** | Rust (Workspace) · Windows Core Audio / WASAPI (`windows` crate) · Symphonia · SQLite · Tauri v2 |

---

## 1. Mission & Product Philosophy

`bitperfect` is a dedicated, audio-only Windows desktop music player engineered around one strict guarantee: **every audio sample decoded from a lossless file reaches the hardware DAC bit-for-bit identically at its native sample rate, bit depth, and channel layout — or playback refuses with a clear diagnostic.**

Unlike general-purpose media players built on high-level audio abstractions (`rodio`, `cpal`, OS shared mixers), `bitperfect` treats the audio signal path as a verified systems pipeline:

1. **Headless Core First:** The entire playback engine (`bp-engine`) and verification runner (`bp-cli`) compile and run with zero dependency on Tauri or WebView2.
2. **Honest Signal Path:** The UI displays a live, cryptographically grounded `SignalPathReport` for every active stream. Any non-bit-perfect condition (e.g., lossy source, user-selected WASAPI Shared fallback) is explicitly badged — never hidden.
3. **Minimal Footprint During Listening:** Zero audio buffers traverse Tauri IPC, telemetry ticks pause when minimized, and the WebView2 window can optionally be destroyed in tray mode ("Pure Audio Mode").

---

## 2. The Seven Non-Negotiable Bit-Perfect Invariants

The Main Engineer Agent should treat these seven invariants as **hard merge gates** across all phases:

| # | Invariant | Verification Method |
|---|---|---|
| **INV-1** | **No Silent Format Conversion:** Never silently resample, mix, dither, apply ReplayGain, or truncate bit depth. Unsupported DAC formats return a structured error. | Unit & mock WASAPI format-negotiation tests |
| **INV-2** | **No Float Round-Trips for Integer PCM:** Integer sources (`16`, `24`, `32`-bit) stay in native integer lanes (`I16`, `I24P`, `I24In32`, `I32`). Ban `rodio`, `cpal`, and `SampleBuffer::<f32>` on the critical path. | `bp-cli verify` SHA-256 bit-exactness suite |
| **INV-3** | **Exact 24-Bit MSB Alignment:** Symphonia `S24` (LSB sign-extended in `i32`) MUST be shifted `val << 8` when packed into WASAPI `I24In32` (`wBitsPerSample = 32, wValidBitsPerSample = 24`), leaving bits `[7..0]` strictly `0x00`. | Bit-mask & SHA-256 fixture tests |
| **INV-4** | **Zero RT Allocations, Locks, or I/O:** The Audio Render Thread performs zero heap allocations/deallocations, zero `Mutex` locks, zero logging, and zero file I/O. | Custom allocator guard test + code review |
| **INV-5** | **Strict Windows COM Apartment Isolation:** Never call COM/WASAPI/ASIO APIs on Tauri's `STA` main thread or Tokio workers. Dedicated OS threads own `MTA` (WASAPI) and `STA` (ASIO). | Thread-init assertions + architecture audit |
| **INV-6** | **DoP Safety Hard-Lock:** Whenever outputting DoP (`DoP24`), all volume/DSP controls are unconditionally locked out so `0x05`/`0xFA` markers cannot corrupt into full-scale noise. | State-machine unit tests |
| **INV-7** | **Frame-Aligned Atomic Transport:** Audio frames and track/format metadata travel together in pooled `AudioBlock` slots stamped with monotonic `generation: u64` — eliminating byte misalignment and seek desync. | Gapless & seek concurrency tests |

---

## 3. Documentation Map

| Document | Audience & Scope |
|---|---|
| **[architecture.md](./architecture.md)** | System topology, 4-crate workspace boundaries, pooled `AudioBlock` dual-SPSC pipeline, Control Thread state machine, COM/thread isolation matrix, and Tauri v2 host/IPC/security design. |
| **[audio-pipeline.md](./audio-pipeline.md)** | Low-level Windows audio spec: `SampleFormat` integer lanes, `dwChannelMask`, Symphonia integer packing, WASAPI Exclusive Event-Driven sequence & quirk recovery, `IAudioClock`, gapless/mixed-rate switching, compressed RAM preload, and Phase 4 DSD/DoP + ASIO. |
| **[implementation-plan.md](./implementation-plan.md)** | Phased execution roadmap (Phases 0–4), milestone exit criteria, Rust trait & IPC skeletons, SQLite WAL DDL, crate dependency matrix, technical risk register, and open decisions. |
| **[verification-and-testing.md](./verification-and-testing.md)** | Multi-level verification blueprint: deterministic SHA-256 bit-exactness CLI, RT zero-alloc tests, WASAPI fault-injection matrix, and real-DAC hardware validation protocol. |

---

## 4. Key Architectural Decision Records (ADR Summary)

| ADR | Decision | Rejected Alternative | Core Rationale |
|---|---|---|---|
| **ADR-001** | Direct `windows` crate for WASAPI Exclusive | `cpal` / `rodio` | `rodio` forces float mixing/resampling; `cpal` obscures `WAVEFORMATEXTENSIBLE`, `AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED`, `IAudioClock`, MMCSS, and `IMMNotificationClient`. |
| **ADR-002** | Pre-allocated `AudioBlock` pool + dual SPSC (`ready_rb` / `free_rb`) | Raw `u8` ring buffer + sideband metadata queue | Eliminates partial-frame channel swaps, seek/metadata desync, and `Arc` deallocation on the RT thread during format changes. |
| **ADR-003** | Native integer `SampleFormat` lanes (`I16`, `I24P`, `I24In32`, `I32`, `F32`) | Universal `f32` internal bus | Preserves full 32-bit integer precision (`f32` only has 24 bits of significand) and enables deterministic bit-for-bit verification. |
| **ADR-004** | Dedicated OS threads for COM (`MTA` WASAPI / `STA` ASIO) | Running WASAPI on Tokio or Tauri main thread | WebView2 forces `STA` on Tauri main thread; Tokio worker threads have non-deterministic COM states; RPC callbacks deadlock if blocking teardown runs inline. |
| **ADR-005** | 4-crate v1 workspace (`bp-engine`, `bp-library`, `bp-cli`, `src-tauri`) | 7+ micro-crates from Day 1 | Preserves strict engine/UI/library separation while avoiding premature trait churn; `bp-output-asio` splits out cleanly in Phase 4. |
| **ADR-006** | Bounded **compressed-file** RAM preload | Pre-decoding full albums to raw PCM in RAM | A 70-min 192 kHz/24-in-32 FLAC+CUE album is ~6.4 GB raw PCM vs ~1.5–2.5 GB compressed (and ~100 MB/track). Caching compressed bytes eliminates I/O jitter without multi-GB RAM spikes. |

---

## 5. Glossary

- **WASAPI Exclusive:** Windows Audio Session API mode (`AUDCLNT_SHAREMODE_EXCLUSIVE`) that bypasses the Windows audio engine mixer, APOs, and system volume, delivering raw PCM directly to the audio endpoint driver.
- **MMCSS (`Pro Audio`):** Windows Multimedia Class Scheduler Service (`AvSetMmThreadCharacteristicsW`) that elevates the audio render thread to deterministic real-time scheduling priority.
- **`I24In32`:** 24-bit integer audio carried inside a 32-bit container (`wBitsPerSample = 32`, `wValidBitsPerSample = 24`, MSB-aligned with zeroed LSB). Bit-perfect equivalent of packed 24-bit required by many UAC2 USB DAC drivers.
- **DoP v1.1 (DSD over PCM):** Standard framing that packs 16 raw DSD bits per stereo PCM channel inside a 24-bit PCM container alongside alternating `0x05`/`0xFA` marker bytes so compatible DACs detect native DSD over PCM transports.
- **SMTC:** Windows `SystemMediaTransportControls` for hardware media keys, lock-screen controls, and taskbar overlays.
- **Xrun:** Audio buffer underrun (render thread starved for samples, forcing silence insertion and audible glitch).

---

## 6. Main Engineer Review Sign-Off Checklist

Before starting Phase 0 scaffolding, the Main Engineer Agent reviewed and signed off on:

- [x] Workspace crate boundaries & dependency graph (`architecture.md` §2)
- [x] `AudioBlock` dual-SPSC pool sizing & `generation` flush protocol (`architecture.md` §3 — refined with `RenderChannels` ownership return)
- [x] Control Thread state machine including `PausedLocked` → `PausedReleased` (`architecture.md` §4 — refined with `RenderCommand` COM isolation & paused stale-block flush)
- [x] WASAPI Exclusive Event-Driven init sequence, pre-fill rule & alignment retry math (`audio-pipeline.md` §4 — refined with EOS `IAudioClock` drain wait & stream-to-track frame map)
- [x] Symphonia `0.6.1` integer packers & `S24 << 8` MSB-alignment contract (`audio-pipeline.md` §3 — extended to `GenericAudioBufferRef`, `S8`/`U16-32`/`F64`, 20-bit depth, and intra-packet seek slicing)
- [x] SQLite WAL schema & Tauri v2 IPC contract (`implementation-plan.md` §3–4 — refined with external/trigger FTS5 sync, artist/album uniqueness, and separated SMTC `HWND` for Pure Audio Mode)
- [x] Open product defaults: SolidJS + TS + Vite, DoP in Phase 4, Dual MIT/Apache-2.0 (+ opt-in ASIO GPLv3 feature), FLAC/WAV/ALAC/AIFF in v1 (`implementation-plan.md` §7)