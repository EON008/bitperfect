//! `.dsf` and `.dff` (DSDIFF) lossless DSD decoder and DoP v1.1 (`0x05`/`0xFA`) framer.
//!
//! Preserves every 1-bit DSD sample bit-for-bit across DSF LSB->MSB bit reversal,
//! DFF MSB-first byte interleaving, DoP v1.1 alternating marker bytes (`0x05`/`0xFA`),
//! and native ASIO raw DSD byte streams (`SampleFormat::DsdRaw`).

use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::core::{
    EngineError, SampleFormat, StreamSpec, TrackRef, TransportMode, default_channel_mask,
};
use crate::decoder::prefetch::{ResolvedMediaBytes, SharedBytes};
use crate::decoder::reader::DecodedChunk;

const DSF_SILENCE_BYTE: u8 = 0x69;
const DOP_MARKER_EVEN: u8 = 0x05;
const DOP_MARKER_ODD: u8 = 0xFA;

enum MediaCursor {
    Memory(Cursor<SharedBytes>),
    File(BufReader<File>),
}

impl Read for MediaCursor {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Memory(c) => c.read(buf),
            Self::File(f) => f.read(buf),
        }
    }
}

impl Seek for MediaCursor {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        match self {
            Self::Memory(c) => c.seek(pos),
            Self::File(f) => f.seek(pos),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum DsdContainerLayout {
    Dsf {
        data_offset: u64,
        data_byte_len: u64,
        block_size_per_ch: usize,
        lsb_first: bool,
    },
    Dff {
        data_offset: u64,
        data_byte_len: u64,
    },
}

/// Decodes `.dsf` / `.dff` files cleanly into DoP v1.1 24-bit words or raw ASIO DSD bytes.
pub struct DsdTrackReader {
    path: PathBuf,
    cursor: MediaCursor,
    layout: DsdContainerLayout,
    source_spec: StreamSpec,
    source_codec: String,
    transport_mode: TransportMode,
    total_dop_frames: u64,
    track_start_frame: u64,
    track_end_frame: Option<u64>,
    next_emit_frame: u64,
    eof_reached: bool,
    /// Preallocated scratch buffer for zero-alloc chunk reads in the decode loop.
    scratch: Vec<u8>,
    /// Cached planar block for sequential DSF reads (all channels for `cached_block_idx`).
    cached_dsf_block_idx: Option<u64>,
    dsf_block_cache: Vec<u8>,
}

impl DsdTrackReader {
    /// Returns `true` if `path` has a `.dsf` or `.dff` extension (case-insensitive).
    #[must_use]
    pub fn is_dsd_path(path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dsf") || ext.eq_ignore_ascii_case("dff"))
    }

    /// Open and parse a `.dsf` or `.dff` stream from preloaded RAM or buffered disk storage.
    pub fn open(track: &TrackRef, media: ResolvedMediaBytes) -> Result<Self, EngineError> {
        let transport_mode = media.transport_mode();
        let mut cursor = match media {
            ResolvedMediaBytes::RamPreloaded(shared) => MediaCursor::Memory(Cursor::new(shared)),
            ResolvedMediaBytes::DiskStreaming => {
                let file = File::open(&track.path).map_err(|source| EngineError::Io {
                    path: Some(track.path.clone()),
                    source,
                })?;
                MediaCursor::File(BufReader::with_capacity(256 * 1024, file))
            }
        };

        let mut magic = [0u8; 4];
        cursor
            .read_exact(&mut magic)
            .map_err(|source| EngineError::Io {
                path: Some(track.path.clone()),
                source,
            })?;
        cursor
            .seek(SeekFrom::Start(0))
            .map_err(|source| EngineError::Io {
                path: Some(track.path.clone()),
                source,
            })?;

        let (layout, dsd_rate_hz, channels, total_dop_frames, source_codec) = match &magic {
            b"DSD " => parse_dsf_header(&track.path, &mut cursor)?,
            b"FRM8" => parse_dff_header(&track.path, &mut cursor)?,
            _ => {
                return Err(EngineError::UnsupportedCodec {
                    codec: "Not a valid DSF or DFF DSD file".to_owned(),
                });
            }
        };

        if dsd_rate_hz % 16 != 0 || dsd_rate_hz < 1_411_200 {
            return Err(EngineError::Decode {
                path: Some(track.path.clone()),
                message: format!(
                    "Unsupported DSD rate {dsd_rate_hz} Hz (expected multiple of 16 >= DSD64)"
                ),
            });
        }
        let dop_sample_rate = dsd_rate_hz / 16;
        let channel_mask = default_channel_mask(channels);
        let source_spec = StreamSpec::with_valid_bits(
            dop_sample_rate,
            SampleFormat::DoP24,
            24,
            channels,
            channel_mask,
        );

        let dsf_block_cache = match layout {
            DsdContainerLayout::Dsf {
                block_size_per_ch, ..
            } => vec![DSF_SILENCE_BYTE; block_size_per_ch * usize::from(channels)],
            DsdContainerLayout::Dff { .. } => Vec::new(),
        };

        let mut reader = Self {
            path: track.path.clone(),
            cursor,
            layout,
            source_spec,
            source_codec,
            transport_mode,
            total_dop_frames,
            track_start_frame: track.start_frame,
            track_end_frame: track.end_frame,
            next_emit_frame: track.start_frame,
            eof_reached: false,
            scratch: vec![0u8; 64 * 1024],
            cached_dsf_block_idx: None,
            dsf_block_cache,
        };

        if track.start_frame > 0 {
            reader.seek_track_relative(0)?;
        }

        Ok(reader)
    }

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
        true
    }

    #[must_use]
    pub const fn transport_mode(&self) -> TransportMode {
        self.transport_mode
    }

    #[must_use]
    pub const fn source_bits_per_sample(&self) -> u16 {
        24
    }

    #[must_use]
    pub const fn total_track_frames(&self) -> u64 {
        let end = match self.track_end_frame {
            Some(e) => e,
            None => self.total_dop_frames,
        };
        end.saturating_sub(self.track_start_frame)
    }

    #[must_use]
    pub const fn remaining_frames(&self) -> u64 {
        let end = match self.track_end_frame {
            Some(e) => e,
            None => self.total_dop_frames,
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
        0
    }

    /// Seek deterministically to `track_relative_frame` (measured in DoP frames).
    pub fn seek_track_relative(&mut self, track_relative_frame: u64) -> Result<(), EngineError> {
        let abs = self
            .track_start_frame
            .saturating_add(track_relative_frame)
            .min(self.total_dop_frames);
        self.next_emit_frame = abs;
        self.eof_reached = abs >= self.effective_end_frame();
        Ok(())
    }

    /// Update CUE track bounds inside the open DSD file cleanly.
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

    #[must_use]
    pub fn is_same_file(&self, other_path: &Path) -> bool {
        self.path == other_path
    }

    const fn effective_end_frame(&self) -> u64 {
        match self.track_end_frame {
            Some(e) if e < self.total_dop_frames => e,
            _ => self.total_dop_frames,
        }
    }

    /// Read up to `max_frames` of DoP v1.1 (or native ASIO raw DSD) into `out_bytes`.
    pub fn read_next_chunk(
        &mut self,
        target_format: SampleFormat,
        _allow_lossy_float_to_int: bool,
        max_frames: usize,
        out_bytes: &mut [u8],
    ) -> Result<DecodedChunk, EngineError> {
        let track_end = self.effective_end_frame();
        if self.eof_reached || self.next_emit_frame >= track_end {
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

        let channels = usize::from(self.source_spec.channels);
        let bytes_per_sample = match target_format {
            SampleFormat::I24P => 3usize,
            SampleFormat::I24In32 | SampleFormat::I32 | SampleFormat::DoP24 => 4usize,
            SampleFormat::DsdRaw => 2usize, // 16 DSD bits = 2 MSB-first bytes per frame/channel
            _ => {
                return Err(EngineError::UnsupportedHardwareFormat {
                    device: "DSD Framer".to_owned(),
                    requested: StreamSpec::with_valid_bits(
                        self.source_spec.sample_rate,
                        target_format,
                        24,
                        self.source_spec.channels,
                        self.source_spec.channel_mask,
                    ),
                });
            }
        };

        let frame_bytes_out = channels * bytes_per_sample;
        let cap_frames = out_bytes.len() / frame_bytes_out.max(1);
        let avail_frames = usize::try_from(track_end - self.next_emit_frame).unwrap_or(usize::MAX);
        let chunk_frames = max_frames.min(cap_frames).min(avail_frames);

        if chunk_frames == 0 {
            self.eof_reached = avail_frames == 0;
            return Ok(DecodedChunk {
                track_start_frame: self.next_emit_frame.saturating_sub(self.track_start_frame),
                frames_written: 0,
                bytes_written: 0,
                peak_l_bits: 0,
                peak_r_bits: 0,
                reached_track_end: self.eof_reached,
            });
        }

        let chunk_start_abs = self.next_emit_frame;
        let chunk_start_track_rel = chunk_start_abs.saturating_sub(self.track_start_frame);

        let mut peak_l = 0.0f32;
        let mut peak_r = 0.0f32;

        match self.layout {
            DsdContainerLayout::Dsf {
                data_offset,
                data_byte_len,
                block_size_per_ch,
                lsb_first,
            } => {
                let mut write_pos = 0usize;
                for f_off in 0..chunk_frames {
                    let abs_dop = chunk_start_abs + f_off as u64;
                    let byte_idx = abs_dop * 2;
                    let block_idx = byte_idx / block_size_per_ch as u64;
                    let in_block = (byte_idx % block_size_per_ch as u64) as usize;

                    if self.cached_dsf_block_idx != Some(block_idx) {
                        load_dsf_block(
                            &mut self.cursor,
                            &self.path,
                            data_offset,
                            data_byte_len,
                            block_size_per_ch,
                            channels,
                            block_idx,
                            &mut self.dsf_block_cache,
                        )?;
                        self.cached_dsf_block_idx = Some(block_idx);
                    }

                    let marker = dop_marker(abs_dop);
                    for ch in 0..channels {
                        let b0_raw = self.dsf_block_cache[ch * block_size_per_ch + in_block];
                        let b1_raw = if in_block + 1 < block_size_per_ch {
                            self.dsf_block_cache[ch * block_size_per_ch + in_block + 1]
                        } else {
                            // Rare odd-block-size boundary: step into next block on demand.
                            self.read_dsf_single_byte(block_idx + 1, ch, 0)?
                        };
                        let msb_byte = if lsb_first {
                            b0_raw.reverse_bits()
                        } else {
                            b0_raw
                        };
                        let lsb_byte = if lsb_first {
                            b1_raw.reverse_bits()
                        } else {
                            b1_raw
                        };

                        update_dsd_peak(ch, msb_byte, lsb_byte, &mut peak_l, &mut peak_r);
                        write_pos += pack_dop_or_raw_sample(
                            target_format,
                            msb_byte,
                            lsb_byte,
                            marker,
                            &mut out_bytes[write_pos..write_pos + bytes_per_sample],
                        );
                    }
                }
                self.next_emit_frame += chunk_frames as u64;
                let reached_end = self.next_emit_frame >= track_end;
                self.eof_reached = reached_end;

                Ok(DecodedChunk {
                    track_start_frame: chunk_start_track_rel,
                    frames_written: chunk_frames,
                    bytes_written: write_pos,
                    peak_l_bits: peak_l.to_bits(),
                    peak_r_bits: peak_r.to_bits(),
                    reached_track_end: reached_end,
                })
            }
            DsdContainerLayout::Dff {
                data_offset,
                data_byte_len,
            } => {
                let bytes_needed = chunk_frames * channels * 2;
                if self.scratch.len() < bytes_needed {
                    self.scratch.resize(bytes_needed, DSF_SILENCE_BYTE);
                }
                let file_byte_off = chunk_start_abs * (channels as u64 * 2);
                let avail_file_bytes = data_byte_len.saturating_sub(file_byte_off);
                let to_read =
                    bytes_needed.min(usize::try_from(avail_file_bytes).unwrap_or(usize::MAX));

                self.cursor
                    .seek(SeekFrom::Start(data_offset + file_byte_off))
                    .map_err(|source| EngineError::Io {
                        path: Some(self.path.clone()),
                        source,
                    })?;
                if to_read > 0 {
                    self.cursor
                        .read_exact(&mut self.scratch[..to_read])
                        .map_err(|source| EngineError::Io {
                            path: Some(self.path.clone()),
                            source,
                        })?;
                }
                if to_read < bytes_needed {
                    self.scratch[to_read..bytes_needed].fill(DSF_SILENCE_BYTE);
                }

                // DFF stores [ch0_b0, ch1_b0, ..., ch0_b1, ch1_b1, ...] MSB-first.
                let mut write_pos = 0usize;
                for f_off in 0..chunk_frames {
                    let abs_dop = chunk_start_abs + f_off as u64;
                    let marker = dop_marker(abs_dop);
                    let pair_base = f_off * channels * 2;
                    for ch in 0..channels {
                        let msb_byte = self.scratch[pair_base + ch];
                        let lsb_byte = self.scratch[pair_base + channels + ch];
                        update_dsd_peak(ch, msb_byte, lsb_byte, &mut peak_l, &mut peak_r);
                        write_pos += pack_dop_or_raw_sample(
                            target_format,
                            msb_byte,
                            lsb_byte,
                            marker,
                            &mut out_bytes[write_pos..write_pos + bytes_per_sample],
                        );
                    }
                }

                self.next_emit_frame += chunk_frames as u64;
                let reached_end = self.next_emit_frame >= track_end;
                self.eof_reached = reached_end;

                Ok(DecodedChunk {
                    track_start_frame: chunk_start_track_rel,
                    frames_written: chunk_frames,
                    bytes_written: write_pos,
                    peak_l_bits: peak_l.to_bits(),
                    peak_r_bits: peak_r.to_bits(),
                    reached_track_end: reached_end,
                })
            }
        }
    }

    fn read_dsf_single_byte(
        &mut self,
        block_idx: u64,
        ch: usize,
        offset_in_block: usize,
    ) -> Result<u8, EngineError> {
        let DsdContainerLayout::Dsf {
            data_offset,
            block_size_per_ch,
            ..
        } = self.layout
        else {
            return Ok(DSF_SILENCE_BYTE);
        };
        let channels = usize::from(self.source_spec.channels);
        let pos = data_offset
            + block_idx * (channels as u64 * block_size_per_ch as u64)
            + (ch * block_size_per_ch + offset_in_block) as u64;
        let mut b = [DSF_SILENCE_BYTE; 1];
        if self.cursor.seek(SeekFrom::Start(pos)).is_ok() && self.cursor.read_exact(&mut b).is_ok()
        {
            Ok(b[0])
        } else {
            Ok(DSF_SILENCE_BYTE)
        }
    }
}

#[inline]
const fn dop_marker(abs_dop_frame: u64) -> u8 {
    if (abs_dop_frame & 1) == 0 {
        DOP_MARKER_EVEN
    } else {
        DOP_MARKER_ODD
    }
}

#[inline]
fn pack_dop_or_raw_sample(
    target_format: SampleFormat,
    msb_byte: u8,
    lsb_byte: u8,
    marker: u8,
    dst: &mut [u8],
) -> usize {
    match target_format {
        SampleFormat::I24P => {
            dst[0] = lsb_byte;
            dst[1] = msb_byte;
            dst[2] = marker;
            3
        }
        SampleFormat::I24In32 | SampleFormat::I32 | SampleFormat::DoP24 => {
            dst[0] = 0x00;
            dst[1] = lsb_byte;
            dst[2] = msb_byte;
            dst[3] = marker;
            4
        }
        SampleFormat::DsdRaw => {
            dst[0] = msb_byte;
            dst[1] = lsb_byte;
            2
        }
        _ => 0,
    }
}

#[inline]
fn update_dsd_peak(ch: usize, b0: u8, b1: u8, peak_l: &mut f32, peak_r: &mut f32) {
    // 50/50 1-bit density is silence (~0.0); extreme all-1s or all-0s approaches ~1.0 modulation.
    let ones = b0.count_ones() + b1.count_ones();
    let deviation = (ones as f32 - 8.0).abs() / 8.0;
    let level = deviation.clamp(0.0, 1.0);
    if ch == 0 {
        *peak_l = (*peak_l).max(level);
    } else if ch == 1 {
        *peak_r = (*peak_r).max(level);
    }
}

#[allow(clippy::too_many_arguments)]
fn load_dsf_block(
    cursor: &mut MediaCursor,
    path: &Path,
    data_offset: u64,
    data_byte_len: u64,
    block_size_per_ch: usize,
    channels: usize,
    block_idx: u64,
    cache: &mut [u8],
) -> Result<(), EngineError> {
    let full_block_bytes = channels * block_size_per_ch;
    let rel_off = block_idx * full_block_bytes as u64;
    let avail = data_byte_len.saturating_sub(rel_off);
    let to_read = full_block_bytes.min(usize::try_from(avail).unwrap_or(usize::MAX));

    cursor
        .seek(SeekFrom::Start(data_offset + rel_off))
        .map_err(|source| EngineError::Io {
            path: Some(path.to_path_buf()),
            source,
        })?;
    if to_read > 0 {
        cursor
            .read_exact(&mut cache[..to_read])
            .map_err(|source| EngineError::Io {
                path: Some(path.to_path_buf()),
                source,
            })?;
    }
    if to_read < full_block_bytes {
        cache[to_read..full_block_bytes].fill(DSF_SILENCE_BYTE);
    }
    Ok(())
}

fn read_u16_be(cursor: &mut MediaCursor, path: &Path) -> Result<u16, EngineError> {
    let mut buf = [0u8; 2];
    cursor
        .read_exact(&mut buf)
        .map_err(|source| EngineError::Io {
            path: Some(path.to_path_buf()),
            source,
        })?;
    Ok(u16::from_be_bytes(buf))
}

fn read_u32_le(cursor: &mut MediaCursor, path: &Path) -> Result<u32, EngineError> {
    let mut buf = [0u8; 4];
    cursor
        .read_exact(&mut buf)
        .map_err(|source| EngineError::Io {
            path: Some(path.to_path_buf()),
            source,
        })?;
    Ok(u32::from_le_bytes(buf))
}

fn read_u32_be(cursor: &mut MediaCursor, path: &Path) -> Result<u32, EngineError> {
    let mut buf = [0u8; 4];
    cursor
        .read_exact(&mut buf)
        .map_err(|source| EngineError::Io {
            path: Some(path.to_path_buf()),
            source,
        })?;
    Ok(u32::from_be_bytes(buf))
}

fn read_u64_le(cursor: &mut MediaCursor, path: &Path) -> Result<u64, EngineError> {
    let mut buf = [0u8; 8];
    cursor
        .read_exact(&mut buf)
        .map_err(|source| EngineError::Io {
            path: Some(path.to_path_buf()),
            source,
        })?;
    Ok(u64::from_le_bytes(buf))
}

fn read_u64_be(cursor: &mut MediaCursor, path: &Path) -> Result<u64, EngineError> {
    let mut buf = [0u8; 8];
    cursor
        .read_exact(&mut buf)
        .map_err(|source| EngineError::Io {
            path: Some(path.to_path_buf()),
            source,
        })?;
    Ok(u64::from_be_bytes(buf))
}

fn dsd_rate_label(dsd_rate_hz: u32) -> String {
    if dsd_rate_hz % 2_822_400 == 0 {
        let factor = dsd_rate_hz / 2_822_400;
        format!("DSD{}", factor * 64)
    } else {
        format!("DSD ({dsd_rate_hz} Hz)")
    }
}

fn parse_dsf_header(
    path: &Path,
    cursor: &mut MediaCursor,
) -> Result<(DsdContainerLayout, u32, u16, u64, String), EngineError> {
    let mut id = [0u8; 4];
    cursor
        .read_exact(&mut id)
        .map_err(|source| EngineError::Io {
            path: Some(path.to_path_buf()),
            source,
        })?;
    if &id != b"DSD " {
        return Err(EngineError::Decode {
            path: Some(path.to_path_buf()),
            message: "Invalid DSF header chunk".to_owned(),
        });
    }
    let dsd_chunk_size = read_u64_le(cursor, path)?;
    let _total_file_size = read_u64_le(cursor, path)?;
    let _metadata_ptr = read_u64_le(cursor, path)?;

    if dsd_chunk_size < 28 {
        return Err(EngineError::Decode {
            path: Some(path.to_path_buf()),
            message: "Truncated DSF header chunk".to_owned(),
        });
    }
    cursor
        .seek(SeekFrom::Start(dsd_chunk_size))
        .map_err(|source| EngineError::Io {
            path: Some(path.to_path_buf()),
            source,
        })?;

    cursor
        .read_exact(&mut id)
        .map_err(|source| EngineError::Io {
            path: Some(path.to_path_buf()),
            source,
        })?;
    if &id != b"fmt " {
        return Err(EngineError::Decode {
            path: Some(path.to_path_buf()),
            message: "Missing DSF 'fmt ' chunk".to_owned(),
        });
    }
    let fmt_size = read_u64_le(cursor, path)?;
    if fmt_size < 52 {
        return Err(EngineError::Decode {
            path: Some(path.to_path_buf()),
            message: "Truncated DSF 'fmt ' chunk".to_owned(),
        });
    }

    let format_version = read_u32_le(cursor, path)?;
    let format_id = read_u32_le(cursor, path)?;
    let _channel_type = read_u32_le(cursor, path)?;
    let channel_num = read_u32_le(cursor, path)?;
    let sampling_freq = read_u32_le(cursor, path)?;
    let bits_per_sample = read_u32_le(cursor, path)?;
    let sample_count = read_u64_le(cursor, path)?;
    let block_size_per_ch_u32 = read_u32_le(cursor, path)?;
    let _reserved = read_u32_le(cursor, path)?;

    if format_version != 1 || format_id != 0 {
        return Err(EngineError::UnsupportedCodec {
            codec: format!("DSF version {format_version} / format_id {format_id}"),
        });
    }
    if channel_num == 0 || channel_num > 8 {
        return Err(EngineError::Decode {
            path: Some(path.to_path_buf()),
            message: format!("Unsupported DSF channel count: {channel_num}"),
        });
    }
    let block_size_per_ch = usize::try_from(block_size_per_ch_u32).unwrap_or(0);
    if block_size_per_ch == 0 {
        return Err(EngineError::Decode {
            path: Some(path.to_path_buf()),
            message: "DSF block size per channel cannot be 0".to_owned(),
        });
    }

    let data_chunk_start = dsd_chunk_size + fmt_size;
    cursor
        .seek(SeekFrom::Start(data_chunk_start))
        .map_err(|source| EngineError::Io {
            path: Some(path.to_path_buf()),
            source,
        })?;
    cursor
        .read_exact(&mut id)
        .map_err(|source| EngineError::Io {
            path: Some(path.to_path_buf()),
            source,
        })?;
    if &id != b"data" {
        return Err(EngineError::Decode {
            path: Some(path.to_path_buf()),
            message: "Missing DSF 'data' chunk".to_owned(),
        });
    }
    let data_chunk_size = read_u64_le(cursor, path)?;
    let data_byte_len = data_chunk_size.saturating_sub(12);
    let data_offset = data_chunk_start + 12;

    let total_dop_frames = sample_count / 16;
    let lsb_first = bits_per_sample != 8;
    let channels = u16::try_from(channel_num).unwrap_or(2);
    let label = format!("{} (DSF)", dsd_rate_label(sampling_freq));

    Ok((
        DsdContainerLayout::Dsf {
            data_offset,
            data_byte_len,
            block_size_per_ch,
            lsb_first,
        },
        sampling_freq,
        channels,
        total_dop_frames,
        label,
    ))
}

fn parse_dff_header(
    path: &Path,
    cursor: &mut MediaCursor,
) -> Result<(DsdContainerLayout, u32, u16, u64, String), EngineError> {
    let mut id = [0u8; 4];
    cursor
        .read_exact(&mut id)
        .map_err(|source| EngineError::Io {
            path: Some(path.to_path_buf()),
            source,
        })?;
    if &id != b"FRM8" {
        return Err(EngineError::Decode {
            path: Some(path.to_path_buf()),
            message: "Invalid DSDIFF FRM8 header".to_owned(),
        });
    }
    let frm_data_size = read_u64_be(cursor, path)?;
    let frm_end = 12u64.saturating_add(frm_data_size);
    cursor
        .read_exact(&mut id)
        .map_err(|source| EngineError::Io {
            path: Some(path.to_path_buf()),
            source,
        })?;
    if &id != b"DSD " {
        return Err(EngineError::Decode {
            path: Some(path.to_path_buf()),
            message: "FRM8 container is not a DSDIFF DSD stream".to_owned(),
        });
    }

    let mut pos = 16u64;
    let mut sample_rate: Option<u32> = None;
    let mut channels: Option<u16> = None;
    let mut data_offset: Option<u64> = None;
    let mut data_len: u64 = 0;

    while pos + 12 <= frm_end {
        cursor
            .seek(SeekFrom::Start(pos))
            .map_err(|source| EngineError::Io {
                path: Some(path.to_path_buf()),
                source,
            })?;
        let mut chunk_id = [0u8; 4];
        if cursor.read_exact(&mut chunk_id).is_err() {
            break;
        }
        let chunk_size = read_u64_be(cursor, path)?;
        let payload_start = pos + 12;

        if &chunk_id == b"PROP" && chunk_size >= 4 {
            let mut prop_type = [0u8; 4];
            cursor
                .read_exact(&mut prop_type)
                .map_err(|source| EngineError::Io {
                    path: Some(path.to_path_buf()),
                    source,
                })?;
            if &prop_type == b"SND " {
                let mut sub_pos = payload_start + 4;
                let prop_end = payload_start + chunk_size;
                while sub_pos + 12 <= prop_end {
                    cursor
                        .seek(SeekFrom::Start(sub_pos))
                        .map_err(|source| EngineError::Io {
                            path: Some(path.to_path_buf()),
                            source,
                        })?;
                    let mut sub_id = [0u8; 4];
                    cursor
                        .read_exact(&mut sub_id)
                        .map_err(|source| EngineError::Io {
                            path: Some(path.to_path_buf()),
                            source,
                        })?;
                    let sub_size = read_u64_be(cursor, path)?;
                    match &sub_id {
                        b"FS  " if sub_size >= 4 => {
                            sample_rate = Some(read_u32_be(cursor, path)?);
                        }
                        b"CHNL" if sub_size >= 2 => {
                            channels = Some(read_u16_be(cursor, path)?);
                        }
                        b"CMPR" if sub_size >= 4 => {
                            let mut cmpr = [0u8; 4];
                            cursor
                                .read_exact(&mut cmpr)
                                .map_err(|source| EngineError::Io {
                                    path: Some(path.to_path_buf()),
                                    source,
                                })?;
                            if &cmpr != b"DSD " {
                                return Err(EngineError::UnsupportedCodec {
                                    codec: format!(
                                        "Compressed DSDIFF ({}) is not supported",
                                        String::from_utf8_lossy(&cmpr)
                                    ),
                                });
                            }
                        }
                        _ => {}
                    }
                    let padded = sub_size + (sub_size & 1);
                    sub_pos = sub_pos.saturating_add(12).saturating_add(padded);
                }
            }
        } else if &chunk_id == b"DSD " {
            data_offset = Some(payload_start);
            data_len = chunk_size;
            break;
        }

        let padded = chunk_size + (chunk_size & 1);
        pos = payload_start.saturating_add(padded);
    }

    let sr = sample_rate.ok_or_else(|| EngineError::Decode {
        path: Some(path.to_path_buf()),
        message: "DSDIFF missing FS sample rate".to_owned(),
    })?;
    let ch = channels
        .filter(|&c| c > 0 && c <= 8)
        .ok_or_else(|| EngineError::Decode {
            path: Some(path.to_path_buf()),
            message: "DSDIFF missing valid CHNL channel count".to_owned(),
        })?;
    let d_off = data_offset.ok_or_else(|| EngineError::Decode {
        path: Some(path.to_path_buf()),
        message: "DSDIFF missing DSD audio data chunk".to_owned(),
    })?;

    let bytes_per_dop_frame = u64::from(ch) * 2;
    let total_dop_frames = data_len / bytes_per_dop_frame.max(1);
    let label = format!("{} (DFF)", dsd_rate_label(sr));

    Ok((
        DsdContainerLayout::Dff {
            data_offset: d_off,
            data_byte_len: data_len,
        },
        sr,
        ch,
        total_dop_frames,
        label,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dop_marker_alternates_0x05_and_0xfa_cleanly() {
        assert_eq!(dop_marker(0), 0x05);
        assert_eq!(dop_marker(1), 0xFA);
        assert_eq!(dop_marker(2), 0x05);
        assert_eq!(dop_marker(3), 0xFA);
    }
}
