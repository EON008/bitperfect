export type SampleFormat =
  | 'I16'
  | 'I24P'
  | 'I24In32'
  | 'I32'
  | 'F32'
  | 'DoP24'
  | 'DsdRaw';

export interface StreamSpec {
  sample_rate: number;
  sample_format: SampleFormat;
  valid_bits_per_sample: number;
  channels: number;
  channel_mask: number;
}

export type TransportMode = 'DiskStreaming' | 'CompressedRamPreload';

export type FormatAdaptation =
  | 'Direct'
  | { ZeroPadded: { from_bits: number; to_container_bits: number } }
  | 'DoP24'
  | 'LossyToPcm';

export type OutputBackendInfo =
  | 'WasapiExclusiveEvent'
  | 'WasapiExclusivePoll'
  | 'WasapiShared'
  | 'AsioNative'
  | 'MockCapture';

export type VolumeMode = 'LockedUnity' | { HardwareEndpointDb: number };

export type SignalVerdict =
  | 'BitPerfect'
  | 'LosslessZeroPadded'
  | { NonBitPerfect: { reasons: string[] } };

export interface SignalPathReport {
  verdict: SignalVerdict;
  source_codec: string;
  source_lossless: boolean;
  source_spec: StreamSpec;
  output_spec: StreamSpec;
  transport_mode: TransportMode;
  format_adaptation: FormatAdaptation;
  output_backend: OutputBackendInfo;
  volume_mode: VolumeMode;
  device_name: string;
  hardware_buffer_frames: number;
}

export type PlaybackState =
  | 'Stopped'
  | 'Loading'
  | 'Playing'
  | 'PausedLocked'
  | 'PausedReleased'
  | 'Reconfiguring'
  | 'DeviceLost'
  | 'Error';

export type LatencyTier = 'Low' | 'Balanced' | 'Safe';

export type OutputModePreference =
  | 'ExclusiveEvent'
  | 'ExclusivePoll'
  | 'SharedFallback';

export interface OutputPolicy {
  mode: OutputModePreference;
  allow_shared_fallback: boolean;
  allow_hardware_volume: boolean;
  hardware_volume_db: number;
}

export interface AppSettings {
  selected_device_id: string | null;
  output_policy: OutputPolicy;
  latency_tier: LatencyTier;
  clock_lock_silence_ms: number;
  ram_preload_cap_bytes: number;
  pause_release_delay_ms: number | null;
  pure_audio_mode: boolean;
  hardware_volume_db: number;
}

export interface AudioDeviceInfo {
  id: string;
  name: string;
  is_default: boolean;
  supports_exclusive: boolean;
  supports_hardware_volume: boolean;
  max_channels: number;
  supported_sample_rates: number[];
  supported_formats: SampleFormat[];
}

export interface UiError {
  code: string;
  message: string;
  hint: string | null;
}

export interface PlaybackSnapshot {
  state: PlaybackState;
  active_track_id: number | null;
  queue_index: number | null;
  queue_len: number;
  position_frames: number;
  total_frames: number;
  xrun_count: number;
  peak_l: number;
  peak_r: number;
  signal_path: SignalPathReport | null;
  last_error: UiError | null;
}

export interface QueueItemView {
  uid: number;
  db_track_id: number | null;
  title: string;
  artist: string | null;
  album: string | null;
  file_path: string;
  duration_ms: number;
  sample_rate: number;
  bit_depth: number;
  channels: number;
  codec: string;
  cover_hash: string | null;
  start_frame: number;
  end_frame: number | null;
  sample_format: SampleFormat | null;
}

export interface QueueSnapshot {
  items: QueueItemView[];
  current_index: number | null;
  shuffle_enabled: boolean;
}

export interface LibraryRootRow {
  id: number;
  path: string;
  last_scan_at: number | null;
  enabled: boolean;
}

export interface AlbumSummary {
  id: number;
  title: string;
  album_artist: string | null;
  release_year: number | null;
  cover_hash: string | null;
  track_count: number;
  total_duration_ms: number;
}

export interface ArtistSummary {
  id: number;
  name: string;
  album_count: number;
  track_count: number;
}

export interface TrackRow {
  id: number;
  root_id: number | null;
  file_path: string;
  album_id: number | null;
  album_title: string | null;
  artist_id: number | null;
  artist_name: string | null;
  album_artist: string | null;
  title: string;
  track_number: number | null;
  disc_number: number | null;
  duration_ms: number;
  sample_rate: number;
  bit_depth: number;
  channels: number;
  codec: string;
  sample_format: string;
  cue_sheet_id: number | null;
  start_frame: number;
  end_frame: number | null;
  cover_hash: string | null;
  last_modified_ns: number;
  file_size: number;
}

export interface FolderEntry {
  name: string;
  path: string;
  track_count: number;
}

export interface FolderListing {
  current_path: string | null;
  folders: FolderEntry[];
  tracks: TrackRow[];
}

export interface PlaylistSummary {
  id: number;
  name: string;
  track_count: number;
  total_duration_ms: number;
}

export interface PlaylistTrackRow {
  position: number;
  track: TrackRow;
}

export interface ScanErrorRow {
  id: number;
  file_path: string;
  error_message: string;
  occurred_at: number;
}

export interface ScanProgress {
  roots_total: number;
  files_discovered: number;
  files_scanned: number;
  files_updated: number;
  files_skipped: number;
  errors_count: number;
  in_progress: boolean;
  current_path: string | null;
}

export interface LibrarySnapshot {
  roots: LibraryRootRow[];
  total_tracks: number;
  total_albums: number;
  total_artists: number;
  scan_progress: ScanProgress;
}

