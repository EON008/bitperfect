import { Show, createSignal } from 'solid-js';
import { artUrl } from '../api';
import type { PlaybackSnapshot, QueueItemView } from '../types';
import {
  formatDurationSeconds,
  formatSampleRate,
  playbackStateLabel,
  verdictTitle,
  verdictTone,
} from '../utils/format';

interface TransportBarProps {
  snapshot: PlaybackSnapshot;
  activeItem: QueueItemView | undefined;
  hwVolumeAllowed: boolean;
  hwVolumeDb: number;
  onTogglePlay: () => void;
  onStop: () => void;
  onPrev: () => void;
  onNext: () => void;
  onSeek: (secs: number) => void;
  onSetHwVolumeDb: (db: number) => void;
  onOpenSignalPath: () => void;
  onOpenQueue: () => void;
}

export function TransportBar(props: TransportBarProps) {
  const [draggingSecs, setDraggingSecs] = createSignal<number | null>(null);

  const sampleRate = () => props.snapshot.signal_path?.source_spec.sample_rate || props.activeItem?.sample_rate || 44100;
  const totalSecs = () => {
    const sr = sampleRate();
    if (sr > 0 && props.snapshot.total_frames > 0) {
      return props.snapshot.total_frames / sr;
    }
    return props.activeItem ? props.activeItem.duration_ms / 1000 : 0;
  };
  const liveSecs = () => {
    const sr = sampleRate();
    return sr > 0 ? props.snapshot.position_frames / sr : 0;
  };
  const displaySecs = () => draggingSecs() ?? liveSecs();
  const coverSrc = () => artUrl(props.activeItem?.cover_hash);
  const isPlaying = () => props.snapshot.state === 'Playing';
  const verdictClass = () => verdictTone(props.snapshot.signal_path?.verdict);
  const isDopLocked = () => props.snapshot.signal_path?.format_adaptation === 'DoP24';

  const peakPercent = (val: number) => `${Math.max(0, Math.min(1, val)) * 100}%`;

  return (
    <footer class="transport-bar">
      <div class="transport-track">
        <div class="cover-thumb">
          <Show
            when={coverSrc()}
            fallback={
              <div class="cover-placeholder" aria-hidden="true">
                ◉
              </div>
            }
          >
            {(src) => <img src={src()} alt="Album Cover" />}
          </Show>
        </div>

        <div class="track-info">
          <div class="track-title" title={props.activeItem?.title ?? 'No track loaded'}>
            {props.activeItem?.title ?? 'Ready for Bit-Perfect Playback'}
          </div>
          <div class="track-subtitle">
            {props.activeItem
              ? [props.activeItem.artist, props.activeItem.album].filter(Boolean).join(' — ') ||
                props.activeItem.file_path
              : 'Drop FLAC, WAV, AIFF, ALAC, DSF, DFF or CUE files anywhere'}
          </div>
          <Show when={props.activeItem}>
            {(item) => (
              <div class="track-tech mono">
                {item().codec} • {formatSampleRate(item().sample_rate)} / {item().bit_depth}-bit •{' '}
                {playbackStateLabel(props.snapshot.state)}
              </div>
            )}
          </Show>
        </div>
      </div>

      <div class="transport-center">
        <div class="transport-buttons">
          <button
            class="ctrl-btn"
            onClick={() => props.onPrev()}
            title="Previous Track"
            disabled={props.snapshot.queue_len === 0}
          >
            ⏮
          </button>
          <button
            class="ctrl-btn ctrl-primary"
            onClick={() => props.onTogglePlay()}
            title={isPlaying() ? 'Pause' : 'Play'}
            disabled={props.snapshot.queue_len === 0}
          >
            {isPlaying() ? '⏸' : '▶'}
          </button>
          <button
            class="ctrl-btn"
            onClick={() => props.onStop()}
            title="Stop and Release DAC"
            disabled={props.snapshot.state === 'Stopped'}
          >
            ⏹
          </button>
          <button
            class="ctrl-btn"
            onClick={() => props.onNext()}
            title="Next Track"
            disabled={props.snapshot.queue_len === 0}
          >
            ⏭
          </button>
        </div>

        <div class="seek-row">
          <span class="time-code mono">{formatDurationSeconds(displaySecs())}</span>
          <input
            type="range"
            class="seek-slider"
            min={0}
            max={Math.max(1, totalSecs())}
            step={0.1}
            value={Math.min(displaySecs(), Math.max(1, totalSecs()))}
            disabled={totalSecs() <= 0}
            onInput={(e) => setDraggingSecs(Number(e.currentTarget.value))}
            onChange={(e) => {
              const target = Number(e.currentTarget.value);
              setDraggingSecs(null);
              props.onSeek(target);
            }}
          />
          <span class="time-code mono">{formatDurationSeconds(totalSecs())}</span>
        </div>
      </div>

      <div class="transport-right">
        <Show when={props.snapshot.signal_path}>
          {(report) => (
            <button
              class={`signal-pill signal-${verdictClass()}`}
              onClick={() => props.onOpenSignalPath()}
              title="Inspect bit-perfect signal path"
            >
              <span class="verdict-dot" />
              <div class="signal-pill-text">
                <span class="signal-verdict-name">{verdictTitle(report().verdict)}</span>
                <span class="signal-spec-line mono">
                  {formatSampleRate(report().output_spec.sample_rate)} /{' '}
                  {report().output_spec.valid_bits_per_sample}b
                </span>
              </div>
            </button>
          )}
        </Show>

        <div class="meters-vol">
          <div class="peak-meters" title={`Stereo Peak Meter | XRUNs: ${props.snapshot.xrun_count}`}>
            <div class="meter-row">
              <span class="meter-ch mono">L</span>
              <div class="meter-track">
                <div class="meter-fill" style={{ width: peakPercent(props.snapshot.peak_l) }} />
              </div>
            </div>
            <div class="meter-row">
              <span class="meter-ch mono">R</span>
              <div class="meter-track">
                <div class="meter-fill" style={{ width: peakPercent(props.snapshot.peak_r) }} />
              </div>
            </div>
          </div>

          <div class="vol-box">
            <Show
              when={props.hwVolumeAllowed && !isDopLocked()}
              fallback={
                <span class="unity-lock mono" title="Software DSP volume locked at 0.0 dB (Unity)">
                  🔒 0.0 dB
                </span>
              }
            >
              <div class="hw-vol-control">
                <span class="mono hw-vol-label">{props.hwVolumeDb.toFixed(1)} dB</span>
                <input
                  type="range"
                  class="vol-slider"
                  min={-60}
                  max={0}
                  step={0.5}
                  value={props.hwVolumeDb}
                  onInput={(e) => props.onSetHwVolumeDb(Number(e.currentTarget.value))}
                />
              </div>
            </Show>
          </div>
        </div>

        <button class="queue-pill" onClick={() => props.onOpenQueue()} title="View Play Queue">
          Queue ({props.snapshot.queue_len})
        </button>
      </div>
    </footer>
  );
}
