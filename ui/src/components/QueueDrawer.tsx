import { For, Show, createMemo } from 'solid-js';
import { artUrl } from '../api';
import type { QueueItemView, QueueSnapshot } from '../types';
import { BarsIcon, CloseIcon, DiscIcon, FilePlusIcon } from './Icons';

interface QueueDrawerProps {
  queue: QueueSnapshot;
  isPlaying: boolean;
  onPlayIndex: (idx: number) => void;
  onRemoveIndex: (idx: number) => void;
  onClearQueue: () => void;
  onOpenFiles: () => void;
  onClose: () => void;
}

interface IndexedItem {
  item: QueueItemView;
  index: number;
}

function DrawerTrackRow(props: {
  entry: IndexedItem;
  variant: 'history' | 'active' | 'next';
  isPlaying: boolean;
  onPlay: () => void;
  onRemove: () => void;
}) {
  const cover = () => artUrl(props.entry.item.cover_hash);
  return (
    <div
      class={`drawer-row drawer-row-${props.variant}`}
      onClick={() => props.onPlay()}
      role="button"
      tabIndex={0}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          props.onPlay();
        }
      }}
    >
      <div class="drawer-cover">
        <Show
          when={cover()}
          fallback={
            <div class="drawer-cover-fallback">
              <DiscIcon size={16} />
            </div>
          }
        >
          {(src) => <img src={src()} loading="lazy" alt={props.entry.item.title} />}
        </Show>
        <Show when={props.variant === 'active' && props.isPlaying}>
          <div class="drawer-cover-overlay">
            <BarsIcon size={13} />
          </div>
        </Show>
      </div>
      <div class="drawer-meta">
        <div class="drawer-title" title={props.entry.item.title}>
          {props.entry.item.title}
        </div>
        <div class="drawer-artist" title={props.entry.item.artist ?? props.entry.item.file_path}>
          {props.entry.item.artist ?? 'Unknown artist'}
        </div>
      </div>
      <button
        class="drawer-remove"
        title="Remove from queue"
        onClick={(e) => {
          e.stopPropagation();
          props.onRemove();
        }}
      >
        <CloseIcon size={12} />
      </button>
    </div>
  );
}

export function QueueDrawer(props: QueueDrawerProps) {
  const historyItems = createMemo<IndexedItem[]>(() => {
    const idx = props.queue.current_index;
    if (idx === null || idx <= 0) return [];
    return props.queue.items.slice(0, idx).map((item, i) => ({ item, index: i }));
  });

  const activeEntry = createMemo<IndexedItem | null>(() => {
    const idx = props.queue.current_index;
    if (idx === null || idx < 0 || idx >= props.queue.items.length) return null;
    return { item: props.queue.items[idx], index: idx };
  });

  const nextUpItems = createMemo<IndexedItem[]>(() => {
    const idx = props.queue.current_index;
    if (idx === null || idx < 0 || idx >= props.queue.items.length) {
      return props.queue.items.map((item, i) => ({ item, index: i }));
    }
    return props.queue.items.slice(idx + 1).map((item, i) => ({ item, index: idx + 1 + i }));
  });

  return (
    <aside class="queue-drawer" aria-label="Play queue">
      <div class="drawer-header">
        <h2>Play queue</h2>
        <div class="drawer-head-actions">
          <button
            class="icon-btn"
            title="Open audio or CUE files"
            onClick={() => props.onOpenFiles()}
          >
            <FilePlusIcon size={15} />
          </button>
          <button
            class="icon-btn"
            title="Close queue"
            onClick={() => props.onClose()}
          >
            <CloseIcon size={14} />
          </button>
        </div>
      </div>

      <div class="drawer-scroll">
        <Show
          when={props.queue.items.length > 0}
          fallback={
            <div class="drawer-empty">
              <div class="drawer-empty-title">Queue is empty</div>
              <p>Play an album or drop audio files onto the window.</p>
              <button class="btn btn-pill" onClick={() => props.onOpenFiles()}>
                Open files
              </button>
            </div>
          }
        >
          <Show when={historyItems().length > 0}>
            <section class="drawer-section">
              <div class="drawer-section-head">
                <span>History</span>
              </div>
              <div class="drawer-list">
                <For each={historyItems()}>
                  {(entry) => (
                    <DrawerTrackRow
                      entry={entry}
                      variant="history"
                      isPlaying={props.isPlaying}
                      onPlay={() => props.onPlayIndex(entry.index)}
                      onRemove={() => props.onRemoveIndex(entry.index)}
                    />
                  )}
                </For>
              </div>
            </section>
          </Show>

          <Show when={activeEntry()}>
            {(entry) => (
              <section class="drawer-section">
                <div class="drawer-section-head">
                  <span>Now playing</span>
                  <button class="drawer-clear-btn" onClick={() => props.onClearQueue()}>
                    Clear
                  </button>
                </div>
                <DrawerTrackRow
                  entry={entry()}
                  variant="active"
                  isPlaying={props.isPlaying}
                  onPlay={() => props.onPlayIndex(entry().index)}
                  onRemove={() => props.onRemoveIndex(entry().index)}
                />
              </section>
            )}
          </Show>

          <Show when={nextUpItems().length > 0}>
            <section class="drawer-section">
              <div class="drawer-section-head">
                <span>Next up</span>
                <Show when={!activeEntry()}>
                  <button class="drawer-clear-btn" onClick={() => props.onClearQueue()}>
                    Clear
                  </button>
                </Show>
              </div>
              <div class="drawer-list">
                <For each={nextUpItems()}>
                  {(entry) => (
                    <DrawerTrackRow
                      entry={entry}
                      variant="next"
                      isPlaying={props.isPlaying}
                      onPlay={() => props.onPlayIndex(entry.index)}
                      onRemove={() => props.onRemoveIndex(entry.index)}
                    />
                  )}
                </For>
              </div>
            </section>
          </Show>
        </Show>
      </div>
    </aside>
  );
}
