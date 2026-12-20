//! Deterministic bit-exactness test fixtures, capture backend, and verification runner.

pub mod capture_output;
pub mod fixtures;
pub mod suite;

pub use capture_output::{CaptureDeviceProfile, CaptureOutput, CapturedSession};
pub use fixtures::{
    TestVectorKind, encode_verbatim_flac, encode_wav_pcm, generate_counter_pcm,
    generate_reference_pcm, sha256_hex,
};
pub use suite::{VerifyCaseResult, VerifySuiteSummary, run_bit_exactness_suite};
