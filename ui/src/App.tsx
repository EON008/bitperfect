import { Show, createEffect, createMemo, createSignal, onCleanup, onMount } from 'solid-js';
import { api, artUrl } from './api';
import {
  AlbumsNavIcon,
  ArrowLeftIcon,
  ArtistsNavIcon,
  BrandMarkIcon,
  CloseIcon,
  DiscIcon,
  FileAudioIcon,
  FolderIcon,
  PlayIcon,
  PlaylistNavIcon,
  PlusIcon,
  QueueIcon,
  SearchIcon,
  SettingsGearIcon,
  ShuffleIcon,
  SlidersNavIcon,
  TracksNavIcon,
} from './components/Icons';
import {
  AlbumsGrid,
  ArtistsView,
  FoldersView,
  PlaylistsView,
  QueueView,
  TracksTable,
} from './components/LibraryViews';
import { QueueDrawer } from './components/QueueDrawer';
import { SettingsView } from './components/SettingsView';
import { SignalPathModal } from './components/SignalPathModal';
import { TransportBar } from './components/TransportBar';
import type {
  AlbumSummary,
  AppSettings,
  ArtistSummary,
  AudioDeviceInfo,
  FolderListing,
  LibrarySnapshot,
  PlaybackSnapshot,
  PlaylistSummary,
  PlaylistTrackRow,
  QueueSnapshot,
  ScanErrorRow,
  ScanProgress,
  TrackRow,
  UiError,
} from './types';
import { parseUiError } from './utils/format';

type NavTab =
  | 'albums'
  | 'album-detail'
  | 'artists'
  | 'artist-detail'
  | 'folders'
  | 'tracks'
  | 'playlists'
  | 'queue'
  | 'settings';

const DEFAULT_SETTINGS: AppSettings = {
  selected_device_id: null,
  output_policy: {
    mode: 'ExclusiveEvent',
    allow_shared_fallback: true,
    allow_hardware_volume: false,
    hardware_volume_db: 0,
  },
  latency_tier: 'Balanced',
  clock_lock_silence_ms: 100,
  ram_preload_cap_bytes: 512 * 1024 * 1024,
  pause_release_delay_ms: 10_000,
  pure_audio_mode: false,
  hardware_volume_db: 0,
};

const EMPTY_SNAPSHOT: PlaybackSnapshot = {
  state: 'Stopped',
  active_track_id: null,
  queue_index: null,
  queue_len: 0,
  position_frames: 0,
  total_frames: 0,
  xrun_count: 0,
  peak_l: 0,
  peak_r: 0,
  signal_path: null,
  last_error: null,
};

export default function App() {
  const [tab, setTab] = createSignal<NavTab>('albums');
  const [queueDrawerOpen, setQueueDrawerOpen] = createSignal(
    typeof window !== 'undefined' ? window.innerWidth >= 1040 : true,
  );
  const [snapshot, setSnapshot] = createSignal<PlaybackSnapshot>(EMPTY_SNAPSHOT);
  const [settings, setSettings] = createSignal<AppSettings>(DEFAULT_SETTINGS);
  const [devices, setDevices] = createSignal<AudioDeviceInfo[]>([]);
  const [queue, setQueue] = createSignal<QueueSnapshot>({
    items: [],
    current_index: null,
    shuffle_enabled: false,
  });

  const [libSnapshot, setLibSnapshot] = createSignal<LibrarySnapshot>({
    roots: [],
    total_tracks: 0,
    total_albums: 0,
    total_artists: 0,
    scan_progress: {
      roots_total: 0,
      files_discovered: 0,
      files_scanned: 0,
      files_updated: 0,
      files_skipped: 0,
      errors_count: 0,
      in_progress: false,
      current_path: null,
    },
  });

  const [albums, setAlbums] = createSignal<AlbumSummary[]>([]);
  const [selectedAlbum, setSelectedAlbum] = createSignal<AlbumSummary | null>(null);
  const [albumTracks, setAlbumTracks] = createSignal<TrackRow[]>([]);

  const [artists, setArtists] = createSignal<ArtistSummary[]>([]);
  const [selectedArtist, setSelectedArtist] = createSignal<ArtistSummary | null>(null);
  const [artistAlbums, setArtistAlbums] = createSignal<AlbumSummary[]>([]);
  const [artistTracks, setArtistTracks] = createSignal<TrackRow[]>([]);

  const [folderListing, setFolderListing] = createSignal<FolderListing>({
    current_path: null,
    folders: [],
    tracks: [],
  });
  const [allTracks, setAllTracks] = createSignal<TrackRow[]>([]);
  const [playlists, setPlaylists] = createSignal<PlaylistSummary[]>([]);
  const [selectedPlaylist, setSelectedPlaylist] = createSignal<PlaylistSummary | null>(null);
  const [playlistItems, setPlaylistItems] = createSignal<PlaylistTrackRow[]>([]);
  const [scanErrors, setScanErrors] = createSignal<ScanErrorRow[]>([]);

  const [searchQuery, setSearchQuery] = createSignal('');
  const [searchResults, setSearchResults] = createSignal<TrackRow[]>([]);
  const [signalModalOpen, setSignalModalOpen] = createSignal(false);
  const [errorBanner, setErrorBanner] = createSignal<UiError | null>(null);

  let contentPaneRef: HTMLElement | undefined;

  const reportError = (err: unknown) => {
    setErrorBanner(parseUiError(err));
  };

  const refreshLibraryData = async () => {
    try {
      const [snap, albs, arts, pls, errs, folders] = await Promise.all([
        api.getLibrarySnapshot(),
        api.listAlbums(null),
        api.listArtists(),
        api.listPlaylists(),
        api.listScanErrors(),
        api.listFolder(folderListing().current_path),
      ]);
      setLibSnapshot(snap);
      setAlbums(albs);
      setArtists(arts);
      setPlaylists(pls);
      setScanErrors(errs);
      setFolderListing(folders);
      if (tab() === 'tracks') {
        setAllTracks(await api.listAllTracks(500, 0));
      }
      const curPl = selectedPlaylist();
      if (curPl) {
        setPlaylistItems(await api.getPlaylistTracks(curPl.id));
      }
    } catch (e) {
      reportError(e);
    }
  };

  const refreshDevices = async () => {
    try {
      setDevices(await api.listAudioDevices());
    } catch (e) {
      reportError(e);
    }
  };

  onMount(async () => {
    try {
      const initialSnap = await api.subscribeTelemetry((snap) => setSnapshot(snap));
      setSnapshot(initialSnap);
      const [cfg, q] = await Promise.all([api.getSettings(), api.getQueue()]);
      setSettings(cfg);
      setQueue(q);
      await Promise.all([refreshDevices(), refreshLibraryData()]);
    } catch (e) {
      reportError(e);
    }

    const onVisChange = () => {
      void api.setWindowVisibility(!document.hidden);
    };
    document.addEventListener('visibilitychange', onVisChange);

    const unlistenFns = await Promise.all([
      api.onQueueUpdated((q) => setQueue(q)),
      api.onLibraryUpdated(() => void refreshLibraryData()),
      api.onScanProgress((prog: ScanProgress) => {
        setLibSnapshot((prev) => ({ ...prev, scan_progress: prog }));
        if (!prog.in_progress) {
          void refreshLibraryData();
        }
      }),
      api.onDevicesChanged(() => void refreshDevices()),
    ]);

    onCleanup(() => {
      document.removeEventListener('visibilitychange', onVisChange);
      for (const fn of unlistenFns) fn();
    });
  });

  // Sync queue highlight when engine automatically advances tracks gaplessly.
  createEffect(() => {
    const engineIdx = snapshot().queue_index;
    const activeUid = snapshot().active_track_id;
    setQueue((prev) => {
      if (activeUid === null) return prev;
      const foundIdx = prev.items.findIndex((it) => it.uid === activeUid);
      const targetIdx = foundIdx >= 0 ? foundIdx : engineIdx;
      if (targetIdx === prev.current_index) return prev;
      return { ...prev, current_index: targetIdx };
    });
  });

  // Debounced live FTS5 search.
  let searchTimer: number | undefined;
  const handleSearchInput = (value: string) => {
    setSearchQuery(value);
    window.clearTimeout(searchTimer);
    const trimmed = value.trim();
    if (!trimmed) {
      setSearchResults([]);
      return;
    }
    searchTimer = window.setTimeout(async () => {
      try {
        setSearchResults(await api.searchLibrary(trimmed, 200));
      } catch (e) {
        reportError(e);
      }
    }, 120);
  };

  const activeItem = createMemo(() => {
    const snap = snapshot();
    const q = queue();
    if (snap.active_track_id !== null) {
      const byUid = q.items.find((it) => it.uid === snap.active_track_id);
      if (byUid) return byUid;
    }
    if (snap.queue_index !== null && snap.queue_index < q.items.length) {
      return q.items[snap.queue_index];
    }
    return undefined;
  });

  const displayedError = createMemo(() => errorBanner() ?? snapshot().last_error);

  const isFormatError = (err: UiError) =>
    err.code === 'UNSUPPORTED_FORMAT' ||
    err.code === 'EXCLUSIVE_NOT_ALLOWED' ||
    err.code === 'INVALID_PERIOD';

  const alternateExclusiveDevice = createMemo(() =>
    devices().find(
      (d) =>
        d.supports_exclusive &&
        d.id !== settings().selected_device_id &&
        !(settings().selected_device_id === null && d.is_default),
    ),
  );

  const enableSharedFallbackAndPlay = async () => {
    const cur = settings();
    const next: AppSettings = {
      ...cur,
      output_policy: {
        ...cur.output_policy,
        mode: 'ExclusiveEvent',
        allow_shared_fallback: true,
      },
    };
    setErrorBanner(null);
    await handleSaveSettings(next);
  };

  const switchToDeviceAndPlay = async (deviceId: string | null) => {
    setErrorBanner(null);
    try {
      setSettings(await api.setAudioDevice(deviceId));
    } catch (e) {
      reportError(e);
    }
  };

  const playTracksSlice = async (tracks: TrackRow[], startIndex: number) => {
    try {
      const ids = tracks.map((t) => t.id);
      const q = await api.playQueueTracks(ids, startIndex);
      setQueue(q);
    } catch (e) {
      reportError(e);
    }
  };

  const shuffleTracksSlice = async (tracks: TrackRow[]) => {
    try {
      const ids = tracks.map((t) => t.id);
      const q = await api.shufflePlayTracks(ids);
      setQueue(q);
    } catch (e) {
      reportError(e);
    }
  };

  const resetContentScroll = () => {
    if (contentPaneRef) contentPaneRef.scrollTop = 0;
    queueMicrotask(() => {
      if (contentPaneRef) contentPaneRef.scrollTop = 0;
    });
  };

  const openAlbum = async (album: AlbumSummary) => {
    try {
      setSelectedAlbum(album);
      setAlbumTracks(await api.listAlbumTracks(album.id));
      setTab('album-detail');
      resetContentScroll();
    } catch (e) {
      reportError(e);
    }
  };

  const openArtist = async (artist: ArtistSummary) => {
    try {
      setSelectedArtist(artist);
      const [albs, trs] = await Promise.all([
        api.listAlbums(artist.id),
        api.listArtistTracks(artist.id),
      ]);
      setArtistAlbums(albs);
      setArtistTracks(trs);
      setTab('artist-detail');
      resetContentScroll();
    } catch (e) {
      reportError(e);
    }
  };

  const switchTab = async (next: NavTab) => {
    setSearchQuery('');
    setSearchResults([]);
    setTab(next);
    resetContentScroll();
    try {
      if (next === 'tracks' && allTracks().length === 0) {
        setAllTracks(await api.listAllTracks(500, 0));
      } else if (next === 'folders') {
        setFolderListing(await api.listFolder(folderListing().current_path));
      }
    } catch (e) {
      reportError(e);
    }
  };

  const handleAddToPlaylist = async (playlistId: number, trackId: number) => {
    try {
      await api.addTracksToPlaylist(playlistId, [trackId]);
      await refreshLibraryData();
    } catch (e) {
      reportError(e);
    }
  };

  const handleSaveSettings = async (next: AppSettings) => {
    setSettings(next);
    try {
      const saved = await api.updateSettings(next);
      setSettings(saved);
    } catch (e) {
      reportError(e);
    }
  };

  const activeDbTrackId = () => activeItem()?.db_track_id ?? null;

  return (
    <div class="app-shell">
      <header class="top-bar">
        <div class="top-brand">
          <span class="brand-mark">
            <BrandMarkIcon size={20} />
          </span>
          <span class="brand-name">bitperfect</span>
        </div>

        <div class="search-wrap">
          <span class="search-icon">
            <SearchIcon size={14} />
          </span>
          <input
            id="library-search"
            name="library-search"
            type="search"
            class="search-input"
            placeholder="Search"
            value={searchQuery()}
            onInput={(e) => handleSearchInput(e.currentTarget.value)}
          />
        </div>

        <div class="top-actions">
          <Show when={libSnapshot().scan_progress.in_progress}>
            <div class="scan-pill mono">
              Scanning {libSnapshot().scan_progress.files_scanned}/
              {libSnapshot().scan_progress.files_discovered}
            </div>
          </Show>
          <button
            class={`circle-btn ${tab() === 'settings' ? 'active' : ''}`}
            title="Settings"
            onClick={() => void switchTab('settings')}
          >
            <SettingsGearIcon size={16} />
          </button>
        </div>
      </header>

      <div class="main-body">
        <aside class="sidebar">
          <nav class="nav-group" aria-label="Library">
            <div class="nav-heading">Library</div>
            <button
              class={`nav-item ${tab() === 'albums' || tab() === 'album-detail' ? 'active' : ''}`}
              onClick={() => void switchTab('albums')}
            >
              <span class="nav-item-label">
                <AlbumsNavIcon />
                Albums
              </span>
              <span class="nav-badge mono">{libSnapshot().total_albums}</span>
            </button>
            <button
              class={`nav-item ${tab() === 'artists' || tab() === 'artist-detail' ? 'active' : ''}`}
              onClick={() => void switchTab('artists')}
            >
              <span class="nav-item-label">
                <ArtistsNavIcon />
                Artists
              </span>
              <span class="nav-badge mono">{libSnapshot().total_artists}</span>
            </button>
            <button
              class={`nav-item ${tab() === 'tracks' ? 'active' : ''}`}
              onClick={() => void switchTab('tracks')}
            >
              <span class="nav-item-label">
                <TracksNavIcon />
                Tracks
              </span>
              <span class="nav-badge mono">{libSnapshot().total_tracks}</span>
            </button>
            <button
              class={`nav-item ${tab() === 'folders' ? 'active' : ''}`}
              onClick={() => void switchTab('folders')}
            >
              <span class="nav-item-label">
                <FolderIcon size={14} />
                Folders
              </span>
            </button>
            <button
              class={`nav-item ${tab() === 'playlists' ? 'active' : ''}`}
              onClick={() => void switchTab('playlists')}
            >
              <span class="nav-item-label">
                <PlaylistNavIcon />
                Playlists
              </span>
              <span class="nav-badge mono">{playlists().length}</span>
            </button>
          </nav>

          <nav class="nav-group" aria-label="Session">
            <div class="nav-heading">Session</div>
            <button
              class={`nav-item ${tab() === 'queue' ? 'active' : ''}`}
              onClick={() => void switchTab('queue')}
            >
              <span class="nav-item-label">
                <QueueIcon size={14} />
                Queue
              </span>
              <span class="nav-badge mono">{queue().items.length}</span>
            </button>
            <button
              class={`nav-item ${tab() === 'settings' ? 'active' : ''}`}
              onClick={() => void switchTab('settings')}
            >
              <span class="nav-item-label">
                <SlidersNavIcon />
                Settings
              </span>
              <Show when={scanErrors().length > 0}>
                <span class="nav-badge warn mono">{scanErrors().length}</span>
              </Show>
            </button>
          </nav>

          <div class="sidebar-footer">
            <button
              class="btn btn-secondary btn-full"
              title="Open FLAC, WAV, AIFF, ALAC, DSF, DFF, or CUE files"
              onClick={() => void api.pickAndPlayFiles().then((q) => q && setQueue(q)).catch(reportError)}
            >
              <FileAudioIcon size={13} />
              Open files
            </button>
            <button
              class="btn btn-ghost btn-full"
              onClick={() => void api.pickAndAddMusicFolder().then(() => refreshLibraryData()).catch(reportError)}
            >
              <PlusIcon size={13} />
              Add folder
            </button>
          </div>
        </aside>

        <main class="content-pane" ref={contentPaneRef}>
          <Show when={displayedError()}>
            {(err) => (
              <div class="toast-error">
                <div class="toast-body">
                  <span class="toast-code mono">{err().code}</span>
                  {err().message}
                  <Show when={err().hint}>
                    {(h) => <div class="toast-hint">{h()}</div>}
                  </Show>
                  <Show
                    when={
                      isFormatError(err()) &&
                      !settings().output_policy.allow_shared_fallback
                    }
                  >
                    <div class="toast-actions">
                      <button
                        class="btn btn-primary"
                        onClick={() => void enableSharedFallbackAndPlay()}
                      >
                        Play in shared mode
                      </button>
                      <Show when={alternateExclusiveDevice()}>
                        {(alt) => (
                          <button
                            class="btn btn-secondary"
                            onClick={() => void switchToDeviceAndPlay(alt().id)}
                          >
                            Switch to {alt().name}
                          </button>
                        )}
                      </Show>
                    </div>
                  </Show>
                </div>
                <button class="icon-btn" title="Dismiss" onClick={() => setErrorBanner(null)}>
                  <CloseIcon size={13} />
                </button>
              </div>
            )}
          </Show>

          <Show
            when={!searchQuery().trim()}
            fallback={
              <div>
                <div class="view-header">
                  <h2>
                    Search results{' '}
                    <span class="heading-count mono">{searchResults().length}</span>
                  </h2>
                </div>
                <TracksTable
                  tracks={searchResults()}
                  playlists={playlists()}
                  activeDbTrackId={activeDbTrackId()}
                  onPlayIndex={(trs, i) => void playTracksSlice(trs, i)}
                  onAddToPlaylist={(plId, tid) => void handleAddToPlaylist(plId, tid)}
                />
              </div>
            }
          >
            <Show when={tab() === 'albums'}>
              <AlbumsGrid albums={albums()} onSelectAlbum={(al) => void openAlbum(al)} />
            </Show>

            <Show when={tab() === 'album-detail' && selectedAlbum()}>
              {(album) => (
                <div class="detail-view">
                  <div class="detail-hero">
                    <button class="btn btn-ghost detail-back" onClick={() => void switchTab('albums')}>
                      <ArrowLeftIcon size={13} />
                      Albums
                    </button>
                    <div class="detail-meta-row">
                      <div class="detail-art">
                        <Show
                          when={artUrl(album().cover_hash)}
                          fallback={
                            <div class="album-art-fallback">
                              <DiscIcon size={36} />
                            </div>
                          }
                        >
                          {(src) => <img src={src()} alt={album().title} />}
                        </Show>
                      </div>
                      <div class="detail-info">
                        <h2>{album().title}</h2>
                        <p class="detail-sub">
                          {[
                            album().album_artist ?? 'Unknown artist',
                            album().release_year ? String(album().release_year) : null,
                            `${albumTracks().length} ${albumTracks().length === 1 ? 'track' : 'tracks'}`,
                          ]
                            .filter(Boolean)
                            .join(', ')}
                        </p>
                        <div class="btn-group">
                          <button
                            class="btn btn-primary"
                            disabled={albumTracks().length === 0}
                            onClick={() => void playTracksSlice(albumTracks(), 0)}
                          >
                            <PlayIcon size={11} />
                            Play album
                          </button>
                          <button
                            class="btn btn-secondary"
                            disabled={albumTracks().length === 0}
                            onClick={() => void shuffleTracksSlice(albumTracks())}
                          >
                            <ShuffleIcon size={13} />
                            Shuffle
                          </button>
                        </div>
                      </div>
                    </div>
                  </div>
                  <TracksTable
                    tracks={albumTracks()}
                    playlists={playlists()}
                    activeDbTrackId={activeDbTrackId()}
                    onPlayIndex={(trs, i) => void playTracksSlice(trs, i)}
                    onAddToPlaylist={(plId, tid) => void handleAddToPlaylist(plId, tid)}
                  />
                </div>
              )}
            </Show>

            <Show when={tab() === 'artists'}>
              <ArtistsView artists={artists()} onSelectArtist={(a) => void openArtist(a)} />
            </Show>

            <Show when={tab() === 'artist-detail' && selectedArtist()}>
              {(artist) => (
                <div class="detail-view">
                  <div class="view-header">
                    <div>
                      <button class="btn btn-ghost detail-back" onClick={() => void switchTab('artists')}>
                        <ArrowLeftIcon size={13} />
                        Artists
                      </button>
                      <h2>{artist().name}</h2>
                    </div>
                    <div class="btn-group">
                      <button
                        class="btn btn-primary"
                        disabled={artistTracks().length === 0}
                        onClick={() => void playTracksSlice(artistTracks(), 0)}
                      >
                        <PlayIcon size={11} />
                        Play all
                      </button>
                      <button
                        class="btn btn-secondary"
                        disabled={artistTracks().length === 0}
                        onClick={() => void shuffleTracksSlice(artistTracks())}
                      >
                        <ShuffleIcon size={13} />
                        Shuffle
                      </button>
                    </div>
                  </div>
                  <Show when={artistAlbums().length > 0}>
                    <AlbumsGrid albums={artistAlbums()} onSelectAlbum={(al) => void openAlbum(al)} />
                  </Show>
                  <TracksTable
                    tracks={artistTracks()}
                    playlists={playlists()}
                    activeDbTrackId={activeDbTrackId()}
                    onPlayIndex={(trs, i) => void playTracksSlice(trs, i)}
                    onAddToPlaylist={(plId, tid) => void handleAddToPlaylist(plId, tid)}
                  />
                </div>
              )}
            </Show>

            <Show when={tab() === 'tracks'}>
              <div>
                <div class="view-header">
                  <h2>
                    Tracks{' '}
                    <span class="heading-count mono">{allTracks().length}</span>
                  </h2>
                  <div class="btn-group">
                    <button
                      class="btn btn-primary"
                      disabled={allTracks().length === 0}
                      onClick={() => void playTracksSlice(allTracks(), 0)}
                    >
                      <PlayIcon size={11} />
                      Play all
                    </button>
                    <button
                      class="btn btn-secondary"
                      disabled={allTracks().length === 0}
                      onClick={() => void shuffleTracksSlice(allTracks())}
                    >
                      <ShuffleIcon size={13} />
                      Shuffle
                    </button>
                  </div>
                </div>
                <TracksTable
                  tracks={allTracks()}
                  playlists={playlists()}
                  activeDbTrackId={activeDbTrackId()}
                  onPlayIndex={(trs, i) => void playTracksSlice(trs, i)}
                  onAddToPlaylist={(plId, tid) => void handleAddToPlaylist(plId, tid)}
                />
              </div>
            </Show>

            <Show when={tab() === 'folders'}>
              <FoldersView
                listing={folderListing()}
                playlists={playlists()}
                activeDbTrackId={activeDbTrackId()}
                onNavigate={(p) =>
                  void api.listFolder(p).then((res) => setFolderListing(res)).catch(reportError)
                }
                onPlayFolderTracks={(trs, i) => void playTracksSlice(trs, i)}
                onAddToPlaylist={(plId, tid) => void handleAddToPlaylist(plId, tid)}
              />
            </Show>

            <Show when={tab() === 'playlists'}>
              <PlaylistsView
                playlists={playlists()}
                selectedPlaylist={selectedPlaylist()}
                items={playlistItems()}
                activeDbTrackId={activeDbTrackId()}
                onSelectPlaylist={(pl) => {
                  setSelectedPlaylist(pl);
                  void api.getPlaylistTracks(pl.id).then(setPlaylistItems).catch(reportError);
                }}
                onCreatePlaylist={(name) =>
                  void api
                    .createPlaylist(name)
                    .then(async (pl) => {
                      setSelectedPlaylist(pl);
                      await refreshLibraryData();
                    })
                    .catch(reportError)
                }
                onDeletePlaylist={(id) =>
                  void api
                    .deletePlaylist(id)
                    .then(async () => {
                      if (selectedPlaylist()?.id === id) {
                        setSelectedPlaylist(null);
                        setPlaylistItems([]);
                      }
                      await refreshLibraryData();
                    })
                    .catch(reportError)
                }
                onPlayItems={(items, idx) =>
                  void playTracksSlice(
                    items.map((it) => it.track),
                    idx,
                  )
                }
                onShuffleItems={(items) =>
                  void shuffleTracksSlice(items.map((it) => it.track))
                }
                onRemoveItem={(plId, pos) =>
                  void api
                    .removePlaylistItem(plId, pos)
                    .then(() => refreshLibraryData())
                    .catch(reportError)
                }
                onMoveItem={(plId, fromIdx, toIdx) => {
                  const current = [...playlistItems()];
                  const [moved] = current.splice(fromIdx, 1);
                  current.splice(toIdx, 0, moved);
                  const orderedIds = current.map((e) => e.track.id);
                  void api
                    .reorderPlaylist(plId, orderedIds)
                    .then(() => refreshLibraryData())
                    .catch(reportError);
                }}
              />
            </Show>

            <Show when={tab() === 'queue'}>
              <QueueView
                queue={queue()}
                onPlayIndex={(idx) =>
                  void api.playQueueIndex(idx).then(setQueue).catch(reportError)
                }
                onRemoveIndex={(idx) =>
                  void api.removeQueueIndex(idx).then(setQueue).catch(reportError)
                }
                onClearQueue={() => void api.clearQueue().then(setQueue).catch(reportError)}
                onOpenFiles={() =>
                  void api.pickAndPlayFiles().then((q) => q && setQueue(q)).catch(reportError)
                }
              />
            </Show>

            <Show when={tab() === 'settings'}>
              <SettingsView
                settings={settings()}
                devices={devices()}
                roots={libSnapshot().roots}
                scanErrors={scanErrors()}
                onRefreshDevices={() => void refreshDevices()}
                onSelectDevice={(id) => void switchToDeviceAndPlay(id)}
                onSaveSettings={(next) => void handleSaveSettings(next)}
                onAddFolder={() =>
                  void api
                    .pickAndAddMusicFolder()
                    .then(() => refreshLibraryData())
                    .catch(reportError)
                }
                onRemoveRoot={(id) =>
                  void api.removeLibraryRoot(id).then(() => refreshLibraryData()).catch(reportError)
                }
                onRescan={(force) =>
                  void api.triggerLibraryScan(force).catch(reportError)
                }
                onClearScanErrors={() =>
                  void api.clearScanErrors().then(() => setScanErrors([])).catch(reportError)
                }
              />
            </Show>
          </Show>
        </main>

        <Show when={queueDrawerOpen()}>
          <QueueDrawer
            queue={queue()}
            isPlaying={snapshot().state === 'Playing'}
            onPlayIndex={(idx) =>
              void api.playQueueIndex(idx).then(setQueue).catch(reportError)
            }
            onRemoveIndex={(idx) =>
              void api.removeQueueIndex(idx).then(setQueue).catch(reportError)
            }
            onClearQueue={() => void api.clearQueue().then(setQueue).catch(reportError)}
            onOpenFiles={() =>
              void api.pickAndPlayFiles().then((q) => q && setQueue(q)).catch(reportError)
            }
            onClose={() => setQueueDrawerOpen(false)}
          />
        </Show>
      </div>

      <TransportBar
        snapshot={snapshot()}
        activeItem={activeItem()}
        devices={devices()}
        selectedDeviceId={settings().selected_device_id}
        hwVolumeAllowed={settings().output_policy.allow_hardware_volume}
        hwVolumeDb={settings().hardware_volume_db}
        queueDrawerOpen={queueDrawerOpen()}
        shuffleEnabled={queue().shuffle_enabled}
        onTogglePlay={() => void api.togglePlayPause().catch(reportError)}
        onStop={() => void api.stopPlayback().catch(reportError)}
        onPrev={() => void api.prevTrack().catch(reportError)}
        onNext={() => void api.nextTrack().catch(reportError)}
        onSeek={(secs) => void api.seekSeconds(secs).catch(reportError)}
        onToggleShuffle={() =>
          void api.setShuffle(!queue().shuffle_enabled).then(setQueue).catch(reportError)
        }
        onSelectDevice={(id) => void switchToDeviceAndPlay(id)}
        onSetHwVolumeDb={(db) => {
          setSettings((prev) => ({ ...prev, hardware_volume_db: db }));
          void api.setHardwareVolumeDb(db).catch(reportError);
        }}
        onOpenSignalPath={() => setSignalModalOpen(true)}
        onToggleQueueDrawer={() => setQueueDrawerOpen((v) => !v)}
        onEnterPureAudio={() => void api.enterPureAudioTray()}
      />

      <Show when={signalModalOpen() && snapshot().signal_path}>
        {(report) => (
          <SignalPathModal
            report={report()}
            peakL={snapshot().peak_l}
            peakR={snapshot().peak_r}
            xrunCount={snapshot().xrun_count}
            onClose={() => setSignalModalOpen(false)}
          />
        )}
      </Show>
    </div>
  );
}
