import { For, Show, createSignal } from 'solid-js';
import { artUrl } from '../api';
import type {
  AlbumSummary,
  ArtistSummary,
  FolderListing,
  PlaylistSummary,
  PlaylistTrackRow,
  QueueSnapshot,
  TrackRow,
} from '../types';
import { formatDurationMs, formatSampleRate } from '../utils/format';

export function AlbumsGrid(props: {
  albums: AlbumSummary[];
  onSelectAlbum: (album: AlbumSummary) => void;
}) {
  return (
    <Show
      when={props.albums.length > 0}
      fallback={
        <div class="empty-state">
          <div class="empty-title">Your library is empty</div>
          <p>Add a music folder in Settings or drag &amp; drop FLAC / WAV / AIFF / ALAC / DSF / DFF / CUE files directly onto bitperfect.</p>
        </div>
      }
    >
      <div class="albums-grid">
        <For each={props.albums}>
          {(album) => {
            const art = artUrl(album.cover_hash);
            return (
              <div class="album-card" onClick={() => props.onSelectAlbum(album)}>
                <div class="album-art">
                  <Show
                    when={art}
                    fallback={<div class="album-art-fallback">◉</div>}
                  >
                    {(src) => <img src={src()} loading="lazy" alt={album.title} />}
                  </Show>
                </div>
                <div class="album-title" title={album.title}>
                  {album.title}
                </div>
                <div class="album-sub">
                  {album.album_artist ?? 'Unknown Artist'}
                  <Show when={album.release_year}>
                    {(y) => ` • ${y()}`}
                  </Show>
                </div>
              </div>
            );
          }}
        </For>
      </div>
    </Show>
  );
}

export function TracksTable(props: {
  tracks: TrackRow[];
  playlists: PlaylistSummary[];
  activeDbTrackId: number | null;
  onPlayIndex: (tracks: TrackRow[], idx: number) => void;
  onAddToPlaylist: (playlistId: number, trackId: number) => void;
}) {
  const [menuTrackId, setMenuTrackId] = createSignal<number | null>(null);

  return (
    <div class="tracks-table-wrap">
      <table class="tracks-table">
        <thead>
          <tr>
            <th class="col-num">#</th>
            <th>Title</th>
            <th>Artist</th>
            <th>Album</th>
            <th>Format</th>
            <th class="col-dur">Time</th>
            <th class="col-actions" />
          </tr>
        </thead>
        <tbody>
          <For each={props.tracks}>
            {(track, idx) => (
              <tr
                class={props.activeDbTrackId === track.id ? 'active-row' : ''}
                onDblClick={() => props.onPlayIndex(props.tracks, idx())}
              >
                <td class="col-num mono">
                  <button
                    class="row-play-btn"
                    title="Play from here"
                    onClick={() => props.onPlayIndex(props.tracks, idx())}
                  >
                    {props.activeDbTrackId === track.id ? '▶' : track.track_number ?? idx() + 1}
                  </button>
                </td>
                <td class="col-title">
                  {track.title}
                  <Show when={track.cue_sheet_id !== null}>
                    <span class="cue-tag">CUE</span>
                  </Show>
                </td>
                <td>{track.artist_name ?? '—'}</td>
                <td>{track.album_title ?? '—'}</td>
                <td class="mono col-format">
                  {track.codec} {formatSampleRate(track.sample_rate)}/{track.bit_depth}b
                </td>
                <td class="col-dur mono">{formatDurationMs(track.duration_ms)}</td>
                <td class="col-actions">
                  <Show when={props.playlists.length > 0}>
                    <div class="playlist-menu-anchor">
                      <button
                        class="mini-btn"
                        title="Add to playlist"
                        onClick={() =>
                          setMenuTrackId(menuTrackId() === track.id ? null : track.id)
                        }
                      >
                        +PL
                      </button>
                      <Show when={menuTrackId() === track.id}>
                        <div class="mini-popover">
                          <For each={props.playlists}>
                            {(pl) => (
                              <button
                                onClick={() => {
                                  props.onAddToPlaylist(pl.id, track.id);
                                  setMenuTrackId(null);
                                }}
                              >
                                {pl.name}
                              </button>
                            )}
                          </For>
                        </div>
                      </Show>
                    </div>
                  </Show>
                </td>
              </tr>
            )}
          </For>
        </tbody>
      </table>
    </div>
  );
}

export function ArtistsView(props: {
  artists: ArtistSummary[];
  onSelectArtist: (artist: ArtistSummary) => void;
}) {
  return (
    <Show
      when={props.artists.length > 0}
      fallback={<div class="empty-inline">No artists indexed yet.</div>}
    >
      <div class="artists-list">
        <For each={props.artists}>
          {(artist) => (
            <button class="artist-row" onClick={() => props.onSelectArtist(artist)}>
              <span class="artist-name">{artist.name}</span>
              <span class="artist-counts mono">
                {artist.album_count} albums • {artist.track_count} tracks
              </span>
            </button>
          )}
        </For>
      </div>
    </Show>
  );
}

export function FoldersView(props: {
  listing: FolderListing;
  playlists: PlaylistSummary[];
  activeDbTrackId: number | null;
  onNavigate: (path: string | null) => void;
  onPlayFolderTracks: (tracks: TrackRow[], idx: number) => void;
  onAddToPlaylist: (playlistId: number, trackId: number) => void;
}) {
  return (
    <div class="folders-view">
      <div class="folder-nav">
        <button class="btn btn-secondary" onClick={() => props.onNavigate(null)}>
          Library Roots
        </button>
        <Show when={props.listing.current_path}>
          {(p) => <span class="mono current-folder">{p()}</span>}
        </Show>
      </div>

      <Show when={props.listing.folders.length > 0}>
        <div class="folder-grid">
          <For each={props.listing.folders}>
            {(folder) => (
              <button class="folder-card" onClick={() => props.onNavigate(folder.path)}>
                <span class="folder-icon">📁</span>
                <span class="folder-name">{folder.name}</span>
                <span class="folder-count mono">{folder.track_count}</span>
              </button>
            )}
          </For>
        </div>
      </Show>

      <Show when={props.listing.tracks.length > 0}>
        <TracksTable
          tracks={props.listing.tracks}
          playlists={props.playlists}
          activeDbTrackId={props.activeDbTrackId}
          onPlayIndex={props.onPlayFolderTracks}
          onAddToPlaylist={props.onAddToPlaylist}
        />
      </Show>
    </div>
  );
}

export function PlaylistsView(props: {
  playlists: PlaylistSummary[];
  selectedPlaylist: PlaylistSummary | null;
  items: PlaylistTrackRow[];
  activeDbTrackId: number | null;
  onSelectPlaylist: (pl: PlaylistSummary) => void;
  onCreatePlaylist: (name: string) => void;
  onDeletePlaylist: (id: number) => void;
  onPlayItems: (items: PlaylistTrackRow[], idx: number) => void;
  onRemoveItem: (playlistId: number, position: number) => void;
  onMoveItem: (playlistId: number, fromIdx: number, toIdx: number) => void;
}) {
  const [newName, setNewName] = createSignal('');

  const handleCreate = (e: Event) => {
    e.preventDefault();
    const trimmed = newName().trim();
    if (!trimmed) return;
    props.onCreatePlaylist(trimmed);
    setNewName('');
  };

  return (
    <div class="playlists-layout">
      <div class="playlists-sidebar">
        <form class="new-pl-form" onSubmit={handleCreate}>
          <input
            type="text"
            placeholder="New playlist…"
            value={newName()}
            onInput={(e) => setNewName(e.currentTarget.value)}
          />
          <button type="submit" class="btn btn-primary">
            Create
          </button>
        </form>

        <div class="pl-list">
          <For each={props.playlists}>
            {(pl) => (
              <div
                class={`pl-item ${props.selectedPlaylist?.id === pl.id ? 'selected' : ''}`}
                onClick={() => props.onSelectPlaylist(pl)}
              >
                <div>
                  <div class="pl-name">{pl.name}</div>
                  <div class="pl-meta mono">{pl.track_count} tracks</div>
                </div>
                <button
                  class="icon-btn"
                  title="Delete playlist"
                  onClick={(e) => {
                    e.stopPropagation();
                    props.onDeletePlaylist(pl.id);
                  }}
                >
                  ✕
                </button>
              </div>
            )}
          </For>
        </div>
      </div>

      <div class="playlist-detail">
        <Show
          when={props.selectedPlaylist}
          fallback={<div class="empty-inline">Select or create a playlist to view tracks.</div>}
        >
          {(pl) => (
            <>
              <div class="view-header">
                <h3>{pl().name}</h3>
                <button
                  class="btn btn-primary"
                  disabled={props.items.length === 0}
                  onClick={() => props.onPlayItems(props.items, 0)}
                >
                  Play Playlist
                </button>
              </div>
              <Show
                when={props.items.length > 0}
                fallback={
                  <div class="empty-inline">
                    Empty playlist. Use &ldquo;+PL&rdquo; on any track row to add music.
                  </div>
                }
              >
                <table class="tracks-table">
                  <thead>
                    <tr>
                      <th class="col-num">#</th>
                      <th>Title</th>
                      <th>Artist</th>
                      <th>Format</th>
                      <th class="col-dur">Time</th>
                      <th class="col-actions">Order</th>
                    </tr>
                  </thead>
                  <tbody>
                    <For each={props.items}>
                      {(entry, idx) => (
                        <tr
                          class={props.activeDbTrackId === entry.track.id ? 'active-row' : ''}
                          onDblClick={() => props.onPlayItems(props.items, idx())}
                        >
                          <td class="col-num mono">{idx() + 1}</td>
                          <td>{entry.track.title}</td>
                          <td>{entry.track.artist_name ?? '—'}</td>
                          <td class="mono col-format">
                            {entry.track.codec} {formatSampleRate(entry.track.sample_rate)}
                          </td>
                          <td class="col-dur mono">{formatDurationMs(entry.track.duration_ms)}</td>
                          <td class="col-actions">
                            <button
                              class="mini-btn"
                              disabled={idx() === 0}
                              onClick={() => props.onMoveItem(pl().id, idx(), idx() - 1)}
                            >
                              ↑
                            </button>
                            <button
                              class="mini-btn"
                              disabled={idx() === props.items.length - 1}
                              onClick={() => props.onMoveItem(pl().id, idx(), idx() + 1)}
                            >
                              ↓
                            </button>
                            <button
                              class="mini-btn"
                              onClick={() => props.onRemoveItem(pl().id, entry.position)}
                            >
                              ✕
                            </button>
                          </td>
                        </tr>
                      )}
                    </For>
                  </tbody>
                </table>
              </Show>
            </>
          )}
        </Show>
      </div>
    </div>
  );
}

export function QueueView(props: {
  queue: QueueSnapshot;
  onPlayIndex: (idx: number) => void;
  onRemoveIndex: (idx: number) => void;
  onClearQueue: () => void;
  onOpenFiles: () => void;
}) {
  return (
    <div class="queue-view">
      <div class="view-header">
        <h2>Playback Queue ({props.queue.items.length})</h2>
        <div class="btn-group">
          <button class="btn btn-primary" onClick={() => props.onOpenFiles()}>
            Open Audio / CUE Files…
          </button>
          <button
            class="btn btn-secondary"
            disabled={props.queue.items.length === 0}
            onClick={() => props.onClearQueue()}
          >
            Clear Queue
          </button>
        </div>
      </div>

      <Show
        when={props.queue.items.length > 0}
        fallback={
          <div class="empty-state">
            <div class="empty-title">Queue is empty</div>
            <p>Drag &amp; drop FLAC, WAV, AIFF, ALAC, DSF, DFF, or CUE files anywhere onto the window, or pick a track from your library.</p>
          </div>
        }
      >
        <table class="tracks-table">
          <thead>
            <tr>
              <th class="col-num">#</th>
              <th>Title</th>
              <th>Artist</th>
              <th>Format</th>
              <th class="col-dur">Time</th>
              <th class="col-actions" />
            </tr>
          </thead>
          <tbody>
            <For each={props.queue.items}>
              {(item, idx) => (
                <tr
                  class={props.queue.current_index === idx() ? 'active-row' : ''}
                  onDblClick={() => props.onPlayIndex(idx())}
                >
                  <td class="col-num mono">
                    <button class="row-play-btn" onClick={() => props.onPlayIndex(idx())}>
                      {props.queue.current_index === idx() ? '▶' : idx() + 1}
                    </button>
                  </td>
                  <td>{item.title}</td>
                  <td>{item.artist ?? '—'}</td>
                  <td class="mono col-format">
                    {item.codec} {formatSampleRate(item.sample_rate)}/{item.bit_depth}b
                  </td>
                  <td class="col-dur mono">{formatDurationMs(item.duration_ms)}</td>
                  <td class="col-actions">
                    <button class="mini-btn" onClick={() => props.onRemoveIndex(idx())}>
                      ✕
                    </button>
                  </td>
                </tr>
              )}
            </For>
          </tbody>
        </table>
      </Show>
    </div>
  );
}
