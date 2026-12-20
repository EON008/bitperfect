# Audio Pipeline & Windows WASAPI Specification (`bitperfect`)

| Field | Value |
|---|---|
| **Author / Role** | **Lead Systems Architect** |
| **Target Reviewer** | **Main Engineer Agent** |
| **Document Status** | `Architecture Baseline v1.1 — Approved by Main Engineer` |
| **Related Docs** | [README](./README.md) · [Architecture](./architecture.md) · [Implementation Plan](./implementation-plan.md) · [Verification](./verification-and-testing.md) |

---

## 1. Signal Path Honesty Contract

Every active playback stream MUST produce an immutable `SignalPathReport` computed from actual negotiated hardware parameters — never assumed from user preferences.

```rust
#[derive(Clone, Debug, Serialize)]
pub enum SignalVerdict {
    /// Source is lossless, sample format & rate match hardware natively, zero DSP/volume scaling.
    BitPerfect,
    /// Source is lossless, LSB zero-padded to wider integer container (e.g. 24-in-32), zero DSP/scaling.
    /// Mathematically bit-identical to the DAC.
    LosslessZeroPadded,
    /// Lossy source, WASAPI Shared mixer active, or software DSP/gain active.
    NonBitPerfect { reasons: Vec<String> },
}

#[derive(Clone, Debug, Serialize)]
pub struct SignalPathReport {
    pub verdict: SignalVerdict,
    pub source_codec: String,          // e.g., "FLAC", "ALAC", "WAV (PCM)", "DSF (DSD64)"
    pub source_lossless: bool,
    pub source_spec: StreamSpec,
    pub transport_mode: TransportMode, // DiskStreaming | CompressedRamPreload
    pub format_adaptation: FormatAdaptation, // Direct | ZeroPadded { from_bits, to_container_bits } | DoP24
    pub output_backend: OutputBackendInfo,   // WasapiExclusiveEvent | WasapiExclusivePoll | WasapiShared | AsioNative
    pub volume_mode: VolumeMode,       // LockedUnity | HardwareEndpointDb(f32)
    pub device_name: String,
    pub hardware_buffer_frames: u32,
}
```

---

## 2. Native Sample Formats & Channel Layout

### 2.1 `SampleFormat` & `StreamSpec`

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SampleFormat {
    I16,      // 16-bit signed LE, 2 bytes/sample (wBitsPerSample=16, wValidBitsPerSample=16)
    I24P,     // 24-bit signed LE packed, 3 bytes/sample (wBitsPerSample=24, wValidBitsPerSample=24)
    I24In32,  // 24-bit signed LE MSB-aligned in 32-bit slot, 4 bytes/sample (wBitsPerSample=32, wValidBitsPerSample=24)
    I32,      // 32-bit signed LE, 4 bytes/sample (wBitsPerSample=32, wValidBitsPerSample=32)
    F32,      // 32-bit IEEE float LE, 4 bytes/sample (only for native IEEE_FLOAT sources or lossy decoders)
    DoP24,    // Phase 4: DSD over PCM v1.1 (0x05/0xFA MSB marker + 16 DSD bits in 24-bit or 24-in-32 container)
    DsdRaw,   // Phase 4: Native 1-bit DSD over ASIO
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StreamSpec {
    pub sample_rate: u32,
    pub sample_format: SampleFormat,
    pub channels: u16,
    pub channel_mask: u32, // Windows WAVEFORMATEXTENSIBLE dwChannelMask (SMPTE order)
}
```

### 2.2 Windows `dwChannelMask` Mapping

WASAPI Exclusive `WAVEFORMATEXTENSIBLE` requires a valid `dwChannelMask` matching Windows SMPTE channel order:

| Channels | Default `dwChannelMask` | Speaker Positions |
|---|---|---|
| `1` (Mono) | `0x0000_0004` (`SPEAKER_FRONT_CENTER`) | FC |
| `2` (Stereo) | `0x0000_0003` (`KSAUDIO_SPEAKER_STEREO`) | FL, FR |
| `4` (Quad) | `0x0000_0033` (`KSAUDIO_SPEAKER_QUAD`) | FL, FR, BL, BR |
| `6` (5.1) | `0x0000_003F` (`KSAUDIO_SPEAKER_5POINT1`) or `0x0000_060F` (`5POINT1_SURROUND`) | FL, FR, FC, LFE, BL/SL, BR/SR |
| `8` (7.1) | `0x0000_063F` (`KSAUDIO_SPEAKER_7POINT1_SURROUND`) | FL, FR, FC, LFE, BL, BR, SL, SR |

When decoding multichannel files, map Symphonia's `Channels` bitmask explicitly to Windows SMPTE order; if channel order differs from SMPTE, permute channel pointers during planar-to-interleaved packing (zero sample value modification).

---

## 3. Symphonia `0.6.1` Decoding & Exact Integer Packing

### 3.1 Strict Ban on Float Conversion Helpers
`SampleBuffer::<f32>` or any float conversion helper (`GenericAudioBufferRef::copy_to_vec_interleaved::<f32>` / `f64`) **MUST NEVER BE USED** for integer sources. `f32` has only 24 bits of significand (including implicit bit), so converting `S32` → `f32` → `S32` destroys the bottom 8 bits and introduces asymmetric normalization quirks at `-2^(N-1)` vs `+2^(N-1)-1`.

### 3.2 Exact Planar-to-Interleaved Integer Packing Matrix

Symphonia `0.6.1` outputs planar `GenericAudioBufferRef<'_>` frames. Pack directly into `AudioBlock::data` in integer space (preserving `codec_params.bits_per_sample` such as 20-bit masters in `wValidBitsPerSample`):

| Symphonia `GenericAudioBufferRef` | Target `SampleFormat` | Exact Bit Operation (Little-Endian) | Bit-Perfect? |
|---|---|---|---|
| `S16(buf)` | `I16` | `sample.to_le_bytes()` (2 bytes) | Yes (`BitPerfect`) |
| `S16(buf)` | `I24P` | `let v = (sample as i32) << 8; [v as u8, (v >> 8) as u8, (v >> 16) as u8]` | Yes (`LosslessZeroPadded`) |
| `S16(buf)` | `I24In32` | `((sample as i32) << 16).to_le_bytes()` (4 bytes, LSBs `0x0000`) | Yes (`LosslessZeroPadded`) |
| `S16(buf)` | `I32` | `((sample as i32) << 16).to_le_bytes()` | Yes (`LosslessZeroPadded`) |
| `S24(buf)` | `I24P` | `let v = sample.inner(); [v as u8, (v >> 8) as u8, (v >> 16) as u8]` | Yes (`BitPerfect`) |
| `S24(buf)` | `I24In32` | **`(sample.inner() << 8).to_le_bytes()`** (bits `[31..8]` = S24, `[7..0]` = `0x00`) | Yes (`LosslessZeroPadded`) |
| `S32(buf)` | `I32` | `sample.to_le_bytes()` (4 bytes) | Yes (`BitPerfect`) |
| `F32(buf)` *(native WAV/AIFF float)* | `F32` | `sample.to_le_bytes()` (4 bytes) | Yes (`BitPerfect`) |
| `F32(buf)` *(MP3/AAC/Vorbis lossy)* | `F32` or `I24In32` | Native `F32` if DAC accepts `IEEE_FLOAT`, else explicit clamp/convert badged `NonBitPerfect` | No (lossy source) |
| `F64(buf)` *(64-bit float WAV/AIFF)* | `F32` | Explicit cast `sample as f32` badged `NonBitPerfect` (precision reduced to 32-bit float) | No |
| `U8(buf)` *(8-bit unsigned WAV)* | `I16` | `(((sample as i16) - 128) << 8).to_le_bytes()` | Yes (`LosslessZeroPadded`) |
| `S8(buf)` *(8-bit signed AIFF)* | `I16` | `((sample as i16) << 8).to_le_bytes()` | Yes (`LosslessZeroPadded`) |
| `U16`/`U24`/`U32` | `I16`/`I24In32`/`I32` | XOR sign bit (`^ (1 << (N-1))`) then pack identically to signed lane | Yes |

> [!CAUTION]
> **Symphonia `S24` Alignment Trap:** `symphonia_core::sample::i24::inner()` returns a **sign-extended `i32` in the lower 24 bits** (`[-8_388_608, 8_388_607]`). Passing `sample.inner()` directly into WASAPI `I24In32` without `<< 8` shifts audio down by -48 dB and corrupts the valid bit window. Always shift left by 8 and assert `(packed_i32 & 0xFF) == 0` in debug/verify builds.

### 3.3 Sample-Accurate Seeking & Error Isolation
- **Seeking:** Convert `target_frame` to container timestamp ticks using `track.codec_params.time_base`, invoke `FormatReader::seek(SeekMode::Coarse, SeekTo::TimeStamp { ts, track_id })`, reset decoder state, discard whole packets ending before `target_frame`, and **slice intra-packet leading frames** (`target_frame - packet_start_frame`) from the packet containing `target_frame`. This guarantees exact frame-accurate seeking on FLAC/ALAC/WAV/MP4 and exact CUE track boundaries.
- **Corrupt Frame Isolation:** On `symphonia::core::errors::Error::DecodeError`, increment track error counter, log to diagnostic buffer (off RT thread), and skip up to `N` consecutive bad packets (`N = 5`) before failing the track cleanly without crashing the Decode Thread or stalling the Render Thread.

---

## 4. Windows WASAPI Exclusive Specification

### 4.1 Ordered Format Negotiation (`IsFormatSupported`)

Given source `StreamSpec`, build `WAVEFORMATEXTENSIBLE` (`wFormatTag = WAVE_FORMAT_EXTENSIBLE (0xFFFE)`, `SubFormat = KSDATAFORMAT_SUBTYPE_PCM` or `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`) and probe via `IAudioClient::IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, &wfx, None)` in strict priority order:

1. **Exact native format:** e.g., `I24P` (`24/24`), `I16` (`16/16`), `I32` (`32/32`), `F32` (`IEEE_FLOAT`).
2. **Lossless LSB zero-padded containers (same `sample_rate` and `channels`):**
   - For `I24P` source → probe `I24In32` (`wBitsPerSample = 32, wValidBitsPerSample = 24`), then `I32` (`32/32` with `val << 8`).
   - For `I16` source → probe `I24In32` (`32/24` with `val << 16`), then `I32` (`32/32` with `val << 16`), then `I24P` (`24/24` with `val << 8`).
3. **Failure:** If all probes return `AUDCLNT_E_UNSUPPORTED_FORMAT`, **abort stream open** and return `EngineError::UnsupportedHardwareFormat { device, requested_spec }`. Never silently resample or silently fall back to Shared mode.

### 4.2 Event-Driven Exclusive Initialization Sequence

Follow this exact sequence on the dedicated **WASAPI Render Thread** (`COM MTA` + `MMCSS "Pro Audio"`):

```rust
// Pseudocode illustrating the mandatory Windows WASAPI Exclusive sequence
unsafe {
    CoInitializeEx(None, COINIT_MULTITHREADED)?;
    let _mmcss_guard = MmcssGuard::new("Pro Audio")?; // AvSetMmThreadCharacteristicsW

    let mut client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    let (default_period, min_period) = get_device_period(&client)?;

    // User-configurable buffer tier: Low (min_period) | Balanced (default_period) | Safe (2x..4x default_period)
    // CRITICAL RULE: In Event-Driven Exclusive mode, hnsBufferDuration MUST equal hnsPeriodicity.
    let mut hns_period = select_period(default_period, min_period, config.latency_tier);

    let init_res = client.Initialize(
        AUDCLNT_SHAREMODE_EXCLUSIVE,
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
        hns_period,
        hns_period,
        &wfx as *const WAVEFORMATEXTENSIBLE as *const WAVEFORMATEX,
        None,
    );

    if init_res == Err(AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED.into()) {
        // Microsoft-mandated alignment recovery:
        let aligned_frames = client.GetBufferSize()?;
        hns_period = ((10_000.0 * 1_000.0 / spec.sample_rate as f64)
            * aligned_frames as f64
            + 0.5) as i64;

        // MUST release and recreate IAudioClient before retrying Initialize
        drop(client);
        client = device.Activate(CLSCTX_ALL, None)?;
        client.Initialize(
            AUDCLNT_SHAREMODE_EXCLUSIVE,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            hns_period,
            hns_period,
            &wfx as *const WAVEFORMATEXTENSIBLE as *const WAVEFORMATEX,
            None,
        )?;
    } else {
        init_res?;
    }

    let buffer_frame_count = client.GetBufferSize()?;
    let wasapi_event = CreateEventW(None, false, false, None)?;
    client.SetEventHandle(wasapi_event)?;

    let render_client: IAudioRenderClient = client.GetService()?;
    let audio_clock: IAudioClock = client.GetService()?;

    // MANDATORY PRE-FILL BEFORE Start():
    // Prevents event-handle deadlock on UAC2 and Realtek exclusive drivers.
    let ptr = render_client.GetBuffer(buffer_frame_count)?;
    fill_initial_frames_or_zeros(ptr, buffer_frame_count, block_align);
    render_client.ReleaseBuffer(buffer_frame_count, 0)?;

    client.Start()?;
}
```

### 4.3 Render Loop Invariants

1. **Dual-Handle Interruptible Wait:**
   Always wait on `[wasapi_event, stop_event]` via `WaitForMultipleObjects(..., timeout_ms = 2000)`. Signaling `stop_event` wakes the render thread instantaneously on stop, pause, or format switch.
2. **Full-Period Writes (Exclusive Event-Driven):**
   On each `wasapi_event` wake, request the full `buffer_frame_count` via `render_client.GetBuffer(buffer_frame_count)`. **Do NOT subtract `GetCurrentPadding()`** — in Event-Driven Exclusive mode, the endpoint double-buffers full periods and expects a full `buffer_frame_count` write per wake.
3. **Timer-Polling Fallback (`WasapiExclusivePoll`):**
   Some legacy SPDIF/PCIe drivers advertise Exclusive support but fail to signal event handles reliably. Provide an opt-in per-device toggle (`EventDriven` vs. `Polling`) that omits `AUDCLNT_STREAMFLAGS_EVENTCALLBACK`, uses a 2x–4x period buffer, sleeps half a period via `CreateWaitableTimerExW(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION)`, and writes `buffer_frame_count - padding`.
4. **Hardware Position Tracking (`IAudioClock` + Stream-to-Track Map):**
   Read `audio_clock.GetPosition()` and convert using `u128` arithmetic (`(pos as u128 * sample_rate as u128) / freq as u128`) into DAC-consumed stream frames, then map through a pre-allocated Render-Thread local 32-entry `StreamPositionMap` (`stream_frame_start -> (generation, track_id, track_start_frame)`) to publish exact DAC-audible `(active_track_id, position_frames)` to `AtomicTelemetry` and exact `PausedReleased` resume checkpoints.
5. **EOS Hardware Drain Before Teardown:**
   When consuming `END_OF_TRACK | FORMAT_CHANGE_NEXT` or `END_OF_QUEUE`, record `final_audio_stream_frame` and continue writing zero-filled periods until `IAudioClock` confirms `dac_stream_frames >= final_audio_stream_frame` (bounded by a 3-buffer safety timeout) before emitting `DrainComplete` and stopping `IAudioClient`.
6. **Underrun (Xrun) Behavior:**
   If `ready_rb` is empty when the hardware demands a buffer, fill the missing tail with silence (`0x00`), increment `xrun_count: AtomicU64`, and never block waiting for the Decode Thread.

### 4.4 Windows Audio Error Handling Matrix

| Windows `HRESULT` | Cause | Engine Action & User Diagnostic |
|---|---|---|
| `AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED` | Unaligned exclusive period | Transparently run Microsoft alignment retry (§4.2). |
| `AUDCLNT_E_DEVICE_INVALIDATED` | USB DAC unplugged / Windows sleep / driver reset | Exit render loop cleanly, release COM objects, enter `DeviceLost`, auto-recover when `IMMNotificationClient` reports device active. |
| `AUDCLNT_E_DEVICE_IN_USE` | Another app holds Exclusive lock on target DAC | Transition to `Error`, display `"Device is currently locked in Exclusive Mode by another application."` |
| `AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED` | Disabled in Windows Sound Control Panel | Transition to `Error`, show actionable guidance: *"Enable 'Allow applications to take exclusive control of this device' in Sound Settings."* |
| `AUDCLNT_E_UNSUPPORTED_FORMAT` | DAC rejects native rate/depth (even after zero-pad probe) | Transition to `Error`, display exact requested vs. supported rates. Never silently resample. |
| `AUDCLNT_E_INVALID_DEVICE_PERIOD` | Period < `min_period` or `duration != periodicity` | Clamp to `default_period` and retry once; else surface error. |

### 4.5 `IMMNotificationClient` Hot-Plug Safety
- Implemented on a `Send + Sync` COM object registered by the dedicated **Device Watcher Thread** (`COM MTA`).
- Windows invokes `OnDeviceStateChanged`, `OnDeviceAdded`, `OnDeviceRemoved`, and `OnDefaultDeviceChanged` on **Windows RPC thread-pool threads**.
- **Hard Rule:** Callbacks ONLY construct a lightweight `DeviceEvent` enum and send it over `crossbeam_channel::Sender<DeviceEvent>` to the Control Thread. Never call `IAudioClient::Stop` or drop audio sessions inside the callback.

---

## 5. Gapless Playback, Mixed-Rate Switching & Clock-Lock Silence

1. **Pre-Open Lookahead:** When the current track has `< 8 seconds` remaining (or immediately if duration `< 10 s`), the Decode Thread opens and probes the next queued track (`next_decoder`).
2. **Same `StreamSpec` (True Gapless):**
   When `current_decoder` reaches EOF, the Decode Thread tags the final block `BlockFlags::END_OF_TRACK` and immediately continues filling the very next `AudioBlock` from `next_decoder` with the same `generation`. Zero frames dropped, zero silence inserted, zero `IAudioClient` reset.
3. **Different `StreamSpec` (Mixed-Rate / Mixed-Depth):**
   The Decode Thread tags the final block `END_OF_TRACK | FORMAT_CHANGE_NEXT` and pauses feeding. The Render Thread drains the final hardware buffer cleanly, notifies Control (`DrainComplete`), tears down `IAudioClient`, re-initializes at the new native `StreamSpec`, optionally inserts **`clock_lock_silence_ms`** (`0–300 ms`, default `100 ms`) of digital zero blocks so DAC clock/relay switching finishes cleanly without clipping the first transient, and resumes decoding under `generation + 1`.

---

## 6. Compressed RAM Preload & CUE Sheet Virtual Tracks

### 6.1 Compressed RAM Preload (ADR-006)
- **Why Compressed, Not Decoded PCM:** Caching raw decoded PCM for a 70-min 192 kHz/24-in-32 album consumes ~6.4 GB RAM. Caching the **compressed FLAC/ALAC bytes** eliminates SSD/HDD spin-up and SMB/NAS jitter while using 3x–5x less RAM (~30–150 MB per typical lossless track).
- **Bounded Policy:** Configurable cap (default `512 MiB` per track). Files `<= cap` are read sequentially into a `Vec<u8>` wrapped in `std::io::Cursor<Vec<u8>>` implementing `symphonia::core::io::MediaSource`; files `> cap` fall back transparently to a buffered `File` reader (`BufReader`, 256 KiB buffer).
- **Single-File CUE Images:** For 2 GB+ single-file album rips, either preload the full file if within cap or stream via buffered seek-offset reads scoped strictly to `[start_frame, end_frame)`.

### 6.2 CUE Sheet Encoding & Framing
- Detect non-UTF-8 `.cue` encodings automatically (`chardetng` + `encoding_rs` — handles UTF-8 BOM, Shift-JIS, GBK, Windows-1252).
- Convert CUE timestamps (`MM:SS:FF`, where `1 frame = 1/75 s = 588 PCM frames` at `44.1 kHz`, generalized via `sample_rate * ff / 75`) into exact PCM frame ranges `[start_frame, end_frame)`.
- Support gapless playback across consecutive CUE tracks inside the same underlying file without re-opening the container!

---

## 7. Volume Policy

- **Default (`LockedUnity`):** Software volume is bypassed and hidden/locked at `100% (0.0 dB)`. All attenuation happens on the user's external DAC/amp.
- **Optional Hardware Endpoint Volume (`HardwareEndpointDb`):** Only available if the user explicitly enables it **and** `IAudioEndpointVolume::QueryHardwareSupport()` reports `ENDPOINT_HARDWARE_SUPPORT_VOLUME` (confirming DAC/driver hardware attenuation rather than Windows software mixing).
- **DoP Hard-Lock:** Whenever `SampleFormat::DoP24` is active, volume controls are forcibly locked to `LockedUnity`.

---

## 8. Phase 4 Extensions: DSD (DoP v1.1) & ASIO Native DSD

### 8.1 DSD Parser & DoP v1.1 Framing (Over WASAPI Exclusive)
Since upstream Symphonia (`v0.6.x`) does not decode DSD, Phase 4 adds a pure-Rust `dsd` module supporting `.dsf` (Sony DSF + trailing ID3v2 tags) and `.dff` (Philips DSDIFF):
- Normalize bit order (DSF is LSB-first; DFF is MSB-first) into MSB-first 16-bit DSD words per channel.
- Pack into **DoP v1.1** 24-bit PCM samples (`I24P` or `I24In32` with `<< 8`):
  - Byte 2 (MSB of 24-bit word): alternating `0x05` / `0xFA` marker per PCM frame.
  - Bytes 1..0: 16 raw DSD bits for that channel.
- PCM carrier sample rate mapping:
  - **DSD64** (`2.8224 MHz`) → `176,400 Hz` 24-bit PCM
  - **DSD128** (`5.6448 MHz`) → `352,800 Hz` 24-bit PCM
  - **DSD256** (`11.2896 MHz`) → `705,600 Hz` 24-bit PCM

### 8.2 ASIO Backend (`crates/bp-output-asio`, `--features asio`)
- Runs on a dedicated **`COM STA`** OS thread (`COINIT_APARTMENTTHREADED`) for driver compatibility.
- Supports both bit-perfect PCM and **Native DSD** (`kASIODSDFormat` via `ASIOFuture(kAsioSetIoFormat)`).
- **Licensing Isolation:** Steinberg provides an open-source **GPLv3** ASIO SDK option alongside its proprietary commercial license agreement. Isolating ASIO behind an optional crate + Cargo feature flag ensures core builds remain cleanly licensed under the repository's chosen license unless ASIO is explicitly enabled.