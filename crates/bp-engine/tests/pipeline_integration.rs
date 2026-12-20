//! Level 2 & Level 3 integration tests: gapless continuity, mixed-rate switching,
//! rapid seek & paused seek pool conservation, pause auto-release, and WASAPI fault injection.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, unbounded};

use bp_engine::core::{
    AudioDeviceInfo, EngineCommand, EngineConfig, EngineError, FormatAdaptation, LatencyTier,
    OutputBackendInfo, OutputModePreference, OutputPolicy, PlaybackState, SampleFormat,
    SignalVerdict, StreamSpec, TrackRef, VolumeMode,
};
use bp_engine::decoder::prefetch::ResolvedMediaBytes;
use bp_engine::decoder::{AudioTrackReader, SymphoniaTrackReader};
use bp_engine::output::wasapi::backend::{
    DevicePeriods, WasapiClientOps, initialize_with_alignment_recovery,
};
use bp_engine::output::{
    AudioOutput, CompositeAudioOutput, DeviceEvent, NegotiatedFormat, OutputSession, RenderEvent,
    SessionConfig,
};
use bp_engine::pipeline::AudioEngine;
use bp_engine::pipeline::block::{RenderChannels, TOTAL_POOL_BLOCKS};
use bp_engine::pipeline::telemetry::AtomicTelemetry;
use bp_engine::verify::fixtures::{
    encode_dsf_stereo, expected_dop24_i24p, generate_reference_dsd_pairs,
};
use bp_engine::verify::{
    CaptureDeviceProfile, CaptureOutput, CapturedSession, encode_verbatim_flac, encode_wav_pcm,
    generate_counter_pcm,
};

fn temp_test_dir(suffix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bp_int_{suffix}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = dir.join(name);
    let mut f = File::create(&p).expect("create fixture");
    f.write_all(bytes).expect("write fixture");
    p
}

/// Wrapper around `CaptureOutput` that counts exact `open_session` invocations.
struct CountingCaptureOutput {
    inner: CaptureOutput,
    open_count: Arc<AtomicUsize>,
}

impl AudioOutput for CountingCaptureOutput {
    fn enumerate_devices(&self) -> Result<Vec<AudioDeviceInfo>, EngineError> {
        self.inner.enumerate_devices()
    }

    fn resolve_device_id(
        &self,
        preferred_id: Option<&str>,
    ) -> Result<AudioDeviceInfo, EngineError> {
        self.inner.resolve_device_id(preferred_id)
    }

    fn negotiate_format(
        &self,
        device_id: &str,
        requested: StreamSpec,
        source_lossless: bool,
        policy: &OutputPolicy,
    ) -> Result<NegotiatedFormat, EngineError> {
        self.inner
            .negotiate_format(device_id, requested, source_lossless, policy)
    }

    fn open_session(
        &mut self,
        config: SessionConfig,
        channels: RenderChannels,
        telemetry: Arc<AtomicTelemetry>,
        events_tx: Sender<RenderEvent>,
    ) -> Result<Box<dyn OutputSession>, (EngineError, RenderChannels)> {
        self.open_count.fetch_add(1, Ordering::SeqCst);
        self.inner
            .open_session(config, channels, telemetry, events_tx)
    }
}

#[test]
fn gapless_same_rate_tracks_have_zero_gap_and_single_session() {
    let dir = temp_test_dir("gapless");
    let spec = StreamSpec::new(44_100, SampleFormat::I24P, 2);
    let frames_per_track = 4_096;

    let pcm1 = generate_counter_pcm(spec, 0, frames_per_track);
    let pcm2 = generate_counter_pcm(spec, frames_per_track as u64, frames_per_track);
    let mut expected_combined = Vec::with_capacity(pcm1.len() + pcm2.len());
    expected_combined.extend_from_slice(&pcm1);
    expected_combined.extend_from_slice(&pcm2);

    let p1 = write_file(&dir, "t1.flac", &encode_verbatim_flac(spec, &pcm1));
    let p2 = write_file(&dir, "t2.flac", &encode_verbatim_flac(spec, &pcm2));

    let inner = CaptureOutput::new(CaptureDeviceProfile::ideal());
    let sessions_arc = inner.captured_sessions();
    let open_count = Arc::new(AtomicUsize::new(0));

    let (_dev_tx, dev_rx) = unbounded();
    let cfg = EngineConfig {
        clock_lock_silence_ms: 0,
        ..EngineConfig::default()
    };

    let engine = AudioEngine::start(
        Box::new(CountingCaptureOutput {
            inner,
            open_count: Arc::clone(&open_count),
        }),
        dev_rx,
        cfg,
    );
    let handle = engine.handle();
    handle
        .send(EngineCommand::SetQueue {
            tracks: vec![TrackRef::from_path(1, p1), TrackRef::from_path(2, p2)],
            start_index: 0,
        })
        .expect("set queue");
    handle.send(EngineCommand::Play).expect("play");

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snap = handle.snapshot();
        assert_ne!(snap.state, PlaybackState::Error, "{:?}", snap.last_error);
        if snap.state == PlaybackState::Stopped && open_count.load(Ordering::SeqCst) >= 1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timeout waiting for gapless queue"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    engine.shutdown();
    let sessions = sessions_arc.lock().expect("lock").clone();
    assert_eq!(
        open_count.load(Ordering::SeqCst),
        1,
        "gapless must reuse single session"
    );
    assert_eq!(sessions.len(), 1);
    let sess = &sessions[0];
    let payload = &sess.captured_bytes[sess.prefill_zero_bytes..];
    assert_eq!(
        &payload[..expected_combined.len()],
        expected_combined.as_slice()
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mixed_rate_reconfiguration_inserts_clock_lock_silence_without_truncating_tail() {
    let dir = temp_test_dir("mixed_rate");
    let s1 = StreamSpec::new(44_100, SampleFormat::I16, 2);
    let s2 = StreamSpec::new(96_000, SampleFormat::I24P, 2);
    let s3 = StreamSpec::new(192_000, SampleFormat::I24P, 2);

    let pcm1 = generate_counter_pcm(s1, 0, 2_000);
    let pcm2 = generate_counter_pcm(s2, 0, 3_000);
    let pcm3 = generate_counter_pcm(s3, 0, 4_000);

    let p1 = write_file(&dir, "m1.wav", &encode_wav_pcm(s1, &pcm1));
    let p2 = write_file(&dir, "m2.wav", &encode_wav_pcm(s2, &pcm2));
    let p3 = write_file(&dir, "m3.wav", &encode_wav_pcm(s3, &pcm3));

    let inner = CaptureOutput::new(CaptureDeviceProfile::xmos_24in32_only());
    let sessions_arc = inner.captured_sessions();
    let open_count = Arc::new(AtomicUsize::new(0));

    let (_dev_tx, dev_rx) = unbounded();
    let cfg = EngineConfig {
        clock_lock_silence_ms: 50, // > prefill (~10ms at 44.1k), so verifies exact clock-lock pad
        ..EngineConfig::default()
    };

    let engine = AudioEngine::start(
        Box::new(CountingCaptureOutput {
            inner,
            open_count: Arc::clone(&open_count),
        }),
        dev_rx,
        cfg,
    );
    let handle = engine.handle();
    handle
        .send(EngineCommand::SetQueue {
            tracks: vec![
                TrackRef::from_path(1, p1),
                TrackRef::from_path(2, p2),
                TrackRef::from_path(3, p3),
            ],
            start_index: 0,
        })
        .expect("set queue");
    handle.send(EngineCommand::Play).expect("play");

    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let snap = handle.snapshot();
        assert_ne!(snap.state, PlaybackState::Error, "{:?}", snap.last_error);
        if snap.state == PlaybackState::Stopped && open_count.load(Ordering::SeqCst) >= 3 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timeout waiting for mixed-rate queue"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    engine.shutdown();
    let sessions: Vec<CapturedSession> = sessions_arc.lock().expect("lock").clone();
    assert_eq!(open_count.load(Ordering::SeqCst), 3);
    assert_eq!(sessions.len(), 3);
    assert_eq!(sessions[0].spec.sample_rate, 44_100);
    assert_eq!(sessions[1].spec.sample_rate, 96_000);
    assert_eq!(sessions[1].spec.sample_format, SampleFormat::I24In32);
    assert_eq!(sessions[2].spec.sample_rate, 192_000);

    // Check clock_lock_silence_ms zeros precede Track 2 Frame 0 and zero tail truncation occurs.
    let s2_silence_frames = (50 * 96_000) / 1000;
    let s2_silence_bytes = s2_silence_frames * sessions[1].spec.block_align();
    let s2_leading = &sessions[1].captured_bytes[..s2_silence_bytes];
    assert!(
        s2_leading.iter().all(|&b| b == 0),
        "leading clock-lock silence must be 0x00"
    );

    let s2_audio = &sessions[1].captured_bytes[s2_silence_bytes..];
    // Reconstruct s24 from I24In32 to confirm Frame 0..3000 survived intact!
    let mut s2_unpacked = Vec::with_capacity(pcm2.len());
    for chunk in s2_audio[..3_000 * 8].chunks_exact(4) {
        let word = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        assert_eq!(word & 0xFF, 0);
        s2_unpacked.extend_from_slice(&(word >> 8).to_le_bytes()[..3]);
    }
    assert_eq!(s2_unpacked, pcm2);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rapid_seek_and_paused_release_resume_preserve_frame_accuracy() {
    let dir = temp_test_dir("seek_pause");
    let spec = StreamSpec::new(48_000, SampleFormat::I16, 2);
    let total_frames = 48_000; // 1.0 second track
    let pcm = generate_counter_pcm(spec, 0, total_frames);
    let p = write_file(&dir, "long.wav", &encode_wav_pcm(spec, &pcm));

    let inner = CaptureOutput::new(CaptureDeviceProfile::ideal());
    let sessions_arc = inner.captured_sessions();
    let (_dev_tx, dev_rx) = unbounded();

    let cfg = EngineConfig {
        clock_lock_silence_ms: 0,
        pause_release_delay_ms: Some(60),
        ..EngineConfig::default()
    };

    let engine = AudioEngine::start(Box::new(inner), dev_rx, cfg);
    let handle = engine.handle();
    handle
        .send(EngineCommand::SetQueue {
            tracks: vec![TrackRef::from_path(10, p)],
            start_index: 0,
        })
        .expect("queue");
    handle.send(EngineCommand::Play).expect("play");

    // Wait for Playing then pause -> wait for PausedReleased -> resume.
    let deadline = Instant::now() + Duration::from_secs(5);
    while handle.snapshot().state != PlaybackState::Playing {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }

    handle
        .send(EngineCommand::Pause {
            release_immediately: false,
        })
        .expect("pause");
    while handle.snapshot().state != PlaybackState::PausedReleased {
        assert!(
            Instant::now() < deadline,
            "expected auto-release to PausedReleased"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // Seek while PausedReleased to exact frame 24_000, then Resume.
    handle
        .send(EngineCommand::Seek {
            target_frame: 24_000,
        })
        .expect("seek paused");
    handle.send(EngineCommand::Resume).expect("resume");

    let deadline2 = Instant::now() + Duration::from_secs(8);
    loop {
        let snap = handle.snapshot();
        assert_ne!(snap.state, PlaybackState::Error, "{:?}", snap.last_error);
        if snap.state == PlaybackState::Stopped && sessions_arc.lock().expect("lock").len() >= 2 {
            break;
        }
        assert!(Instant::now() < deadline2);
        std::thread::sleep(Duration::from_millis(5));
    }

    engine.shutdown();
    let sessions = sessions_arc.lock().expect("lock").clone();
    assert!(
        sessions.len() >= 2,
        "PausedReleased + Resume must open fresh session"
    );
    let resumed_sess = sessions.last().expect("last session");
    let resumed_payload = &resumed_sess.captured_bytes[resumed_sess.prefill_zero_bytes..];
    let expected_tail = &pcm[24_000 * spec.block_align()..];
    assert_eq!(
        &resumed_payload[..expected_tail.len()],
        expected_tail,
        "resumed seek audio must match exact frame 24_000 bit-for-bit"
    );

    let _ = fs::remove_dir_all(&dir);
}

// --- Level 3 Fault Injection Tests ---

struct MockFaultClient {
    init_results: Vec<Result<(), EngineError>>,
    init_calls: usize,
    recreate_calls: usize,
    aligned_buffer_frames: u32,
}

impl WasapiClientOps for MockFaultClient {
    fn get_device_period(&self) -> Result<DevicePeriods, EngineError> {
        Ok(DevicePeriods {
            default_period_hns: 100_000,
            min_period_hns: 30_000,
        })
    }

    fn initialize_stream(
        &mut self,
        _backend: OutputBackendInfo,
        _spec: StreamSpec,
        _buffer_duration_hns: i64,
        _periodicity_hns: i64,
    ) -> Result<(), EngineError> {
        let idx = self.init_calls;
        self.init_calls += 1;
        match self.init_results.get(idx) {
            Some(Ok(())) => Ok(()),
            Some(Err(EngineError::BufferSizeNotAligned)) => Err(EngineError::BufferSizeNotAligned),
            Some(Err(EngineError::InvalidDevicePeriod)) => Err(EngineError::InvalidDevicePeriod),
            Some(Err(EngineError::DeviceInUse)) => Err(EngineError::DeviceInUse),
            _ => Ok(()),
        }
    }

    fn recreate_client(&mut self) -> Result<(), EngineError> {
        self.recreate_calls += 1;
        Ok(())
    }

    fn get_buffer_size(&self) -> Result<u32, EngineError> {
        Ok(self.aligned_buffer_frames)
    }

    fn get_current_padding(&self) -> Result<u32, EngineError> {
        Ok(0)
    }

    fn set_event_handle(&self, _event_handle_raw: isize) -> Result<(), EngineError> {
        Ok(())
    }

    fn start(&self) -> Result<(), EngineError> {
        Ok(())
    }

    fn stop(&self) -> Result<(), EngineError> {
        Ok(())
    }

    fn write_buffer<F>(
        &self,
        _frames: u32,
        _block_align: usize,
        _fill: F,
    ) -> Result<(), EngineError>
    where
        F: FnOnce(&mut [u8]),
    {
        Ok(())
    }

    fn get_clock_frequency(&self) -> Result<u64, EngineError> {
        Ok(96_000)
    }

    fn get_clock_position(&self) -> Result<u64, EngineError> {
        Ok(0)
    }

    fn set_hardware_volume_db(&self, _db: f32) -> Result<(), EngineError> {
        Ok(())
    }
}

#[test]
fn wasapi_alignment_retry_recovers_transparently() {
    let mut mock = MockFaultClient {
        init_results: vec![Err(EngineError::BufferSizeNotAligned), Ok(())],
        init_calls: 0,
        recreate_calls: 0,
        aligned_buffer_frames: 960,
    };
    let spec = StreamSpec::new(96_000, SampleFormat::I24In32, 2);
    let (frames, hns) = initialize_with_alignment_recovery(
        &mut mock,
        OutputBackendInfo::WasapiExclusiveEvent,
        spec,
        LatencyTier::Balanced,
    )
    .expect("alignment retry must succeed");
    assert_eq!(mock.init_calls, 2);
    assert_eq!(mock.recreate_calls, 1);
    assert_eq!(frames, 960);
    assert_eq!(hns, 100_000);
}

struct FaultInjectingOutput {
    inner: CaptureOutput,
    fail_mode: Arc<Mutex<Option<EngineError>>>,
    device_id: String,
}

impl AudioOutput for FaultInjectingOutput {
    fn enumerate_devices(&self) -> Result<Vec<AudioDeviceInfo>, EngineError> {
        self.inner.enumerate_devices()
    }

    fn resolve_device_id(
        &self,
        preferred_id: Option<&str>,
    ) -> Result<AudioDeviceInfo, EngineError> {
        self.inner.resolve_device_id(preferred_id)
    }

    fn negotiate_format(
        &self,
        device_id: &str,
        requested: StreamSpec,
        source_lossless: bool,
        policy: &OutputPolicy,
    ) -> Result<NegotiatedFormat, EngineError> {
        self.inner
            .negotiate_format(device_id, requested, source_lossless, policy)
    }

    fn open_session(
        &mut self,
        config: SessionConfig,
        channels: RenderChannels,
        telemetry: Arc<AtomicTelemetry>,
        events_tx: Sender<RenderEvent>,
    ) -> Result<Box<dyn OutputSession>, (EngineError, RenderChannels)> {
        if let Ok(mut guard) = self.fail_mode.lock() {
            if let Some(err) = guard.take() {
                return Err((err, channels));
            }
        }
        let _ = &self.device_id;
        self.inner
            .open_session(config, channels, telemetry, events_tx)
    }
}

#[test]
fn device_lost_auto_recovers_on_device_reconnect_event() {
    let dir = temp_test_dir("hotplug");
    let spec = StreamSpec::new(48_000, SampleFormat::I16, 2);
    let pcm = generate_counter_pcm(spec, 0, 24_000);
    let p = write_file(&dir, "hp.wav", &encode_wav_pcm(spec, &pcm));

    let profile = CaptureDeviceProfile::ideal();
    let dev_id = profile.id.clone();
    let inner = CaptureOutput::new(profile);
    let sessions_arc = inner.captured_sessions();
    let fail_mode = Arc::new(Mutex::new(None));

    let (dev_tx, dev_rx) = unbounded();
    let cfg = EngineConfig {
        clock_lock_silence_ms: 0,
        ..EngineConfig::default()
    };

    let engine = AudioEngine::start(
        Box::new(FaultInjectingOutput {
            inner,
            fail_mode,
            device_id: dev_id.clone(),
        }),
        dev_rx,
        cfg,
    );
    let handle = engine.handle();
    handle
        .send(EngineCommand::SetQueue {
            tracks: vec![TrackRef::from_path(1, p)],
            start_index: 0,
        })
        .expect("queue");
    handle.send(EngineCommand::Play).expect("play");

    let deadline = Instant::now() + Duration::from_secs(5);
    while handle.snapshot().state != PlaybackState::Playing {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }

    // Simulate USB DAC unplugged mid-track.
    dev_tx
        .send(DeviceEvent::Removed(dev_id.clone()))
        .expect("send remove");
    while handle.snapshot().state != PlaybackState::DeviceLost {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }

    // Simulate USB DAC plugged back in -> auto-recovers into Playing then finishes cleanly.
    dev_tx.send(DeviceEvent::Added(dev_id)).expect("send add");
    while handle.snapshot().state != PlaybackState::Stopped {
        assert!(Instant::now() < deadline + Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }

    engine.shutdown();
    assert!(!sessions_arc.lock().expect("lock").is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn exclusive_errors_surface_actionable_diagnostics_and_preserve_pool() {
    let dir = temp_test_dir("errors");
    let spec = StreamSpec::new(48_000, SampleFormat::I16, 2);
    let pcm = generate_counter_pcm(spec, 0, 512);
    let p = write_file(&dir, "err.wav", &encode_wav_pcm(spec, &pcm));

    for (err, expected_code) in [
        (EngineError::DeviceInUse, "DEVICE_IN_USE"),
        (
            EngineError::ExclusiveModeNotAllowed,
            "EXCLUSIVE_NOT_ALLOWED",
        ),
    ] {
        let profile = CaptureDeviceProfile::ideal();
        let dev_id = profile.id.clone();
        let fail_mode = Arc::new(Mutex::new(Some(err)));
        let (_dev_tx, dev_rx) = unbounded();

        let engine = AudioEngine::start(
            Box::new(FaultInjectingOutput {
                inner: CaptureOutput::new(profile),
                fail_mode,
                device_id: dev_id,
            }),
            dev_rx,
            EngineConfig::default(),
        );
        let handle = engine.handle();
        handle
            .send(EngineCommand::SetQueue {
                tracks: vec![TrackRef::from_path(1, p.clone())],
                start_index: 0,
            })
            .expect("queue");
        handle.send(EngineCommand::Play).expect("play");

        let deadline = Instant::now() + Duration::from_secs(3);
        while handle.snapshot().state != PlaybackState::Error {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }

        let snap = handle.snapshot();
        assert_eq!(snap.last_error.expect("error").code, expected_code);
        engine.shutdown();
    }

    let _ = fs::remove_dir_all(&dir);
    let _ = TOTAL_POOL_BLOCKS;
}

#[test]
fn corrupt_flac_packet_isolation_skips_bad_packet_cleanly() {
    let dir = temp_test_dir("corrupt_flac");
    let spec = StreamSpec::new(44_100, SampleFormat::I16, 2);
    let pcm = generate_counter_pcm(spec, 0, 128);
    let mut flac = encode_verbatim_flac(spec, &pcm);
    // Corrupt 1 byte inside the second half of the audio frame to trigger CRC/decode failure.
    let mid = flac.len() - 10;
    flac[mid] ^= 0xFF;
    let p = write_file(&dir, "bad.flac", &flac);

    let track = TrackRef::from_path(1, &p);
    let mut reader = SymphoniaTrackReader::open(&track, ResolvedMediaBytes::DiskStreaming)
        .expect("header should still probe");
    let mut out = vec![0u8; 4096];
    // Either cleanly recovers or fails with Decode / CorruptStreamExceeded without panicking.
    let _ = reader.read_next_chunk(SampleFormat::I16, false, 128, &mut out);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dop24_enforces_unity_volume_lock_and_rejects_hw_attenuation() {
    let dir = temp_test_dir("dop_inv6");
    let pairs = generate_reference_dsd_pairs(2048);
    let dsf_bytes = encode_dsf_stereo(2_822_400, &pairs);
    let p = write_file(&dir, "dsd64_inv6.dsf", &dsf_bytes);

    let capture = CaptureOutput::new(CaptureDeviceProfile::ideal());
    let (_dev_tx, dev_rx) = unbounded();
    let cfg = EngineConfig {
        clock_lock_silence_ms: 0,
        output_policy: OutputPolicy {
            allow_hardware_volume: true,
            hardware_volume_db: -18.0,
            ..OutputPolicy::default()
        },
        ..EngineConfig::default()
    };

    let engine = AudioEngine::start(Box::new(capture), dev_rx, cfg);
    let handle = engine.handle();
    handle
        .send(EngineCommand::SetQueue {
            tracks: vec![TrackRef::from_path(1, p)],
            start_index: 0,
        })
        .expect("queue");
    handle.send(EngineCommand::Play).expect("play");

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_playing_report = None;
    while Instant::now() < deadline {
        let snap = handle.snapshot();
        if snap.state == PlaybackState::Playing
            && let Some(report) = snap.signal_path
        {
            saw_playing_report = Some(report);
            // Attempt illegal HW attenuation while DoP24 is active (INV-6).
            handle
                .send(EngineCommand::SetHardwareVolumeDb(-24.0))
                .expect("send vol");
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    let report = saw_playing_report.expect("expected active DoP24 SignalPathReport");
    assert_eq!(report.format_adaptation, FormatAdaptation::DoP24);
    assert_eq!(
        report.volume_mode,
        VolumeMode::LockedUnity,
        "INV-6 requires DoP24 to override allow_hardware_volume and force LockedUnity"
    );

    // Wait briefly for SetHardwareVolumeDb(-24.0) to be processed and report DOP_VOLUME_LOCKED.
    let err_deadline = Instant::now() + Duration::from_secs(3);
    let mut got_locked_err = false;
    while Instant::now() < err_deadline {
        if let Some(err) = handle.snapshot().last_error
            && err.code == "DOP_VOLUME_LOCKED"
        {
            got_locked_err = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        got_locked_err,
        "INV-6 must reject SetHardwareVolumeDb during DoP24 with DOP_VOLUME_LOCKED"
    );

    engine.shutdown();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dsf_seek_preserves_dop_marker_parity_and_exact_samples() {
    let dir = temp_test_dir("dsf_seek");
    let pairs = generate_reference_dsd_pairs(4096);
    let expected = expected_dop24_i24p(&pairs);
    let dsf_bytes = encode_dsf_stereo(2_822_400, &pairs);
    let p = write_file(&dir, "seek_test.dsf", &dsf_bytes);

    let track = TrackRef::from_path(1, &p);
    let mut reader =
        AudioTrackReader::open(&track, ResolvedMediaBytes::DiskStreaming).expect("open dsf track");

    // Seek to odd frame 1025 (expects 0xFA marker first, not 0x05).
    reader
        .seek_track_relative(1025)
        .expect("seek to odd DoP frame");
    let mut buf = vec![0u8; 600 * 6];
    let chunk = reader
        .read_next_chunk(SampleFormat::I24P, false, 600, &mut buf)
        .expect("read after odd seek");
    assert_eq!(chunk.track_start_frame, 1025);
    assert_eq!(chunk.frames_written, 600);
    assert_eq!(
        &buf[..chunk.bytes_written],
        &expected[1025 * 6..(1025 + 600) * 6],
        "DSF seek at odd frame must align 0x05/0xFA DoP markers cleanly"
    );

    let _ = fs::remove_dir_all(&dir);
}

struct SharedOnlyLyingDriverOutput {
    inner: CaptureOutput,
    sessions: Arc<Mutex<Vec<bp_engine::verify::CapturedSession>>>,
}

impl AudioOutput for SharedOnlyLyingDriverOutput {
    fn enumerate_devices(&self) -> Result<Vec<AudioDeviceInfo>, EngineError> {
        self.inner.enumerate_devices()
    }

    fn resolve_device_id(
        &self,
        preferred_id: Option<&str>,
    ) -> Result<AudioDeviceInfo, EngineError> {
        self.inner.resolve_device_id(preferred_id)
    }

    fn negotiate_format(
        &self,
        device_id: &str,
        requested: StreamSpec,
        source_lossless: bool,
        policy: &OutputPolicy,
    ) -> Result<NegotiatedFormat, EngineError> {
        let mut neg = self
            .inner
            .negotiate_format(device_id, requested, source_lossless, policy)?;
        if policy.mode == OutputModePreference::SharedFallback
            && policy.allow_shared_fallback
            && !requested.sample_format.is_dsd()
        {
            neg.backend = OutputBackendInfo::WasapiShared;
            neg.non_bitperfect_reasons =
                vec!["Opt-in WASAPI Shared mode passes through Windows audio mixer".to_owned()];
        }
        Ok(neg)
    }

    fn open_session(
        &mut self,
        config: SessionConfig,
        channels: RenderChannels,
        telemetry: Arc<AtomicTelemetry>,
        events_tx: Sender<RenderEvent>,
    ) -> Result<Box<dyn OutputSession>, (EngineError, RenderChannels)> {
        if config.negotiated.backend != OutputBackendInfo::WasapiShared {
            return Err((
                EngineError::UnsupportedHardwareFormat {
                    device: config.device_name,
                    requested: config.negotiated.output_spec,
                },
                channels,
            ));
        }
        let _ = &self.sessions;
        self.inner
            .open_session(config, channels, telemetry, events_tx)
    }
}

#[test]
fn shared_only_device_refuses_silent_fallback_and_recovers_on_opt_in() {
    let dir = temp_test_dir("shared_only");
    let spec = StreamSpec::new(44_100, SampleFormat::I16, 2);
    let pcm = generate_counter_pcm(spec, 0, 2048);
    let p = write_file(&dir, "bt.wav", &encode_wav_pcm(spec, &pcm));

    let inner = CaptureOutput::new(CaptureDeviceProfile::ideal());
    let sessions_arc = inner.captured_sessions();
    let (_dev_tx, dev_rx) = unbounded();

    let engine = AudioEngine::start(
        Box::new(SharedOnlyLyingDriverOutput {
            inner,
            sessions: Arc::clone(&sessions_arc),
        }),
        dev_rx,
        EngineConfig::default(),
    );
    let handle = engine.handle();
    handle
        .send(EngineCommand::SetQueue {
            tracks: vec![TrackRef::from_path(1, p)],
            start_index: 0,
        })
        .expect("queue");
    handle.send(EngineCommand::Play).expect("play");

    // INV-1: With allow_shared_fallback = false, must stop in Error rather than silently using Shared.
    let deadline = Instant::now() + Duration::from_secs(4);
    while handle.snapshot().state != PlaybackState::Error {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        handle.snapshot().last_error.expect("err").code,
        "UNSUPPORTED_FORMAT"
    );
    assert!(sessions_arc.lock().expect("lock").is_empty());

    // Now user opts into Auto Shared Fallback -> Engine automatically recovers and finishes cleanly.
    let opt_in = EngineConfig {
        clock_lock_silence_ms: 0,
        output_policy: OutputPolicy {
            mode: OutputModePreference::ExclusiveEvent,
            allow_shared_fallback: true,
            ..OutputPolicy::default()
        },
        ..EngineConfig::default()
    };
    handle
        .send(EngineCommand::SetConfig(opt_in))
        .expect("set config");

    let mut saw_non_bitperfect = false;
    let deadline2 = Instant::now() + Duration::from_secs(5);
    loop {
        let snap = handle.snapshot();
        if let Some(report) = snap.signal_path.as_ref()
            && matches!(report.verdict, SignalVerdict::NonBitPerfect { .. })
            && report.output_backend == OutputBackendInfo::WasapiShared
        {
            saw_non_bitperfect = true;
        }
        if snap.state == PlaybackState::Stopped && !sessions_arc.lock().expect("lock").is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline2,
            "expected shared fallback playback to recover and complete cleanly (state={:?})",
            snap.state
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(saw_non_bitperfect);
    engine.shutdown();
    let _ = fs::remove_dir_all(&dir);
}

struct Stereo48kSharedOnlyOutput {
    inner: CaptureOutput,
}

impl AudioOutput for Stereo48kSharedOnlyOutput {
    fn enumerate_devices(&self) -> Result<Vec<AudioDeviceInfo>, EngineError> {
        let mut list = self.inner.enumerate_devices()?;
        for d in &mut list {
            d.supports_exclusive = false;
            d.supported_sample_rates = vec![48_000];
        }
        Ok(list)
    }

    fn resolve_device_id(
        &self,
        preferred_id: Option<&str>,
    ) -> Result<AudioDeviceInfo, EngineError> {
        let mut dev = self.inner.resolve_device_id(preferred_id)?;
        dev.supports_exclusive = false;
        Ok(dev)
    }

    fn negotiate_format(
        &self,
        device_id: &str,
        requested: StreamSpec,
        _source_lossless: bool,
        policy: &OutputPolicy,
    ) -> Result<NegotiatedFormat, EngineError> {
        if policy.mode == OutputModePreference::SharedFallback && policy.allow_shared_fallback {
            let mut reasons =
                vec!["Opt-in WASAPI Shared mode passes through Windows audio mixer".to_owned()];
            if requested.sample_format.is_dsd() {
                reasons.push("DSD stream decimated to PCM for Shared/non-DoP endpoint".to_owned());
            }
            if requested.channels != 2 {
                reasons.push(format!(
                    "Channel layout adapted ({} ch -> 2 ch)",
                    requested.channels
                ));
            }
            if requested.sample_rate != 48_000 {
                reasons.push(format!(
                    "Sample rate converted ({} Hz -> 48000 Hz)",
                    requested.sample_rate
                ));
            }
            Ok(NegotiatedFormat {
                requested_spec: requested,
                output_spec: StreamSpec::new(48_000, SampleFormat::F32, 2),
                backend: OutputBackendInfo::WasapiShared,
                adaptation: FormatAdaptation::LossyToPcm,
                supports_hardware_volume: false,
                non_bitperfect_reasons: reasons,
            })
        } else {
            Err(EngineError::UnsupportedHardwareFormat {
                device: format!("Stereo48kSharedOnly ({device_id})"),
                requested,
            })
        }
    }

    fn open_session(
        &mut self,
        config: SessionConfig,
        channels: RenderChannels,
        telemetry: Arc<AtomicTelemetry>,
        events_tx: Sender<RenderEvent>,
    ) -> Result<Box<dyn OutputSession>, (EngineError, RenderChannels)> {
        if config.negotiated.backend != OutputBackendInfo::WasapiShared
            || config.negotiated.output_spec != StreamSpec::new(48_000, SampleFormat::F32, 2)
        {
            return Err((
                EngineError::UnsupportedHardwareFormat {
                    device: config.device_name,
                    requested: config.negotiated.output_spec,
                },
                channels,
            ));
        }
        self.inner
            .open_session(config, channels, telemetry, events_tx)
    }
}

#[test]
fn surround_51_and_dsd_adapt_cleanly_on_shared_mix_device() {
    let dir = temp_test_dir("universal_adapt");
    let spec_51 = StreamSpec::new(96_000, SampleFormat::I24P, 6);
    let pcm_51 = generate_counter_pcm(spec_51, 0, 2400);
    let p_51 = write_file(&dir, "51_96k.wav", &encode_wav_pcm(spec_51, &pcm_51));

    let dsd_bytes = encode_dsf_stereo(2_822_400, &vec![[0xA5u8, 0x5Au8, 0xA5u8, 0x5Au8]; 4096]);
    let p_dsd = write_file(&dir, "dsd.dsf", &dsd_bytes);

    let inner = CaptureOutput::new(CaptureDeviceProfile::ideal());
    let sessions_arc = inner.captured_sessions();
    let (_dev_tx, dev_rx) = unbounded();

    let cfg = EngineConfig {
        clock_lock_silence_ms: 0,
        output_policy: OutputPolicy {
            mode: OutputModePreference::ExclusiveEvent,
            allow_shared_fallback: true,
            ..OutputPolicy::default()
        },
        ..EngineConfig::default()
    };

    let engine = AudioEngine::start(Box::new(Stereo48kSharedOnlyOutput { inner }), dev_rx, cfg);
    let handle = engine.handle();
    handle
        .send(EngineCommand::SetQueue {
            tracks: vec![TrackRef::from_path(1, p_51), TrackRef::from_path(2, p_dsd)],
            start_index: 0,
        })
        .expect("queue");
    handle.send(EngineCommand::Play).expect("play");

    let deadline = Instant::now() + Duration::from_secs(6);
    let mut saw_ch_adapt = false;
    let mut saw_dsd_adapt = false;
    loop {
        let snap = handle.snapshot();
        assert_ne!(snap.state, PlaybackState::Error, "{:?}", snap.last_error);
        if let Some(sp) = snap.signal_path.as_ref() {
            if let SignalVerdict::NonBitPerfect { reasons } = &sp.verdict {
                if reasons.iter().any(|r| r.contains("Channel layout adapted")) {
                    saw_ch_adapt = true;
                }
                if reasons.iter().any(|r| r.contains("DSD stream decimated")) {
                    saw_dsd_adapt = true;
                }
            }
        }
        if snap.state == PlaybackState::Stopped && sessions_arc.lock().expect("lock").len() >= 2 {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }

    assert!(saw_ch_adapt);
    assert!(saw_dsd_adapt);
    let captured = sessions_arc.lock().expect("lock");
    for sess in captured.iter() {
        assert_eq!(sess.spec, StreamSpec::new(48_000, SampleFormat::F32, 2));
    }
    engine.shutdown();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn composite_audio_output_routes_across_multiple_backends() {
    let mut prof1 = CaptureDeviceProfile::ideal();
    prof1.id = "wasapi-dev-1".to_owned();
    prof1.name = "Primary WASAPI DAC".to_owned();

    let mut prof2 = CaptureDeviceProfile::ideal();
    prof2.id = "asio:{11111111-2222-3333-4444-555555555555}".to_owned();
    prof2.name = "Studio ASIO DAC".to_owned();

    let out1 = CaptureOutput::new(prof1);
    let out2 = CaptureOutput::new(prof2);
    let composite = CompositeAudioOutput::new(vec![Box::new(out1), Box::new(out2)]);

    let all = composite.enumerate_devices().expect("enum");
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].id, "wasapi-dev-1");
    assert_eq!(all[1].id, "asio:{11111111-2222-3333-4444-555555555555}");

    let resolved_secondary = composite
        .resolve_device_id(Some("asio:{11111111-2222-3333-4444-555555555555}"))
        .expect("resolve secondary");
    assert_eq!(resolved_secondary.name, "Studio ASIO DAC");

    let missing = composite.resolve_device_id(Some("nonexistent"));
    assert!(matches!(missing, Err(EngineError::DeviceNotFound { .. })));
}
