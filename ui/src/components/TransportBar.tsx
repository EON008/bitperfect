import { For, Show, createSignal, onCleanup, onMount } from 'solid-js';
import { artUrl } from '../api';
import type { AudioDeviceInfo, PlaybackSnapshot, QueueItemView } from '../types';
import {
  formatDurationSeconds,
  formatSampleRate,
  playbackStateLabel,
  verdictTitle,
  verdictTone,
} from '../utils/format';
import {
  CheckIcon,
  DiscIcon,
  LockIcon,
  NextIcon,
  PauseIcon,
  PlayIcon,
  PrevIcon,
  QueueIcon,
  ShuffleIcon,
  SpeakerIcon,
  StopIcon,
  TrayIcon,
  VolumeIcon,
} from './Icons';

interface TransportBarProps {
  snapshot: PlaybackSnapshot;
  activeItem: QueueItemView | undefined;
  devices: AudioDeviceInfo[];
  selectedDeviceId: string | null;
  hwVolumeAllowed: boolean;
  hwVolumeDb: number;
  queueDrawerOpen: boolean;
  shuffleEnabled: boolean;
  onTogglePlay: () => void;
  onStop: () => void;
  onPrev: () => void;
  onNext: () => void;
  onSeek: (secs: number) => void;
  onToggleShuffle: () => void;
  onSelectDevice: (deviceId: string | null) => void;
  onSetHwVolumeDb: (db: number) => void;
  onOpenSignalPath: () => void;
  onToggleQueueDrawer: () => void;
  onEnterPureAudio: () => void;
}

type TransportPopover = 'device' | 'volume' | null;

export function TransportBar(props: TransportBarProps) {
  const [draggingSecs, setDraggingSecs] = createSignal<number | null>(null);
  const [openPopover, setOpenPopover] = createSignal<TransportPopover>(null);
  let rightRef: HTMLDivElement | undefined;

  onMount(() => {
    const onPointerDown = (e: PointerEvent) => {
      if (openPopover() && rightRef && !rightRef.contains(e.target as Node)) {
        setOpenPopover(null);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && openPopover()) {
        setOpenPopover(null);
      }
    };
    document.addEventListener('pointerdown', onPointerDown);
    document.addEventListener('keydown', onKeyDown);
    onCleanup(() => {
      document.removeEventListener('pointerdown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown);
    });
  });

  const sampleRate = () =>
    props.snapshot.signal_path?.source_spec.sample_rate || props.activeItem?.sample_rate || 44100;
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
  const seekPct = () => {
    const max = Math.max(1, totalSecs());
    return `${Math.max(0, Math.min(100, (displaySecs() / max) * 100))}%`;
  };
  const hwVolPct = () => `${Math.max(0, Math.min(100, ((props.hwVolumeDb + 60) / 60) * 100))}%`;

  const coverSrc = () => artUrl(props.activeItem?.cover_hash);
  const isPlaying = () => props.snapshot.state === 'Playing';
  const verdictClass = () => verdictTone(props.snapshot.signal_path?.verdict);
  const isDopLocked = () => props.snapshot.signal_path?.format_adaptation === 'DoP24';

  const qualityLabel = () => {
    const report = props.snapshot.signal_path;
    if (report) {
      return `${report.output_spec.valid_bits_per_sample}-bit ${formatSampleRate(report.output_spec.sample_rate)}`;
    }
    return 'No signal';
  };

  const qualityTitle = () => {
    const report = props.snapshot.signal_path;
    if (!report) return 'No active audio signal';
    return `${verdictTitle(report.verdict)}, inspect signal path`;
  };

  const togglePopover = (name: Exclude<TransportPopover, null>) => {
    setOpenPopover((cur) => (cur === name ? null : name));
  };

  return (
    <footer class="transport-bar">
      <div class="transport-track">
        <div class="cover-thumb">
          <Show
            when={coverSrc()}
            fallback={
              <div class="cover-placeholder" aria-hidden="true">
                <DiscIcon size={20} />
              </div>
            }
          >
            {(src) => <img src={src()} alt="Album cover" />}
          </Show>
        </div>

        <div class="track-info">
          <div class="track-title" title={props.activeItem?.title ?? 'No track loaded'}>
            {props.activeItem?.title ?? 'No track loaded'}
          </div>
          <div class="track-subtitle">
            {props.activeItem
              ? props.activeItem.artist ?? props.activeItem.file_path
              : 'Drop audio or CUE files here'}
          </div>
          <Show when={props.activeItem}>
            {(item) => (
              <div class="track-meta-line">
                <DiscIcon size={11} />
                <span>
                  {item().album ?? item().codec}, {playbackStateLabel(props.snapshot.state)}
                </span>
              </div>
            )}
          </Show>
        </div>
      </div>

      <div class="transport-center">
        <div class="transport-buttons">
          <button
            class={`ctrl-btn ${props.shuffleEnabled ? 'ctrl-active' : ''}`}
            onClick={() => props.onToggleShuffle()}
            title={props.shuffleEnabled ? 'Shuffle on' : 'Shuffle off'}
            aria-pressed={props.shuffleEnabled}
          >
            <ShuffleIcon size={15} />
          </button>
          <button
            class="ctrl-btn"
            onClick={() => props.onPrev()}
            title="Previous track"
            disabled={props.snapshot.queue_len === 0}
          >
            <PrevIcon size={16} />
          </button>
          <button
            class="ctrl-btn ctrl-primary"
            onClick={() => props.onTogglePlay()}
            title={isPlaying() ? 'Pause' : 'Play'}
            disabled={props.snapshot.queue_len === 0}
          >
            <Show
              when={isPlaying()}
              fallback={
                <span style={{ display: 'inline-flex', 'margin-left': '1.5px' }}>
                  <PlayIcon size={18} />
                </span>
              }
            >
              <PauseIcon size={18} />
            </Show>
          </button>
          <button
            class="ctrl-btn"
            onClick={() => props.onStop()}
            title="Stop and release device"
            disabled={props.snapshot.state === 'Stopped'}
          >
            <StopIcon size={13} />
          </button>
          <button
            class="ctrl-btn"
            onClick={() => props.onNext()}
            title="Next track"
            disabled={props.snapshot.queue_len === 0}
          >
            <NextIcon size={16} />
          </button>
        </div>

        <div class="seek-row">
          <span class="time-code mono">{formatDurationSeconds(displaySecs())}</span>
          <input
            id="seek-slider"
            name="seek-slider"
            type="range"
            class="seek-slider"
            min={0}
            max={Math.max(1, totalSecs())}
            step={0.1}
            value={Math.min(displaySecs(), Math.max(1, totalSecs()))}
            style={{ '--pct': seekPct() }}
            disabled={totalSecs() <= 0}
            onInput={(e) => setDraggingSecs(Number(e.currentTarget.value))}
            onChange={(e) => {
              const target = Number(e.currentTarget.value);
              setDraggingSecs(null);
              props.onSeek(target);
            }}
          />
          <span class="time-code time-code-end mono">{formatDurationSeconds(totalSecs())}</span>
        </div>
      </div>

      <div class="transport-right" ref={rightRef}>
        <button
          class={`circle-btn ${props.queueDrawerOpen ? 'active' : ''}`}
          onClick={() => props.onToggleQueueDrawer()}
          title={props.queueDrawerOpen ? 'Hide play queue' : 'Show play queue'}
          aria-pressed={props.queueDrawerOpen}
        >
          <QueueIcon size={15} />
        </button>

        <div class="popover-anchor">
          <button
            class={`circle-btn ${openPopover() === 'device' ? 'active' : ''}`}
            onClick={() => togglePopover('device')}
            title="Select output device"
            aria-expanded={openPopover() === 'device'}
          >
            <SpeakerIcon size={14} />
          </button>

          <Show when={openPopover() === 'device'}>
            <div class="transport-popover device-popover">
              <div class="popover-head">Output device</div>
              <button
                class={`popover-item ${props.selectedDeviceId === null ? 'selected' : ''}`}
                onClick={() => {
                  props.onSelectDevice(null);
                  setOpenPopover(null);
                }}
              >
                <span class="popover-item-name">Windows default device</span>
                <Show when={props.selectedDeviceId === null}>
                  <CheckIcon size={13} />
                </Show>
              </button>
              <For each={props.devices}>
                {(dev) => (
                  <button
                    class={`popover-item ${props.selectedDeviceId === dev.id ? 'selected' : ''}`}
                    onClick={() => {
                      props.onSelectDevice(dev.id);
                      setOpenPopover(null);
                    }}
                  >
                    <div class="popover-item-info">
                      <span class="popover-item-name">{dev.name}</span>
                      <span class="popover-item-sub mono">
                        {dev.id.startsWith('asio:')
                          ? 'ASIO'
                          : dev.supports_exclusive
                            ? 'Exclusive'
                            : 'Shared only'}
                      </span>
                    </div>
                    <Show when={props.selectedDeviceId === dev.id}>
                      <CheckIcon size={13} />
                    </Show>
                  </button>
                )}
              </For>
            </div>
          </Show>
        </div>

        <div class="popover-anchor">
          <button
            class={`circle-btn ${openPopover() === 'volume' ? 'active' : ''}`}
            onClick={() => togglePopover('volume')}
            title={
              props.hwVolumeAllowed && !isDopLocked()
                ? `Hardware volume, ${props.hwVolumeDb.toFixed(1)} dB`
                : 'Volume locked at 0.0 dB'
            }
            aria-expanded={openPopover() === 'volume'}
          >
            <Show when={props.hwVolumeAllowed && !isDopLocked()} fallback={<LockIcon size={13} />}>
              <VolumeIcon size={15} />
            </Show>
          </button>

          <Show when={openPopover() === 'volume'}>
            <div class="transport-popover volume-popover">
              <Show
                when={props.hwVolumeAllowed && !isDopLocked()}
                fallback={
                  <div class="vol-locked-note">
                    <div class="popover-head">Volume locked</div>
                    <div class="vol-locked-val mono">0.0 dB unity</div>
                    <p>Software volume is bypassed. Enable hardware volume in Settings to adjust DAC attenuation.</p>
                  </div>
                }
              >
                <div class="popover-head-row">
                  <span class="popover-head">Hardware volume</span>
                  <span class="mono vol-readout">{props.hwVolumeDb.toFixed(1)} dB</span>
                </div>
                <input
                  id="hw-volume-slider"
                  name="hw-volume-slider"
                  type="range"
                  class="vol-slider-full"
                  min={-60}
                  max={0}
                  step={0.5}
                  value={props.hwVolumeDb}
                  style={{ '--pct': hwVolPct() }}
                  onInput={(e) => props.onSetHwVolumeDb(Number(e.currentTarget.value))}
                />
              </Show>
            </div>
          </Show>
        </div>

        <button
          class="circle-btn"
          onClick={() => props.onEnterPureAudio()}
          title="Hide to tray while audio keeps playing"
        >
          <TrayIcon size={14} />
        </button>

        <button
          class={`quality-pill quality-${verdictClass()}`}
          disabled={!props.snapshot.signal_path}
          onClick={() => props.onOpenSignalPath()}
          title={qualityTitle()}
        >
          <Show when={props.snapshot.signal_path}>
            <span class="verdict-dot" />
          </Show>
          <span class="quality-pill-label mono">{qualityLabel()}</span>
        </button>
      </div>
    </footer>
  );
}
