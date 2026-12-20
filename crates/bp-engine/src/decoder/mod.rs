//! Symphonia & DSD decoding, exact integer packing, DoP v1.1 framing, and compressed RAM prefetching.

pub mod dsd;
pub mod fallback_dsp;
pub mod packer;
pub mod prefetch;
pub mod reader;

use std::path::Path;

use crate::core::{EngineError, SampleFormat, StreamSpec, TrackRef, TransportMode};
pub use dsd::DsdTrackReader;
pub use fallback_dsp::FallbackAdapter;
pub use packer::{PackStats, compute_channel_layout, pack_audio_buffer};
pub use prefetch::{CompressedPrefetchCache, ResolvedMediaBytes, SharedBytes};
pub use reader::{
    DecodedChunk, MAX_CONSECUTIVE_DECODE_ERRORS, SymphoniaTrackReader, is_lossless_codec,
};

/// Unified track reader routing `.dsf`/`.dff` to [`DsdTrackReader`] and PCM/compressed codecs to
/// [`SymphoniaTrackReader`].
pub enum AudioTrackReader {
    Symphonia(SymphoniaTrackReader),
    Dsd(DsdTrackReader),
}

impl AudioTrackReader {
    /// Open and probe a `TrackRef` using the resolved RAM/disk media source.
    pub fn open(track: &TrackRef, media: ResolvedMediaBytes) -> Result<Self, EngineError> {
        if DsdTrackReader::is_dsd_path(&track.path) {
            Ok(Self::Dsd(DsdTrackReader::open(track, media)?))
        } else {
            Ok(Self::Symphonia(SymphoniaTrackReader::open(track, media)?))
        }
    }

    #[must_use]
    pub const fn source_spec(&self) -> StreamSpec {
        match self {
            Self::Symphonia(r) => r.source_spec(),
            Self::Dsd(r) => r.source_spec(),
        }
    }

    #[must_use]
    pub fn source_codec(&self) -> &str {
        match self {
            Self::Symphonia(r) => r.source_codec(),
            Self::Dsd(r) => r.source_codec(),
        }
    }

    #[must_use]
    pub const fn is_lossless(&self) -> bool {
        match self {
            Self::Symphonia(r) => r.is_lossless(),
            Self::Dsd(r) => r.is_lossless(),
        }
    }

    #[must_use]
    pub const fn transport_mode(&self) -> TransportMode {
        match self {
            Self::Symphonia(r) => r.transport_mode(),
            Self::Dsd(r) => r.transport_mode(),
        }
    }

    #[must_use]
    pub const fn source_bits_per_sample(&self) -> u16 {
        match self {
            Self::Symphonia(r) => r.source_bits_per_sample(),
            Self::Dsd(r) => r.source_bits_per_sample(),
        }
    }

    #[must_use]
    pub const fn total_track_frames(&self) -> u64 {
        match self {
            Self::Symphonia(r) => r.total_track_frames(),
            Self::Dsd(r) => r.total_track_frames(),
        }
    }

    #[must_use]
    pub const fn remaining_frames(&self) -> u64 {
        match self {
            Self::Symphonia(r) => r.remaining_frames(),
            Self::Dsd(r) => r.remaining_frames(),
        }
    }

    #[must_use]
    pub fn remaining_seconds(&self) -> f64 {
        match self {
            Self::Symphonia(r) => r.remaining_seconds(),
            Self::Dsd(r) => r.remaining_seconds(),
        }
    }

    #[must_use]
    pub const fn total_decode_errors(&self) -> u64 {
        match self {
            Self::Symphonia(r) => r.total_decode_errors(),
            Self::Dsd(r) => r.total_decode_errors(),
        }
    }

    pub fn seek_track_relative(&mut self, track_relative_frame: u64) -> Result<(), EngineError> {
        match self {
            Self::Symphonia(r) => r.seek_track_relative(track_relative_frame),
            Self::Dsd(r) => r.seek_track_relative(track_relative_frame),
        }
    }

    pub fn retarget_cue_slice(
        &mut self,
        new_start_frame: u64,
        new_end_frame: Option<u64>,
    ) -> Result<(), EngineError> {
        match self {
            Self::Symphonia(r) => r.retarget_cue_slice(new_start_frame, new_end_frame),
            Self::Dsd(r) => r.retarget_cue_slice(new_start_frame, new_end_frame),
        }
    }

    #[must_use]
    pub fn is_same_file(&self, other_path: &Path) -> bool {
        match self {
            Self::Symphonia(r) => r.is_same_file(other_path),
            Self::Dsd(r) => r.is_same_file(other_path),
        }
    }

    pub fn read_next_chunk(
        &mut self,
        target_format: SampleFormat,
        allow_lossy_float_to_int: bool,
        max_frames: usize,
        out_bytes: &mut [u8],
    ) -> Result<DecodedChunk, EngineError> {
        match self {
            Self::Symphonia(r) => r.read_next_chunk(
                target_format,
                allow_lossy_float_to_int,
                max_frames,
                out_bytes,
            ),
            Self::Dsd(r) => r.read_next_chunk(
                target_format,
                allow_lossy_float_to_int,
                max_frames,
                out_bytes,
            ),
        }
    }
}
