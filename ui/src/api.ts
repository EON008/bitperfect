import { Channel, invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type {
  AlbumSummary,
  AppSettings,
  ArtistSummary,
  AudioDeviceInfo,
  FolderListing,
  LibraryRootRow,
  LibrarySnapshot,
  PlaybackSnapshot,
  PlaylistSummary,
  PlaylistTrackRow,
  QueueSnapshot,
  ScanErrorRow,
  ScanProgress,
  TrackRow,
} from './types';

export function artUrl(hash: string | null | undefined): string | null {
  if (!hash) return null;
  return `http://art.localhost/${hash}`;
}

export const api = {
  subscribeTelemetry(onSnapshot: (snap: PlaybackSnapshot) => void): Promise<PlaybackSnapshot> {
    const channel = new Channel<PlaybackSnapshot>();
    channel.onmessage = onSnapshot;
    return invoke<PlaybackSnapshot>('subscribe_telemetry', { channel });
  },

  getSnapshot: () => invoke<PlaybackSnapshot>('get_snapshot'),
  playQueueTracks: (trackIds: number[], startIndex: number) =>
    invoke<QueueSnapshot>('play_queue_tracks', { trackIds, startIndex }),
  shufflePlayTracks: (trackIds: number[]) =>
    invoke<QueueSnapshot>('shuffle_play_tracks', { trackIds }),
  setShuffle: (enabled: boolean) =>
    invoke<QueueSnapshot>('set_shuffle', { enabled }),
  playFilePaths: (paths: string[]) => invoke<QueueSnapshot>('play_file_paths', { paths }),
  togglePlayPause: () => invoke<void>('toggle_play_pause'),
  pausePlayback: (releaseImmediately: boolean) =>
    invoke<void>('pause_playback', { releaseImmediately }),
  stopPlayback: () => invoke<void>('stop_playback'),
  seekSeconds: (seconds: number) => invoke<void>('seek_seconds', { seconds }),
  nextTrack: () => invoke<void>('next_track'),
  prevTrack: () => invoke<void>('prev_track'),
  getQueue: () => invoke<QueueSnapshot>('get_queue'),
  playQueueIndex: (index: number) => invoke<QueueSnapshot>('play_queue_index', { index }),
  removeQueueIndex: (index: number) => invoke<QueueSnapshot>('remove_queue_index', { index }),
  clearQueue: () => invoke<QueueSnapshot>('clear_queue'),

  listAudioDevices: () => invoke<AudioDeviceInfo[]>('list_audio_devices'),
  setAudioDevice: (deviceId: string | null) =>
    invoke<AppSettings>('set_audio_device', { deviceId }),
  setHardwareVolumeDb: (db: number) => invoke<AppSettings>('set_hardware_volume_db', { db }),
  getSettings: () => invoke<AppSettings>('get_settings'),
  updateSettings: (newSettings: AppSettings) =>
    invoke<AppSettings>('update_settings', { newSettings }),

  getLibrarySnapshot: () => invoke<LibrarySnapshot>('get_library_snapshot'),
  pickAndAddMusicFolder: () => invoke<LibraryRootRow | null>('pick_and_add_music_folder'),
  pickAndPlayFiles: () => invoke<QueueSnapshot | null>('pick_and_play_files'),
  removeLibraryRoot: (rootId: number) => invoke<void>('remove_library_root', { rootId }),
  triggerLibraryScan: (force: boolean) => invoke<void>('trigger_library_scan', { force }),

  listAlbums: (artistId: number | null = null) =>
    invoke<AlbumSummary[]>('list_albums', { artistId }),
  listArtists: () => invoke<ArtistSummary[]>('list_artists'),
  listAlbumTracks: (albumId: number) => invoke<TrackRow[]>('list_album_tracks', { albumId }),
  listArtistTracks: (artistId: number) => invoke<TrackRow[]>('list_artist_tracks', { artistId }),
  listAllTracks: (limit = 500, offset = 0) =>
    invoke<TrackRow[]>('list_all_tracks', { limit, offset }),
  listFolder: (folderPath: string | null = null) =>
    invoke<FolderListing>('list_folder', { folderPath }),
  searchLibrary: (query: string, limit = 150) =>
    invoke<TrackRow[]>('search_library', { query, limit }),
  listScanErrors: () => invoke<ScanErrorRow[]>('list_scan_errors'),
  clearScanErrors: () => invoke<void>('clear_scan_errors'),

  listPlaylists: () => invoke<PlaylistSummary[]>('list_playlists'),
  createPlaylist: (name: string) => invoke<PlaylistSummary>('create_playlist', { name }),
  renamePlaylist: (playlistId: number, newName: string) =>
    invoke<void>('rename_playlist', { playlistId, newName }),
  deletePlaylist: (playlistId: number) => invoke<void>('delete_playlist', { playlistId }),
  getPlaylistTracks: (playlistId: number) =>
    invoke<PlaylistTrackRow[]>('get_playlist_tracks', { playlistId }),
  addTracksToPlaylist: (playlistId: number, trackIds: number[]) =>
    invoke<void>('add_tracks_to_playlist', { playlistId, trackIds }),
  removePlaylistItem: (playlistId: number, position: number) =>
    invoke<void>('remove_playlist_item', { playlistId, position }),
  reorderPlaylist: (playlistId: number, orderedTrackIds: number[]) =>
    invoke<void>('reorder_playlist', { playlistId, orderedTrackIds }),

  enterPureAudioTray: () => invoke<void>('enter_pure_audio_tray'),
  setWindowVisibility: (visible: boolean) => invoke<void>('set_window_visibility', { visible }),

  onQueueUpdated: (cb: (snap: QueueSnapshot) => void): Promise<UnlistenFn> =>
    listen<QueueSnapshot>('bp://queue-updated', (e) => cb(e.payload)),
  onLibraryUpdated: (cb: () => void): Promise<UnlistenFn> =>
    listen('bp://library-updated', () => cb()),
  onScanProgress: (cb: (prog: ScanProgress) => void): Promise<UnlistenFn> =>
    listen<ScanProgress>('bp://scan-progress', (e) => cb(e.payload)),
  onDevicesChanged: (cb: () => void): Promise<UnlistenFn> =>
    listen('bp://devices-changed', () => cb()),
};

