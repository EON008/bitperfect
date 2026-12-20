# Verification & Bit-Exactness Testing Specification (`bitperfect`)

| Field | Value |
|---|---|
| **Author / Role** | **Lead Systems Architect** |
| **Target Reviewer** | **Main Engineer Agent** |
| **Document Status** | `Architecture Baseline v1.1 — Approved by Main Engineer` |
| **Related Docs** | [README](./README.md) · [Architecture](./architecture.md) · [Audio Pipeline](./audio-pipeline.md) · [Implementation Plan](./implementation-plan.md) |

---

## 1. Verification Philosophy

> **Bit-perfect is an engineering invariant that must be proven deterministically by cryptographic hash, never assumed by ear.**

Every sample entering the `bp-engine` decode stage must exit the render-sink boundary identically to a mathematically derived ground-truth PCM buffer. Verification is structured into **four progressive levels**, from deterministic CI unit tests up to physical DAC hardware validation.

---

## 2. Level 1 — Automated Deterministic Bit-Exactness (`bp-cli verify`)

`bp-engine::verify` (exposed via `bp-cli verify`) generates synthetic test signals in memory, encodes/writes reference WAV and FLAC fixtures, drives them through the **exact production decode → integer packer → pooled `AudioBlock` → `CaptureOutput` sink pipeline**, and compares captured bytes against the ground-truth PCM stream via **byte-for-byte equality + SHA-256 digest**.

### 2.1 Synthetic Test Vectors

| Test Vector | Purpose | Bit Depths Tested |
|---|---|---|
| **Full-Scale Extremes** | Verifies asymmetric signed bounds (`i16::MIN/MAX`, `-8_388_608 / +8_388_607`, `i32::MIN/MAX`) with zero clipping or wraparound | 16, 24, 32-bit |
| **Walking-1s Pattern** | Sets each individual bit position `0..N-1` sequentially; immediately detects bit-shift errors (such as missing `<< 8` on `S24 → I24In32`), endianness flips, or float truncation | 16, 24, 32-bit |
| **LSB Toggle Train** | Alternates bit `0` (and bit `8` in `I24In32`) every sample; detects any dithering, volume scaling, or hidden float conversion | 16, 24, 32-bit |
| **Channel-Distinct PRBS-15** | Independent pseudo-random sequences per channel (L ≠ R, 5.1 all 6 channels distinct); detects channel swaps, byte misalignment, or wrong SMPTE channel permutation | 2 ch, 6 ch (5.1), 8 ch (7.1) |

### 2.2 Mandatory Bit-Exact Assertions

1. **Exact Native Pass (`I16 → I16`, `I24P → I24P`, `I32 → I32`, `F32 → F32`):**
   `sha256(captured_bytes) == sha256(reference_raw_pcm)` AND `captured_frame_count == reference_frame_count`.
2. **Zero-Padded Container Pass (`S24 → I24In32`, `S16 → I24In32`):**
   - For every captured 32-bit LE sample `word`:
     - `S24 → I24In32`: `(word & 0x0000_00FF) == 0` AND `(word >> 8) == expected_s24`.
     - `S16 → I24In32`: `(word & 0x0000_FFFF) == 0` AND `(word >> 16) == expected_s16`.
   - `SignalPathReport.verdict == SignalVerdict::LosslessZeroPadded`.
3. **DoP v1.1 Verification (Phase 4):**
   - Verify alternating `0x05` / `0xFA` MSB marker on every frame, exact MSB bit order for both DSF (LSB-first input) and DFF (MSB-first input), and assert that attempting to change volume while `SampleFormat::DoP24` is active is rejected.

---

## 3. Level 2 — Pipeline, Concurrency & Real-Time Invariant Tests

### 3.1 Gapless & Mixed-Rate Continuity
- **Gapless Same-Rate Test:** Queue two 44.1 kHz / 24-bit tracks containing a continuous phase-locked sine/counter sequence split cleanly across Track 1 and Track 2. Assert captured output is **sample-for-sample continuous** across the track boundary (`0` dropped frames, `0` duplicated frames, `0` zero-filled frames, `0` `open_session` re-invocations).
- **Mixed-Rate Reconfiguration Test:** Queue `44.1 kHz / 16-bit` → `96 kHz / 24-bit` → `192 kHz / 24-in-32`. Assert:
  1. Final frame of Track 1 completes cleanly before `close_and_join()`.
  2. `open_session` is called with exact new `StreamSpec`.
  3. Configured `clock_lock_silence_ms` frames of exact `0x00` precede Frame 0 of Track 2.
  4. First non-silence sample of Track 2 matches Frame 0 bit-for-bit.

### 3.2 Seek & Generation-Flush Test
- During active playback, issue rapid back-to-back `Seek` commands across track positions.
- Assert:
  - No stale blocks (`block.generation < current_gen`) ever reach the sink.
  - Pool conservation holds: `len(free_rb) + len(ready_rb) + in_flight == TOTAL_POOL_BLOCKS` (zero leaked `AudioBlock`s).
  - First frame delivered after seek equals exact `target_frame` of the reference fixture.

### 3.3 Real-Time Zero-Allocation Guard Test
- Install a thread-local counting global allocator (`CountingAlloc`) in integration tests.
- Arm thread-local `RT_ALLOC_COUNT` / `RT_DEALLOC_COUNT` counters on the Audio Render Thread immediately before entering the steady-state render step (recording counts rather than panicking inside `alloc()` so panic formatting never causes recursive allocator re-entrancy).
- Pump 500+ hardware periods through `MockOutput` (including track boundary transitions and atomic telemetry reads).
- **Pass criterion:** `alloc_count == 0` and `dealloc_count == 0`.

---

## 4. Level 3 — Fault Injection & Resilience Matrix

Inject deterministic failures via `MockAudioOutput` and synthetic malformed media files:

| Fault Scenario | Expected Engine Behavior | Pass Criterion |
|---|---|---|
| `AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED` on first `Initialize` | Recomputes aligned `hns`, drops & recreates `IAudioClient`, succeeds on second `Initialize` | Playback starts cleanly; zero user error |
| `AUDCLNT_E_UNSUPPORTED_FORMAT` for all probes | Rejects playback; never resamples or falls back to Shared | `state == Error`; diagnostic shows requested spec |
| `AUDCLNT_E_DEVICE_IN_USE` | Fails cleanly with actionable message | `state == Error`; no crash or COM leak |
| `AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED` | Fails cleanly with Windows Sound Settings hint | `state == Error`; actionable UI message |
| `AUDCLNT_E_DEVICE_INVALIDATED` mid-track | Render thread exits cleanly; Control enters `DeviceLost`; auto-recovers on simulated reconnect | Zero panic; resumes cleanly upon replug |
| `PausedLocked` idle timeout expiry | Closes `IAudioClient`, saves `IAudioClock` frame, enters `PausedReleased`; re-opens on `Resume` | Resumes within ±1 hardware period of exact frame |
| Truncated / corrupt FLAC packet | Skips up to 5 bad packets or fails track cleanly | Decode thread stays alive; next track playable |
| Shift-JIS & Windows-1252 `.cue` sheets | Auto-detected via `chardetng` / `encoding_rs` | Correct Unicode titles & exact frame offsets |
| 20 MB embedded PNG album cover | Resized & cached as `512x512` thumbnail | Cache file `< 150 KiB`; zero UI memory spike |

---

## 5. Level 4 — Real-Hardware Windows DAC Validation Protocol

Run manually on physical Windows 10/11 hardware with a UAC2 USB DAC (ideally one with a sample-rate/bit-test display such as RME ADI-2, Topping, Chord, or iFi):

### 5.1 Pre-Test Checklist
- [ ] Windows Sound Control Panel → DAC Properties → Advanced → *"Allow applications to take exclusive control of this device"* enabled.
- [ ] Windows System Mixer set to an unrelated rate (e.g., `48 kHz`) to prove Exclusive Mode bypasses it.

### 5.2 Hardware Test Matrix

| Test | Input Material | Expected Hardware Observation |
|---|---|---|
| **Sample-Rate Lock** | 44.1, 48, 88.2, 96, 176.4, 192, 384 kHz lossless tracks | DAC hardware display switches to exact native rate on every track (never stuck at OS 48 kHz) |
| **Hardware Bit-Test** | RME Bit Test WAVs (16/24/32-bit) or DTS-in-WAV / HDCD test tracks | DAC reports **"Bit Test Passed"** / receiver locks DTS/HDCD bitstream |
| **Exclusivity Check** | Start browser video/audio while `bitperfect` is `Playing` | Browser audio is blocked/muted; `bitperfect` playback continues undisturbed |
| **Pause Auto-Release** | Pause `bitperfect`, wait for `PausedReleased` timer, play browser audio | Browser audio plays cleanly; clicking `Resume` in `bitperfect` re-acquires DAC cleanly |
| **Hot-Plug Recovery** | Unplug USB DAC mid-track, wait 3 s, plug back in | App pauses into `DeviceLost`, then recovers cleanly on replug without restart |
| **2-Hour Soak Test** | Continuous mixed-rate lossless playback while running background library scan & UI interactions | `xrun_count == 0`, stable RSS memory (no leak), zero COM handle growth in Task Manager |
| **Pure Audio Tray Mode** | Minimize to tray with WebView2 destroy enabled | WebView2 processes drop to 0; playback continues uninterrupted; restoring window shows live progress |

---

## 6. CI & Main Engineer Release Gates

```powershell
# Standard Windows CI gate (Phases 0-3)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run --release -p bp-cli -- verify
```

All four commands MUST exit `0` before any phase milestone is marked complete.