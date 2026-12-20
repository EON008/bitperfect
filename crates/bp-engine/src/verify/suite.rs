//! Level 1 automated SHA-256 bit-exactness verification suite (`bp-cli verify`).

use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::core::{
    EngineCommand, EngineConfig, EngineError, PlaybackState, SampleFormat, SignalVerdict,
    StreamSpec, TrackRef,
};
use crate::pipeline::AudioEngine;
use crate::verify::capture_output::{CaptureDeviceProfile, CaptureOutput, CapturedSession};
use crate::verify::fixtures::{
    TestVectorKind, encode_dff_stereo, encode_dsf_stereo, encode_verbatim_flac, encode_wav_pcm,
    expected_dop24_i24p, generate_reference_dsd_pairs, generate_reference_pcm, sha256_hex,
};

/// Result of one deterministic verification case.
#[derive(Clone, Debug)]
pub struct VerifyCaseResult {
    pub name: String,
    pub container: &'static str,
    pub expected_sha256: String,
    pub actual_sha256: String,
    pub expected_verdict: String,
    pub passed: bool,
    pub detail: String,
}

/// Summary of the full Level 1 SHA-256 suite.
#[derive(Clone, Debug)]
pub struct VerifySuiteSummary {
    pub cases: Vec<VerifyCaseResult>,
    pub all_passed: bool,
}

/// Run all Level 1 bit-exactness tests through the production `AudioEngine` pipeline.
pub fn run_bit_exactness_suite() -> Result<VerifySuiteSummary, EngineError> {
    let temp_dir = std::env::temp_dir().join(format!("bp_verify_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).map_err(|source| EngineError::Io {
        path: Some(temp_dir.clone()),
        source,
    })?;

    let mut cases = Vec::new();
    let vectors = [
        TestVectorKind::FullScaleExtremes,
        TestVectorKind::WalkingOnes,
        TestVectorKind::LsbToggleTrain,
        TestVectorKind::ChannelDistinctPrbs15,
    ];

    // 1. Native pass across WAV (I16, I24P, I32, F32) and FLAC (I16, I24P).
    for kind in vectors {
        for (label, sr, fmt, ch, use_flac) in [
            ("i16_stereo_wav", 44_100, SampleFormat::I16, 2u16, false),
            ("i24p_stereo_wav", 96_000, SampleFormat::I24P, 2u16, false),
            ("i32_stereo_wav", 192_000, SampleFormat::I32, 2u16, false),
            ("f32_stereo_wav", 48_000, SampleFormat::F32, 2u16, false),
            ("i16_stereo_flac", 44_100, SampleFormat::I16, 2u16, true),
            ("i24p_stereo_flac", 96_000, SampleFormat::I24P, 2u16, true),
        ] {
            let spec = StreamSpec::new(sr, fmt, ch);
            let res = verify_single_case(
                &temp_dir,
                &format!("{}_{}", kind.name(), label),
                kind,
                spec,
                use_flac,
                CaptureDeviceProfile::ideal(),
                SignalVerdict::BitPerfect,
                4096,
            )?;
            cases.push(res);
        }
    }

    // 2. Zero-padded container pass (`S24 -> I24In32` & `S16 -> I24In32`).
    for (label, fmt, use_flac, profile) in [
        (
            "s24_to_i24in32_wav",
            SampleFormat::I24P,
            false,
            CaptureDeviceProfile::xmos_24in32_only(),
        ),
        (
            "s24_to_i24in32_flac",
            SampleFormat::I24P,
            true,
            CaptureDeviceProfile::xmos_24in32_only(),
        ),
        (
            "s16_to_i24in32_wav",
            SampleFormat::I16,
            false,
            CaptureDeviceProfile::container_32bit_only(),
        ),
        (
            "s16_to_i24in32_flac",
            SampleFormat::I16,
            true,
            CaptureDeviceProfile::container_32bit_only(),
        ),
    ] {
        let spec = StreamSpec::new(96_000, fmt, 2);
        let res = verify_zero_padded_case(
            &temp_dir,
            &format!("walking_ones_{label}"),
            TestVectorKind::WalkingOnes,
            spec,
            use_flac,
            profile,
            4096,
        )?;
        cases.push(res);
    }

    // 3. Multichannel SMPTE layout verification (5.1 & 7.1 PRBS-15).
    for (label, ch) in [("prbs15_5p1_i24p_wav", 6u16), ("prbs15_7p1_i16_wav", 8u16)] {
        let fmt = if ch == 6 {
            SampleFormat::I24P
        } else {
            SampleFormat::I16
        };
        let spec = StreamSpec::new(48_000, fmt, ch);
        let res = verify_single_case(
            &temp_dir,
            label,
            TestVectorKind::ChannelDistinctPrbs15,
            spec,
            false,
            CaptureDeviceProfile::ideal(),
            SignalVerdict::BitPerfect,
            4096,
        )?;
        cases.push(res);
    }

    // 4. Phase 4 DoP v1.1 verification (DSF DSD64, DFF DSD64, DSF DSD128).
    for (label, dsd_rate_hz, use_dff) in [
        ("dsd64_dsf_dop24", 2_822_400u32, false),
        ("dsd64_dff_dop24", 2_822_400u32, true),
        ("dsd128_dsf_dop24", 5_644_800u32, false),
    ] {
        cases.push(verify_dop24_case(
            &temp_dir,
            label,
            dsd_rate_hz,
            use_dff,
            3072,
        )?);
    }

    let _ = fs::remove_dir_all(&temp_dir);
    let all_passed = cases.iter().all(|c| c.passed);
    Ok(VerifySuiteSummary { cases, all_passed })
}

fn verify_dop24_case(
    dir: &std::path::Path,
    name: &str,
    dsd_rate_hz: u32,
    use_dff: bool,
    dop_frames: usize,
) -> Result<VerifyCaseResult, EngineError> {
    let pairs = generate_reference_dsd_pairs(dop_frames);
    let expected_dop = expected_dop24_i24p(&pairs);
    let expected_sha = sha256_hex(&expected_dop);
    let ext = if use_dff { "dff" } else { "dsf" };
    let container_bytes = if use_dff {
        encode_dff_stereo(dsd_rate_hz, &pairs)
    } else {
        encode_dsf_stereo(dsd_rate_hz, &pairs)
    };
    let file_path = write_temp_fixture(dir, &format!("{name}.{ext}"), &container_bytes)?;

    let (sessions, verdict) = run_engine_capture(&file_path, CaptureDeviceProfile::ideal())?;
    if sessions.is_empty() {
        return Ok(VerifyCaseResult {
            name: name.to_owned(),
            container: ext,
            expected_sha256: expected_sha,
            actual_sha256: String::new(),
            expected_verdict: "BitPerfect".to_owned(),
            passed: false,
            detail: "No captured DoP session produced".to_owned(),
        });
    }

    let sess = &sessions[0];
    let slice = extract_non_prefill_payload(sess, expected_dop.len());
    let actual_sha = sha256_hex(slice);
    let verdict_ok = verdict.as_ref() == Some(&SignalVerdict::BitPerfect);
    let bytes_ok = slice == expected_dop.as_slice() && actual_sha == expected_sha;
    let passed = verdict_ok && bytes_ok;

    Ok(VerifyCaseResult {
        name: name.to_owned(),
        container: ext,
        expected_sha256: expected_sha,
        actual_sha256: actual_sha,
        expected_verdict: "BitPerfect".to_owned(),
        passed,
        detail: if passed {
            format!("OK ({dop_frames} DoP frames @ {dsd_rate_hz} Hz, markers 0x05/0xFA exact)")
        } else {
            format!(
                "MISMATCH (bytes_ok={bytes_ok}, verdict={verdict:?}, len={}/{})",
                slice.len(),
                expected_dop.len()
            )
        },
    })
}

#[allow(clippy::too_many_arguments)]
fn verify_single_case(
    dir: &std::path::Path,
    name: &str,
    kind: TestVectorKind,
    spec: StreamSpec,
    use_flac: bool,
    profile: CaptureDeviceProfile,
    expected_verdict: SignalVerdict,
    frames: usize,
) -> Result<VerifyCaseResult, EngineError> {
    let ref_pcm = generate_reference_pcm(kind, spec, frames);
    let expected_sha = sha256_hex(&ref_pcm);
    let ext = if use_flac { "flac" } else { "wav" };
    let container_bytes = if use_flac {
        encode_verbatim_flac(spec, &ref_pcm)
    } else {
        encode_wav_pcm(spec, &ref_pcm)
    };
    let file_path = write_temp_fixture(dir, &format!("{name}.{ext}"), &container_bytes)?;

    let (sessions, verdict) = run_engine_capture(&file_path, profile)?;
    if sessions.is_empty() {
        return Ok(VerifyCaseResult {
            name: name.to_owned(),
            container: ext,
            expected_sha256: expected_sha,
            actual_sha256: String::new(),
            expected_verdict: format!("{expected_verdict:?}"),
            passed: false,
            detail: "No captured audio session produced".to_owned(),
        });
    }

    let sess = &sessions[0];
    let slice = extract_non_prefill_payload(sess, ref_pcm.len());
    let actual_sha = sha256_hex(slice);
    let verdict_ok = verdict.as_ref() == Some(&expected_verdict);
    let bytes_ok = slice == ref_pcm.as_slice() && actual_sha == expected_sha;
    let passed = verdict_ok && bytes_ok;

    Ok(VerifyCaseResult {
        name: name.to_owned(),
        container: ext,
        expected_sha256: expected_sha,
        actual_sha256: actual_sha,
        expected_verdict: format!("{expected_verdict:?}"),
        passed,
        detail: if passed {
            format!("OK ({} frames, verdict {:?})", frames, verdict)
        } else {
            format!(
                "MISMATCH (bytes_ok={bytes_ok}, verdict={verdict:?}, len={}/{})",
                slice.len(),
                ref_pcm.len()
            )
        },
    })
}

fn verify_zero_padded_case(
    dir: &std::path::Path,
    name: &str,
    kind: TestVectorKind,
    source_spec: StreamSpec,
    use_flac: bool,
    profile: CaptureDeviceProfile,
    frames: usize,
) -> Result<VerifyCaseResult, EngineError> {
    let ref_pcm = generate_reference_pcm(kind, source_spec, frames);
    let expected_sha = sha256_hex(&ref_pcm);
    let ext = if use_flac { "flac" } else { "wav" };
    let container_bytes = if use_flac {
        encode_verbatim_flac(source_spec, &ref_pcm)
    } else {
        encode_wav_pcm(source_spec, &ref_pcm)
    };
    let file_path = write_temp_fixture(dir, &format!("{name}.{ext}"), &container_bytes)?;

    let (sessions, verdict) = run_engine_capture(&file_path, profile)?;
    if sessions.is_empty() {
        return Ok(VerifyCaseResult {
            name: name.to_owned(),
            container: ext,
            expected_sha256: expected_sha,
            actual_sha256: String::new(),
            expected_verdict: "LosslessZeroPadded".to_owned(),
            passed: false,
            detail: "No captured audio session".to_owned(),
        });
    }

    let sess = &sessions[0];
    let out_bytes_len = frames * source_spec.channels as usize * 4;
    let payload = extract_non_prefill_payload(sess, out_bytes_len);

    // Reconstruct original LSB samples from captured 32-bit LE container while strictly asserting
    // every padded low bit is zero (`verification-and-testing.md` §2.2).
    let mut reconstructed = Vec::with_capacity(ref_pcm.len());
    let mut bitmask_ok = payload.len() == out_bytes_len;

    for chunk in payload.chunks_exact(4) {
        let word = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        match source_spec.sample_format {
            SampleFormat::I24P => {
                if (word & 0x0000_00FF) != 0 {
                    bitmask_ok = false;
                }
                let s24 = word >> 8;
                reconstructed.extend_from_slice(&s24.to_le_bytes()[..3]);
            }
            SampleFormat::I16 => {
                if (word & 0x0000_FFFF) != 0 {
                    bitmask_ok = false;
                }
                let s16 = (word >> 16) as i16;
                reconstructed.extend_from_slice(&s16.to_le_bytes());
            }
            _ => {}
        }
    }

    let actual_sha = sha256_hex(&reconstructed);
    let verdict_ok = matches!(verdict, Some(SignalVerdict::LosslessZeroPadded));
    let passed = bitmask_ok && verdict_ok && actual_sha == expected_sha && reconstructed == ref_pcm;

    Ok(VerifyCaseResult {
        name: name.to_owned(),
        container: ext,
        expected_sha256: expected_sha,
        actual_sha256: actual_sha,
        expected_verdict: "LosslessZeroPadded".to_owned(),
        passed,
        detail: if passed {
            format!("OK (I24In32 zero-pad bitmask + SHA-256 verified, {frames} frames)")
        } else {
            format!("MISMATCH (bitmask_ok={bitmask_ok}, verdict={verdict:?})")
        },
    })
}

fn extract_non_prefill_payload(sess: &CapturedSession, expected_byte_len: usize) -> &[u8] {
    let start = sess.prefill_zero_bytes.min(sess.captured_bytes.len());
    let avail = &sess.captured_bytes[start..];
    &avail[..expected_byte_len.min(avail.len())]
}

fn write_temp_fixture(
    dir: &std::path::Path,
    file_name: &str,
    data: &[u8],
) -> Result<PathBuf, EngineError> {
    let path = dir.join(file_name);
    let mut f = File::create(&path).map_err(|source| EngineError::Io {
        path: Some(path.clone()),
        source,
    })?;
    f.write_all(data).map_err(|source| EngineError::Io {
        path: Some(path.clone()),
        source,
    })?;
    Ok(path)
}

fn run_engine_capture(
    path: &std::path::Path,
    profile: CaptureDeviceProfile,
) -> Result<(Vec<CapturedSession>, Option<SignalVerdict>), EngineError> {
    let output = CaptureOutput::new(profile);
    let captured_arc = output.captured_sessions();
    let (_dev_tx, dev_rx) = crossbeam_channel::unbounded();

    let cfg = EngineConfig {
        clock_lock_silence_ms: 0,
        ..EngineConfig::default()
    };

    let engine = AudioEngine::start(Box::new(output), dev_rx, cfg);
    let handle = engine.handle();

    handle.send(EngineCommand::SetQueue {
        tracks: vec![TrackRef::from_path(1, path)],
        start_index: 0,
    })?;
    handle.send(EngineCommand::Play)?;

    let mut observed_verdict = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snap = handle.snapshot();
        if let Some(sp) = snap.signal_path {
            observed_verdict = Some(sp.verdict);
        }
        match snap.state {
            PlaybackState::Stopped if observed_verdict.is_some() => break,
            PlaybackState::Error => {
                let msg = snap
                    .last_error
                    .map_or_else(|| "Engine error".to_owned(), |e| e.message);
                engine.shutdown();
                return Err(EngineError::InvalidState { message: msg });
            }
            _ if Instant::now() >= deadline => {
                engine.shutdown();
                return Err(EngineError::InvalidState {
                    message: "Timed out waiting for CaptureOutput completion".to_owned(),
                });
            }
            _ => std::thread::sleep(Duration::from_millis(5)),
        }
    }

    engine.shutdown();
    let sessions = captured_arc.lock().map(|g| g.clone()).unwrap_or_default();
    Ok((sessions, observed_verdict))
}
