//! Symphonia `0.6.1` demuxer/decoder wrapper with exact integer packing, seeking, CUE slicing,
//! and corrupt-packet isolation.

use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use symphonia::core::codecs::audio::{
    AudioCodecId, AudioDecoder, AudioDecoderOptions, well_known as codec_ids,
};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{TimeBase, Timestamp};

use crate::core::{EngineError, SampleFormat, StreamSpec, TrackRef, TransportMode};
use crate::decoder::packer::{PackStats, compute_channel_layout, pack_audio_buffer};
use crate::decoder::prefetch::ResolvedMediaBytes;

/// Maximum consecutive corrupt packets tolerated before aborting a track (`audio-pipeline.md` §3.3).
pub const MAX_CONSECUTIVE_DECODE_ERRORS: u32 = 5;

/// Buffered file wrapper implementing `MediaSource` (`256 KiB` read buffer for DiskStreaming).
struct BufferedFileSource {
    reader: BufReader<File>,
    byte_len: Option<u64>,
    seekable: bool,
}

impl BufferedFileSource {
    fn open(path: &Path) -> Result<Self, EngineError> {
        let file = File::open(path).map_err(|source| EngineError::Io {
            path: Some(path.to_path_buf()),
            source,
        })?;
        let (byte_len, seekable) = match file.metadata() {
            Ok(meta) => (Some(meta.len()), meta.is_file()),
            Err(_) => (None, false),
        };
        Ok(Self {
            reader: BufReader::with_capacity(256 * 1024, file),
            byte_len,
            seekable,
        })
    }
}

impl Read for BufferedFileSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.reader.read(buf)
    }
}

impl Seek for BufferedFileSource {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.reader.seek(pos)
    }
}

impl MediaSource for BufferedFileSource {
    fn is_seekable(&self) -> bool {
        self.seekable
    }

    fn byte_len(&self) -> Option<u64> {
        self.byte_len
    }
}

/// Decoded frame chunk sliced to the exact `[start_frame, end_frame)` and `AudioBlock` capacity.
pub struct DecodedChunk {
    pub track_start_frame: u64,
    pub frames_written: usize,
    pub bytes_written: usize,
    pub peak_l_bits: u32,
    pub peak_r_bits: u32,
    pub reached_track_end: bool,
}

/// Stateful per-track Symphonia `0.6.1` reader + decoder supporting intra-file CUE ranges.
pub struct SymphoniaTrackReader {
    path: PathBuf,
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    channel_order: Vec<usize>,
    source_spec: StreamSpec,
    source_codec: String,
    source_lossless: bool,
    source_bits_per_sample: u16,
    transport_mode: TransportMode,
    total_container_frames: u64,
    track_start_frame: u64,
    track_end_frame: Option<u64>,
    /// Next frame index relative to file frame 0 to emit.
    next_emit_frame: u64,
    /// Pending frame cursor inside `decoder.last_decoded()` when a packet spanned block limits.
    pending_packet_start_frame: u64,
    pending_packet_cursor: usize,
    pending_packet_frames: usize,
    eof_reached: bool,
    consecutive_decode_errors: u32,
    total_decode_errors: u64,
}

impl SymphoniaTrackReader {
    /// Open and probe a `TrackRef` from either preloaded RAM bytes or buffered disk streaming.
    pub fn open(track: &TrackRef, media: ResolvedMediaBytes) -> Result<Self, EngineError> {
        let transport_mode = media.transport_mode();
        let source: Box<dyn MediaSource> = match media {
            ResolvedMediaBytes::RamPreloaded(shared) => Box::new(Cursor::new(shared)),
            ResolvedMediaBytes::DiskStreaming => Box::new(BufferedFileSource::open(&track.path)?),
        };
        Self::open_from_source(track, source, transport_mode)
    }

    /// Open and probe a `TrackRef` from an arbitrary `MediaSource` (used by tests and `verify`).
    pub fn open_from_source(
        track: &TrackRef,
        source: Box<dyn MediaSource>,
        transport_mode: TransportMode,
    ) -> Result<Self, EngineError> {
        let mss = MediaSourceStream::new(source, Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = track.path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }

        let format = symphonia::default::get_probe()
            .probe(
                &hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| map_symphonia_err(&track.path, e))?;

        let selected = format
            .default_track(symphonia::core::formats::TrackType::Audio)
            .ok_or_else(|| EngineError::NoAudioTrack {
                path: Some(track.path.clone()),
            })?
            .clone();

        let audio_params = selected
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(|| EngineError::NoAudioTrack {
                path: Some(track.path.clone()),
            })?
            .clone();

        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&audio_params, &AudioDecoderOptions::default())
            .map_err(|e| map_symphonia_err(&track.path, e))?;

        // Read potentially amended params from decoder (e.g. FLAC StreamInfo amends params).
        let effective_params = decoder.codec_params().clone();
        let sample_rate = effective_params
            .sample_rate
            .ok_or_else(|| EngineError::Decode {
                path: Some(track.path.clone()),
                message: "Missing audio sample rate".to_owned(),
            })?;

        let fallback_ch = effective_params
            .channels
            .as_ref()
            .and_then(|c| u16::try_from(c.count()).ok())
            .unwrap_or(2);
        let (channel_mask, channel_order) =
            compute_channel_layout(effective_params.channels.as_ref(), fallback_ch);
        let channels = u16::try_from(channel_order.len()).unwrap_or(2);

        let (source_format, source_bits) = derive_source_format(
            effective_params.codec,
            effective_params.bits_per_sample,
            effective_params.sample_format,
        );
        let source_spec = StreamSpec::with_valid_bits(
            sample_rate,
            source_format,
            source_bits,
            channels,
            channel_mask,
        );

        let codec_info = decoder.codec_info();
        let source_lossless = is_lossless_codec(effective_params.codec);
        let source_codec = codec_info.long_name.to_owned();

        let total_container_frames = selected
            .num_frames
            .or_else(|| {
                let dur = selected.duration?;
                let tb = selected.time_base?;
                let t = tb.calc_duration(dur)?;
                let (secs, nanos) = t.parts();
                let frames = (secs.max(0) as u128 * sample_rate as u128)
                    + ((nanos as u128 * sample_rate as u128) / 1_000_000_000);
                u64::try_from(frames).ok()
            })
            .unwrap_or(0);

        let mut reader = Self {
            path: track.path.clone(),
            format,
            decoder,
            track_id: selected.id,
            time_base: selected.time_base,
            channel_order,
            source_spec,
            source_codec,
            source_lossless,
            source_bits_per_sample: source_bits,
            transport_mode,
            total_container_frames,
            track_start_frame: track.start_frame,
            track_end_frame: track.end_frame,
            next_emit_frame: track.start_frame,
            pending_packet_start_frame: 0,
            pending_packet_cursor: 0,
            pending_packet_frames: 0,
            eof_reached: false,
            consecutive_decode_errors: 0,
            total_decode_errors: 0,
        };

        if track.start_frame > 0 {
            reader.seek_track_relative(0)?;
        }

        Ok(reader)
    }

    /// True native specification of the source audio stream.
    #[must_use]
    pub const fn source_spec(&self) -> StreamSpec {
        self.source_spec
    }

    #[must_use]
    pub fn source_codec(&self) -> &str {
        &self.source_codec
    }

    #[must_use]
    pub const fn is_lossless(&self) -> bool {
        self.source_lossless
    }

    #[must_use]
    pub const fn transport_mode(&self) -> TransportMode {
        self.transport_mode
    }

    #[must_use]
    pub const fn source_bits_per_sample(&self) -> u16 {
        self.source_bits_per_sample
    }

    #[must_use]
    pub const fn total_track_frames(&self) -> u64 {
        let end = match self.track_end_frame {
            Some(e) => e,
            None => self.total_container_frames,
        };
        end.saturating_sub(self.track_start_frame)
    }

    /// Estimated remaining PCM frames in the current track.
    #[must_use]
    pub const fn remaining_frames(&self) -> u64 {
        let end = match self.track_end_frame {
            Some(e) => e,
            None => self.total_container_frames,
        };
        end.saturating_sub(self.next_emit_frame)
    }

    #[must_use]
    pub fn remaining_seconds(&self) -> f64 {
        if self.source_spec.sample_rate == 0 {
            return 0.0;
        }
        self.remaining_frames() as f64 / f64::from(self.source_spec.sample_rate)
    }

    #[must_use]
    pub const fn total_decode_errors(&self) -> u64 {
        self.total_decode_errors
    }

    /// Seek cleanly to `track_relative_frame` (relative to `track.start_frame`) with
    /// intra-packet frame precision.
    pub fn seek_track_relative(&mut self, track_relative_frame: u64) -> Result<(), EngineError> {
        let abs_target = self.track_start_frame.saturating_add(track_relative_frame);
        let ts = self.frame_to_timestamp(abs_target);
        let seek_res = self.format.seek(
            SeekMode::Coarse,
            SeekTo::Timestamp {
                ts,
                track_id: self.track_id,
            },
        );

        // If coarse seek landed past target or failed on edge case, fall back to accurate seek from 0.
        match seek_res {
            Ok(seeked) if self.timestamp_to_frame(seeked.actual_ts) <= abs_target => {}
            _ => {
                let _ = self.format.seek(
                    SeekMode::Accurate,
                    SeekTo::Timestamp {
                        ts: Timestamp::ZERO,
                        track_id: self.track_id,
                    },
                );
            }
        }

        self.decoder.reset();
        self.pending_packet_cursor = 0;
        self.pending_packet_frames = 0;
        self.pending_packet_start_frame = abs_target;
        self.next_emit_frame = abs_target;
        self.eof_reached = false;
        self.consecutive_decode_errors = 0;
        Ok(())
    }

    /// Switch CUE track window inside the already-open underlying container without re-probing.
    pub fn retarget_cue_slice(
        &mut self,
        new_start_frame: u64,
        new_end_frame: Option<u64>,
    ) -> Result<(), EngineError> {
        self.track_start_frame = new_start_frame;
        self.track_end_frame = new_end_frame;
        if self.next_emit_frame != new_start_frame {
            self.seek_track_relative(0)?;
        }
        Ok(())
    }

    /// Returns `true` if `track` points to the exact same underlying file as this open reader.
    #[must_use]
    pub fn is_same_file(&self, other_path: &Path) -> bool {
        self.path == other_path
    }

    /// Decode and pack the next chunk up to `max_frames` into `out_bytes` targeting `target_format`.
    pub fn read_next_chunk(
        &mut self,
        target_format: SampleFormat,
        allow_lossy_float_to_int: bool,
        max_frames: usize,
        out_bytes: &mut [u8],
    ) -> Result<DecodedChunk, EngineError> {
        if self.eof_reached {
            return Ok(DecodedChunk {
                track_start_frame: self.next_emit_frame.saturating_sub(self.track_start_frame),
                frames_written: 0,
                bytes_written: 0,
                peak_l_bits: 0,
                peak_r_bits: 0,
                reached_track_end: true,
            });
        }

        // Check CUE upper frame bound before decoding further.
        if let Some(end_frame) = self.track_end_frame {
            if self.next_emit_frame >= end_frame {
                self.eof_reached = true;
                return Ok(DecodedChunk {
                    track_start_frame: self.next_emit_frame.saturating_sub(self.track_start_frame),
                    frames_written: 0,
                    bytes_written: 0,
                    peak_l_bits: 0,
                    peak_r_bits: 0,
                    reached_track_end: true,
                });
            }
        }

        // If the previous decoded packet still has trailing frames, consume from `last_decoded()`.
        if self.pending_packet_cursor < self.pending_packet_frames {
            return self.consume_current_buffer(
                target_format,
                allow_lossy_float_to_int,
                max_frames,
                out_bytes,
            );
        }

        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(pkt)) => pkt,
                Ok(None) => {
                    self.eof_reached = true;
                    return Ok(DecodedChunk {
                        track_start_frame: self
                            .next_emit_frame
                            .saturating_sub(self.track_start_frame),
                        frames_written: 0,
                        bytes_written: 0,
                        peak_l_bits: 0,
                        peak_r_bits: 0,
                        reached_track_end: true,
                    });
                }
                Err(SymphoniaError::IoError(err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    self.eof_reached = true;
                    return Ok(DecodedChunk {
                        track_start_frame: self
                            .next_emit_frame
                            .saturating_sub(self.track_start_frame),
                        frames_written: 0,
                        bytes_written: 0,
                        peak_l_bits: 0,
                        peak_r_bits: 0,
                        reached_track_end: true,
                    });
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(err) => return Err(map_symphonia_err(&self.path, err)),
            };

            if packet.track_id != self.track_id {
                continue;
            }

            let pkt_start_frame = self.timestamp_to_frame(packet.pts);
            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    self.consecutive_decode_errors = 0;
                    let decoded_frames = decoded.frames();
                    if decoded_frames == 0 {
                        continue;
                    }

                    // Skip or intra-packet slice leading frames if seeking landed before `next_emit_frame`.
                    let pkt_end_frame = pkt_start_frame.saturating_add(decoded_frames as u64);
                    if pkt_end_frame <= self.next_emit_frame {
                        continue;
                    }

                    let lead_skip = self.next_emit_frame.saturating_sub(pkt_start_frame) as usize;
                    self.pending_packet_start_frame = pkt_start_frame;
                    self.pending_packet_cursor = lead_skip;
                    self.pending_packet_frames = decoded_frames;

                    return self.consume_current_buffer(
                        target_format,
                        allow_lossy_float_to_int,
                        max_frames,
                        out_bytes,
                    );
                }
                Err(SymphoniaError::DecodeError(_)) => {
                    self.total_decode_errors += 1;
                    self.consecutive_decode_errors += 1;
                    if self.consecutive_decode_errors > MAX_CONSECUTIVE_DECODE_ERRORS {
                        return Err(EngineError::CorruptStreamExceeded {
                            path: Some(self.path.clone()),
                            skipped_packets: self.consecutive_decode_errors,
                        });
                    }
                    continue;
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(err) => return Err(map_symphonia_err(&self.path, err)),
            }
        }
    }

    fn consume_current_buffer(
        &mut self,
        target_format: SampleFormat,
        allow_lossy_float_to_int: bool,
        max_frames: usize,
        out_bytes: &mut [u8],
    ) -> Result<DecodedChunk, EngineError> {
        let start = self.pending_packet_cursor;
        let available = self.pending_packet_frames.saturating_sub(start);
        let mut take = available.min(max_frames);
        let mut reached_track_end = false;

        if let Some(end_frame) = self.track_end_frame {
            let rem_track = end_frame.saturating_sub(self.next_emit_frame) as usize;
            if take >= rem_track {
                take = rem_track;
                reached_track_end = true;
            }
        }

        let track_rel_start = self.next_emit_frame.saturating_sub(self.track_start_frame);
        let buf = self.decoder.last_decoded();
        let PackStats {
            frames_written,
            bytes_written,
            peak_l_bits,
            peak_r_bits,
        } = pack_audio_buffer(
            &buf,
            start..start + take,
            self.source_bits_per_sample,
            target_format,
            &self.channel_order,
            allow_lossy_float_to_int,
            out_bytes,
        )?;

        self.pending_packet_cursor = start + frames_written;
        self.next_emit_frame = self.next_emit_frame.saturating_add(frames_written as u64);

        if reached_track_end {
            self.eof_reached = true;
        }

        Ok(DecodedChunk {
            track_start_frame: track_rel_start,
            frames_written,
            bytes_written,
            peak_l_bits,
            peak_r_bits,
            reached_track_end,
        })
    }

    fn frame_to_timestamp(&self, frame: u64) -> Timestamp {
        let sr = u64::from(self.source_spec.sample_rate.max(1));
        if let Some(tb) = self.time_base {
            // Convert `frame / sr` seconds to ticks where `1 tick = tb.numer / tb.denom` s:
            // ticks = frame * tb.denom / (sr * tb.numer)
            let numer = u128::from(tb.numer.get());
            let denom = u128::from(tb.denom.get());
            let ticks = (u128::from(frame) * denom) / (u128::from(sr) * numer);
            Timestamp::new(i64::try_from(ticks).unwrap_or(i64::MAX))
        } else {
            Timestamp::new(i64::try_from(frame).unwrap_or(i64::MAX))
        }
    }

    fn timestamp_to_frame(&self, ts: Timestamp) -> u64 {
        let ts_val = ts.get().max(0) as u64;
        let sr = u64::from(self.source_spec.sample_rate.max(1));
        if let Some(tb) = self.time_base {
            let numer = u128::from(tb.numer.get());
            let denom = u128::from(tb.denom.get());
            if numer == 1 && denom == u128::from(sr) {
                return ts_val;
            }
            let frames = (u128::from(ts_val) * numer * u128::from(sr)) / denom;
            u64::try_from(frames).unwrap_or(u64::MAX)
        } else {
            ts_val
        }
    }
}

fn derive_source_format(
    codec: AudioCodecId,
    bits_per_sample: Option<u32>,
    symphonia_fmt: Option<symphonia::core::audio::sample::SampleFormat>,
) -> (SampleFormat, u16) {
    use symphonia::core::audio::sample::SampleFormat as Sf;

    if matches!(
        codec,
        codec_ids::CODEC_ID_PCM_F32LE
            | codec_ids::CODEC_ID_PCM_F32BE
            | codec_ids::CODEC_ID_PCM_F32LE_PLANAR
            | codec_ids::CODEC_ID_PCM_F32BE_PLANAR
            | codec_ids::CODEC_ID_PCM_F64LE
            | codec_ids::CODEC_ID_PCM_F64BE
            | codec_ids::CODEC_ID_PCM_F64LE_PLANAR
            | codec_ids::CODEC_ID_PCM_F64BE_PLANAR
    ) || matches!(symphonia_fmt, Some(Sf::F32 | Sf::F64))
    {
        return (SampleFormat::F32, 32);
    }

    if !is_lossless_codec(codec) {
        return (SampleFormat::F32, 32);
    }

    let bits = bits_per_sample
        .and_then(|b| u16::try_from(b).ok())
        .or(match symphonia_fmt {
            Some(Sf::U8 | Sf::S8) => Some(8),
            Some(Sf::U16 | Sf::S16) => Some(16),
            Some(Sf::U24 | Sf::S24) => Some(24),
            Some(Sf::U32 | Sf::S32) => Some(32),
            _ => None,
        })
        .unwrap_or(24);

    let lane = if bits <= 16 {
        SampleFormat::I16
    } else if bits <= 24 {
        SampleFormat::I24P
    } else {
        SampleFormat::I32
    };
    (lane, bits)
}

/// Returns `true` for mathematically lossless codecs supported by Symphonia.
#[must_use]
pub fn is_lossless_codec(codec: AudioCodecId) -> bool {
    matches!(
        codec,
        codec_ids::CODEC_ID_FLAC
            | codec_ids::CODEC_ID_ALAC
            | codec_ids::CODEC_ID_WAVPACK
            | codec_ids::CODEC_ID_MONKEYS_AUDIO
            | codec_ids::CODEC_ID_TTA
            | codec_ids::CODEC_ID_RALF
            | codec_ids::CODEC_ID_TRUEHD
            | codec_ids::CODEC_ID_PCM_S32LE
            | codec_ids::CODEC_ID_PCM_S32LE_PLANAR
            | codec_ids::CODEC_ID_PCM_S32BE
            | codec_ids::CODEC_ID_PCM_S32BE_PLANAR
            | codec_ids::CODEC_ID_PCM_S24LE
            | codec_ids::CODEC_ID_PCM_S24LE_PLANAR
            | codec_ids::CODEC_ID_PCM_S24BE
            | codec_ids::CODEC_ID_PCM_S24BE_PLANAR
            | codec_ids::CODEC_ID_PCM_S16LE
            | codec_ids::CODEC_ID_PCM_S16LE_PLANAR
            | codec_ids::CODEC_ID_PCM_S16BE
            | codec_ids::CODEC_ID_PCM_S16BE_PLANAR
            | codec_ids::CODEC_ID_PCM_S8
            | codec_ids::CODEC_ID_PCM_S8_PLANAR
            | codec_ids::CODEC_ID_PCM_U32LE
            | codec_ids::CODEC_ID_PCM_U32LE_PLANAR
            | codec_ids::CODEC_ID_PCM_U32BE
            | codec_ids::CODEC_ID_PCM_U32BE_PLANAR
            | codec_ids::CODEC_ID_PCM_U24LE
            | codec_ids::CODEC_ID_PCM_U24LE_PLANAR
            | codec_ids::CODEC_ID_PCM_U24BE
            | codec_ids::CODEC_ID_PCM_U24BE_PLANAR
            | codec_ids::CODEC_ID_PCM_U16LE
            | codec_ids::CODEC_ID_PCM_U16LE_PLANAR
            | codec_ids::CODEC_ID_PCM_U16BE
            | codec_ids::CODEC_ID_PCM_U16BE_PLANAR
            | codec_ids::CODEC_ID_PCM_U8
            | codec_ids::CODEC_ID_PCM_U8_PLANAR
            | codec_ids::CODEC_ID_PCM_F32LE
            | codec_ids::CODEC_ID_PCM_F32LE_PLANAR
            | codec_ids::CODEC_ID_PCM_F32BE
            | codec_ids::CODEC_ID_PCM_F32BE_PLANAR
            | codec_ids::CODEC_ID_PCM_F64LE
            | codec_ids::CODEC_ID_PCM_F64LE_PLANAR
            | codec_ids::CODEC_ID_PCM_F64BE
            | codec_ids::CODEC_ID_PCM_F64BE_PLANAR
    )
}

fn map_symphonia_err(path: &Path, err: SymphoniaError) -> EngineError {
    match err {
        SymphoniaError::IoError(source) => EngineError::Io {
            path: Some(path.to_path_buf()),
            source,
        },
        SymphoniaError::Unsupported(msg) => EngineError::UnsupportedCodec {
            codec: msg.to_owned(),
        },
        other => EngineError::Decode {
            path: Some(path.to_path_buf()),
            message: other.to_string(),
        },
    }
}
