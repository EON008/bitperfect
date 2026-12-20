//! Thin headless CLI for `bp-engine`: `devices`, `play`, and `verify`.

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use bp_engine::output::CompositeAudioOutput;
use bp_engine::output::wasapi::WasapiOutput;
use bp_engine::output::wasapi::watcher::WasapiDeviceWatcher;
use bp_engine::verify::run_bit_exactness_suite;
use bp_engine::{
    AudioEngine, AudioOutput, EngineCommand, EngineConfig, LatencyTier, OutputModePreference,
    OutputPolicy, PlaybackState, SignalVerdict, TrackRef,
};

fn build_cli_output() -> CompositeAudioOutput {
    #[allow(unused_mut)]
    let mut backends: Vec<Box<dyn AudioOutput>> = vec![Box::new(WasapiOutput::new())];
    #[cfg(all(windows, feature = "asio"))]
    backends.push(Box::new(bp_output_asio::AsioOutput::new()));
    CompositeAudioOutput::new(backends)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        print_usage();
        return ExitCode::SUCCESS;
    }

    match args[0].as_str() {
        "devices" => cmd_devices(&args[1..]),
        "play" => cmd_play(&args[1..]),
        "verify" => cmd_verify(&args[1..]),
        "-h" | "--help" | "help" => {
            print_usage();
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("Unknown subcommand: {other}");
            print_usage();
            ExitCode::FAILURE
        }
    }
}

fn print_usage() {
    println!("bitperfect headless CLI");
    println!("Usage:");
    println!("  bp-cli devices [--asio] [--json]");
    println!(
        "  bp-cli play [--device <id-or-name>] [--poll] [--shared] [--auto-shared] [--strict] [--silence-ms <0..300>] [--tier low|balanced|safe] <files...>"
    );
    println!("  bp-cli verify [--json]");
}

fn cmd_devices(args: &[String]) -> ExitCode {
    let as_json = args.iter().any(|a| a == "--json");
    let use_asio = args.iter().any(|a| a == "--asio");

    #[cfg(feature = "asio")]
    if use_asio {
        let output = bp_output_asio::AsioOutput::new();
        return print_devices_result(output.enumerate_devices(), as_json);
    }

    if use_asio {
        eprintln!("ASIO listing requires building bp-cli with '--features asio'.");
        return ExitCode::FAILURE;
    }

    let output = build_cli_output();
    print_devices_result(output.enumerate_devices(), as_json)
}

fn print_devices_result(
    res: Result<Vec<bp_engine::AudioDeviceInfo>, bp_engine::EngineError>,
    as_json: bool,
) -> ExitCode {
    match res {
        Ok(devices) => {
            if as_json {
                match serde_json::to_string_pretty(&devices) {
                    Ok(s) => println!("{s}"),
                    Err(e) => {
                        eprintln!("JSON error: {e}");
                        return ExitCode::FAILURE;
                    }
                }
            } else if devices.is_empty() {
                println!("No active Windows audio render endpoints found.");
            } else {
                for dev in devices {
                    let def_tag = if dev.is_default { " [DEFAULT]" } else { "" };
                    let excl = if dev.supports_exclusive {
                        "Exclusive"
                    } else {
                        "SharedOnly"
                    };
                    let hw_vol = if dev.supports_hardware_volume {
                        "HW-Vol"
                    } else {
                        "Unity"
                    };
                    let drv = if dev.id.starts_with("asio:") {
                        "ASIO"
                    } else {
                        "WASAPI"
                    };
                    println!("{}{def_tag}", dev.name);
                    println!("  id:      {}", dev.id);
                    println!(
                        "  caps:    {drv} | {excl} | {hw_vol} | max {} ch",
                        dev.max_channels
                    );
                    println!("  rates:   {:?}", dev.supported_sample_rates);
                    println!("  formats: {:?}", dev.supported_formats);
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("Failed to enumerate audio devices: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_verify(args: &[String]) -> ExitCode {
    let as_json = args.iter().any(|a| a == "--json");
    match run_bit_exactness_suite() {
        Ok(summary) => {
            if as_json {
                let rows: Vec<serde_json::Value> = summary
                    .cases
                    .iter()
                    .map(|c| {
                        serde_json::json!({
                            "name": c.name,
                            "container": c.container,
                            "expected_sha256": c.expected_sha256,
                            "actual_sha256": c.actual_sha256,
                            "expected_verdict": c.expected_verdict,
                            "passed": c.passed,
                            "detail": c.detail,
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::json!({
                        "all_passed": summary.all_passed,
                        "total": summary.cases.len(),
                        "cases": rows,
                    })
                );
            } else {
                let passed_count = summary.cases.iter().filter(|c| c.passed).count();
                for c in &summary.cases {
                    let status = if c.passed { "PASS" } else { "FAIL" };
                    println!(
                        "[{status}] {:<44} sha256={} ({})",
                        c.name,
                        c.actual_sha256.get(..12).unwrap_or(&c.actual_sha256),
                        c.detail
                    );
                }
                println!(
                    "\nBit-exactness summary: {passed_count}/{} passed.",
                    summary.cases.len()
                );
            }
            if summary.all_passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            eprintln!("Verification runner failed: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_play(args: &[String]) -> ExitCode {
    let mut device_query: Option<String> = None;
    let mut policy = OutputPolicy {
        allow_shared_fallback: true,
        ..OutputPolicy::default()
    };
    let mut silence_ms = 100u32;
    let mut tier = LatencyTier::Balanced;
    let mut files: Vec<PathBuf> = Vec::new();

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--device" => {
                idx += 1;
                if idx >= args.len() {
                    eprintln!("--device requires an argument");
                    return ExitCode::FAILURE;
                }
                device_query = Some(args[idx].clone());
            }
            "--poll" => {
                policy.mode = OutputModePreference::ExclusivePoll;
            }
            "--shared" => {
                policy.mode = OutputModePreference::SharedFallback;
                policy.allow_shared_fallback = true;
            }
            "--auto-shared" => {
                policy.allow_shared_fallback = true;
            }
            "--strict" => {
                policy.allow_shared_fallback = false;
            }
            "--silence-ms" => {
                idx += 1;
                if idx >= args.len() {
                    eprintln!("--silence-ms requires a number");
                    return ExitCode::FAILURE;
                }
                match args[idx].parse::<u32>() {
                    Ok(v) => silence_ms = v.min(300),
                    Err(_) => {
                        eprintln!("Invalid --silence-ms value");
                        return ExitCode::FAILURE;
                    }
                }
            }
            "--tier" => {
                idx += 1;
                if idx >= args.len() {
                    eprintln!("--tier requires low|balanced|safe");
                    return ExitCode::FAILURE;
                }
                tier = match args[idx].as_str() {
                    "low" => LatencyTier::Low,
                    "balanced" => LatencyTier::Balanced,
                    "safe" => LatencyTier::Safe,
                    other => {
                        eprintln!("Unknown tier '{other}'");
                        return ExitCode::FAILURE;
                    }
                };
            }
            flag if flag.starts_with('-') => {
                eprintln!("Unknown flag: {flag}");
                return ExitCode::FAILURE;
            }
            path => files.push(PathBuf::from(path)),
        }
        idx += 1;
    }

    if files.is_empty() {
        eprintln!("No audio files provided.");
        print_usage();
        return ExitCode::FAILURE;
    }

    let output = build_cli_output();
    let resolved_id = match device_query {
        Some(ref q) => match output.enumerate_devices() {
            Ok(list) => {
                let q_lower = q.to_lowercase();
                match list
                    .into_iter()
                    .find(|d| d.id == *q || d.name.to_lowercase().contains(&q_lower))
                    .map(|d| d.id)
                {
                    Some(id) => Some(id),
                    None => {
                        eprintln!("Audio output device '{q}' not found.");
                        return ExitCode::FAILURE;
                    }
                }
            }
            Err(e) => {
                eprintln!("Failed to query devices: {e}");
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };

    let (dev_tx, dev_rx) = crossbeam_channel::unbounded();
    let _watcher = WasapiDeviceWatcher::start(dev_tx);

    let cfg = EngineConfig {
        clock_lock_silence_ms: silence_ms,
        latency_tier: tier,
        output_policy: policy.clone(),
        ..EngineConfig::default()
    };

    let engine = AudioEngine::start(Box::new(output), dev_rx, cfg);
    let handle = engine.handle();

    if let Some(id) = resolved_id {
        if let Err(e) = handle.send(EngineCommand::SelectDevice {
            device_id: Some(id),
            policy,
        }) {
            eprintln!("Failed to select device: {e}");
            return ExitCode::FAILURE;
        }
    }

    let tracks: Vec<TrackRef> = files
        .into_iter()
        .enumerate()
        .map(|(i, p)| TrackRef::from_path((i + 1) as u64, p))
        .collect();

    if handle
        .send(EngineCommand::SetQueue {
            tracks,
            start_index: 0,
        })
        .is_err()
        || handle.send(EngineCommand::Play).is_err()
    {
        eprintln!("Failed to start playback");
        return ExitCode::FAILURE;
    }

    let mut saw_playing = false;
    let mut last_print = Instant::now() - Duration::from_secs(1);
    let exit_code = loop {
        let snap = handle.snapshot();
        if snap.state == PlaybackState::Playing {
            saw_playing = true;
        }
        if last_print.elapsed() >= Duration::from_millis(200) {
            last_print = Instant::now();
            if let Some(sp) = &snap.signal_path {
                let verdict_str = match &sp.verdict {
                    SignalVerdict::BitPerfect => "BIT-PERFECT",
                    SignalVerdict::LosslessZeroPadded => "LOSSLESS ZERO-PAD",
                    SignalVerdict::NonBitPerfect { .. } => "NON-BIT-PERFECT",
                };
                let sr = sp.output_spec.sample_rate.max(1);
                let pos_s = snap.position_frames / u64::from(sr);
                let tot_s = snap.total_frames / u64::from(sr);
                print!(
                    "\r[{:?}] Track {}/{} | {:02}:{:02}/{:02}:{:02} | {} | {:?} | {} Hz {:?} | buf {} | xruns: {}   ",
                    snap.state,
                    snap.queue_index.map_or(0, |i| i + 1),
                    snap.queue_len,
                    pos_s / 60,
                    pos_s % 60,
                    tot_s / 60,
                    tot_s % 60,
                    verdict_str,
                    sp.output_backend,
                    sp.output_spec.sample_rate,
                    sp.output_spec.sample_format,
                    sp.hardware_buffer_frames,
                    snap.xrun_count,
                );
                let _ = io::stdout().flush();
            }
        }

        match snap.state {
            PlaybackState::Stopped if saw_playing => {
                println!("\nQueue finished cleanly.");
                break ExitCode::SUCCESS;
            }
            PlaybackState::Error => {
                println!();
                if let Some(err) = snap.last_error {
                    eprintln!("Error [{}]: {}", err.code, err.message);
                    if let Some(hint) = err.hint {
                        eprintln!("Hint: {hint}");
                    }
                }
                break ExitCode::FAILURE;
            }
            _ => std::thread::sleep(Duration::from_millis(40)),
        }
    };

    engine.shutdown();
    exit_code
}
