import { For, Show, createSignal } from 'solid-js';
import type {
  AppSettings,
  AudioDeviceInfo,
  LatencyTier,
  LibraryRootRow,
  OutputModePreference,
  ScanErrorRow,
} from '../types';
import { formatSampleRate } from '../utils/format';
import { ChevronDownIcon, ChevronRightIcon, PlusIcon, RefreshIcon } from './Icons';

interface SettingsViewProps {
  settings: AppSettings;
  devices: AudioDeviceInfo[];
  roots: LibraryRootRow[];
  scanErrors: ScanErrorRow[];
  onRefreshDevices: () => void;
  onSelectDevice: (deviceId: string | null) => void;
  onSaveSettings: (next: AppSettings) => void;
  onAddFolder: () => void;
  onRemoveRoot: (id: number) => void;
  onRescan: (force: boolean) => void;
  onClearScanErrors: () => void;
}

export function SettingsView(props: SettingsViewProps) {
  const [showErrors, setShowErrors] = createSignal(false);

  const patchPolicy = (partial: Partial<AppSettings['output_policy']>) => {
    const nextPolicy = { ...props.settings.output_policy, ...partial };
    props.onSaveSettings({ ...props.settings, output_policy: nextPolicy });
  };

  const handleModeChange = (mode: OutputModePreference) => {
    if (mode === 'SharedFallback') {
      patchPolicy({ mode, allow_shared_fallback: true });
    } else {
      patchPolicy({ mode, allow_shared_fallback: false });
    }
  };

  return (
    <div class="settings-view">
      <div class="view-header">
        <h2>Settings</h2>
      </div>

      <section class="settings-card">
        <div class="card-header">
          <div>
            <h3>Output device</h3>
            <p class="card-desc">Choose a WASAPI endpoint or an ASIO driver.</p>
          </div>
          <button class="btn btn-secondary" onClick={() => props.onRefreshDevices()}>
            <RefreshIcon size={12} />
            Refresh
          </button>
        </div>

        <div class="device-list">
          <button
            class={`device-row ${props.settings.selected_device_id === null ? 'selected' : ''}`}
            onClick={() => props.onSelectDevice(null)}
          >
            <div class="device-name">Windows default device</div>
            <div class="device-caps">Follows the active default playback device in Windows.</div>
          </button>

          <For each={props.devices}>
            {(dev) => (
              <button
                class={`device-row ${props.settings.selected_device_id === dev.id ? 'selected' : ''}`}
                onClick={() => props.onSelectDevice(dev.id)}
              >
                <div class="device-top">
                  <span class="device-name">{dev.name}</span>
                  <div class="device-badges">
                    <Show when={dev.is_default}>
                      <span class="badge">DEFAULT</span>
                    </Show>
                    <Show when={dev.id.startsWith('asio:')}>
                      <span class="badge badge-outline">ASIO</span>
                    </Show>
                    <Show
                      when={dev.supports_exclusive}
                      fallback={<span class="badge badge-dashed">SHARED ONLY</span>}
                    >
                      <span class="badge badge-solid">EXCLUSIVE</span>
                    </Show>
                    <Show when={dev.supports_hardware_volume}>
                      <span class="badge badge-outline">HW-VOL</span>
                    </Show>
                  </div>
                </div>
                <div class="device-caps mono">
                  {dev.max_channels} ch /{' '}
                  {dev.supported_sample_rates.map((r) => formatSampleRate(r)).join(', ') || 'Probed at open'}{' '}
                  / {dev.supported_formats.join(', ')}
                </div>
              </button>
            )}
          </For>
        </div>
      </section>

      <div class="settings-grid">
        <section class="settings-card">
          <h3>Output mode</h3>

          <label class="field">
            <span>Driver policy</span>
            <select
              id="output-driver-policy"
              name="output-driver-policy"
              value={
                props.settings.output_policy.mode === 'SharedFallback'
                  ? 'SharedAlways'
                  : props.settings.output_policy.mode === 'ExclusivePoll'
                    ? 'ExclusivePoll'
                    : props.settings.output_policy.allow_shared_fallback
                      ? 'ExclusiveAutoShared'
                      : 'ExclusiveOnly'
              }
              onChange={(e) => {
                const choice = e.currentTarget.value;
                if (choice === 'SharedAlways') {
                  handleModeChange('SharedFallback');
                } else if (choice === 'ExclusiveAutoShared') {
                  patchPolicy({ mode: 'ExclusiveEvent', allow_shared_fallback: true });
                } else if (choice === 'ExclusivePoll') {
                  patchPolicy({ mode: 'ExclusivePoll', allow_shared_fallback: false });
                } else {
                  patchPolicy({ mode: 'ExclusiveEvent', allow_shared_fallback: false });
                }
              }}
            >
              <option value="ExclusiveAutoShared">
                Exclusive or ASIO preferred, auto fallback
              </option>
              <option value="ExclusiveOnly">
                Exclusive or ASIO only, strict bit-perfect
              </option>
              <option value="ExclusivePoll">Exclusive timer polling</option>
              <option value="SharedAlways">Windows shared mixer, non-bit-perfect</option>
            </select>
          </label>

          <Show
            when={
              !props.settings.output_policy.allow_shared_fallback &&
              props.devices.some(
                (d) =>
                  !d.supports_exclusive &&
                  (props.settings.selected_device_id === null
                    ? d.is_default
                    : d.id === props.settings.selected_device_id),
              )
            }
          >
            <div class="note-banner">
              This device does not support WASAPI Exclusive mode. Enable auto fallback to play through the Windows mixer.
              <div class="note-banner-action">
                <button
                  class="btn btn-primary"
                  onClick={() => patchPolicy({ mode: 'ExclusiveEvent', allow_shared_fallback: true })}
                >
                  Enable auto fallback
                </button>
              </div>
            </div>
          </Show>

          <Show when={props.settings.output_policy.allow_shared_fallback}>
            <div class="note-banner">
              Exclusive or ASIO mode is tried first. Devices or formats that need resampling, channel mapping, or the Windows mixer play with a Non-bit-perfect status.
            </div>
          </Show>

          <label class="field">
            <span>Buffer latency</span>
            <select
              id="buffer-latency-tier"
              name="buffer-latency-tier"
              value={props.settings.latency_tier}
              onChange={(e) =>
                props.onSaveSettings({
                  ...props.settings,
                  latency_tier: e.currentTarget.value as LatencyTier,
                })
              }
            >
              <option value="Low">Low (minimum device period)</option>
              <option value="Balanced">Balanced (default device period)</option>
              <option value="Safe">Safe (2x default)</option>
            </select>
          </label>

          <label class="checkbox-field">
            <input
              id="allow-hw-volume"
              name="allow-hw-volume"
              type="checkbox"
              checked={props.settings.output_policy.allow_hardware_volume}
              onChange={(e) => patchPolicy({ allow_hardware_volume: e.currentTarget.checked })}
            />
            <span>Allow hardware endpoint volume. Locked to 0.0 dB during DSD and DoP playback.</span>
          </label>
        </section>

        <section class="settings-card">
          <h3>Buffers and power</h3>

          <label class="field">
            <span class="field-label-row">
              <span>Clock-lock silence</span>
              <span class="field-value mono">{props.settings.clock_lock_silence_ms} ms</span>
            </span>
            <input
              id="clock-lock-silence"
              name="clock-lock-silence"
              type="range"
              min={0}
              max={500}
              step={25}
              value={props.settings.clock_lock_silence_ms}
              style={{ '--pct': `${(props.settings.clock_lock_silence_ms / 500) * 100}%` }}
              onInput={(e) =>
                props.onSaveSettings({
                  ...props.settings,
                  clock_lock_silence_ms: Number(e.currentTarget.value),
                })
              }
            />
            <span class="hint">
              Adds leading silence so external DACs can lock onto a new sample rate before audio starts.
            </span>
          </label>

          <label class="field">
            <span>RAM preload limit</span>
            <select
              id="ram-preload-limit"
              name="ram-preload-limit"
              value={String(props.settings.ram_preload_cap_bytes)}
              onChange={(e) =>
                props.onSaveSettings({
                  ...props.settings,
                  ram_preload_cap_bytes: Number(e.currentTarget.value),
                })
              }
            >
              <option value={String(64 * 1024 * 1024)}>64 MiB</option>
              <option value={String(256 * 1024 * 1024)}>256 MiB</option>
              <option value={String(512 * 1024 * 1024)}>512 MiB (default)</option>
              <option value={String(1024 * 1024 * 1024)}>1 GiB</option>
            </select>
          </label>

          <label class="field">
            <span>Release device after pause</span>
            <select
              id="pause-release-delay"
              name="pause-release-delay"
              value={
                props.settings.pause_release_delay_ms === null
                  ? 'never'
                  : String(props.settings.pause_release_delay_ms)
              }
              onChange={(e) => {
                const v = e.currentTarget.value;
                props.onSaveSettings({
                  ...props.settings,
                  pause_release_delay_ms: v === 'never' ? null : Number(v),
                });
              }}
            >
              <option value="5000">5 seconds</option>
              <option value="10000">10 seconds (default)</option>
              <option value="30000">30 seconds</option>
              <option value="60000">60 seconds</option>
              <option value="never">Never</option>
            </select>
          </label>

          <label class="checkbox-field">
            <input
              id="pure-audio-mode"
              name="pure-audio-mode"
              type="checkbox"
              checked={props.settings.pure_audio_mode}
              onChange={(e) =>
                props.onSaveSettings({ ...props.settings, pure_audio_mode: e.currentTarget.checked })
              }
            />
            <span>Hide to tray on close. Frees WebView2 memory while audio and media controls keep running.</span>
          </label>
        </section>
      </div>

      <section class="settings-card">
        <div class="card-header">
          <div>
            <h3>Library folders</h3>
            <p class="card-desc">Watched recursively for audio files and CUE sheets.</p>
          </div>
          <div class="btn-group">
            <button class="btn btn-primary" onClick={() => props.onAddFolder()}>
              <PlusIcon size={12} />
              Add folder
            </button>
            <button
              class="btn btn-secondary"
              disabled={props.roots.length === 0}
              onClick={() => props.onRescan(false)}
            >
              Scan
            </button>
            <button
              class="btn btn-secondary"
              disabled={props.roots.length === 0}
              onClick={() => props.onRescan(true)}
            >
              Full rescan
            </button>
          </div>
        </div>

        <Show
          when={props.roots.length > 0}
          fallback={<div class="empty-inline">No library folders added yet.</div>}
        >
          <div class="roots-list">
            <For each={props.roots}>
              {(root) => (
                <div class="root-row">
                  <div class="root-path mono">{root.path}</div>
                  <button
                    class="btn btn-danger-ghost"
                    onClick={() => props.onRemoveRoot(root.id)}
                  >
                    Remove
                  </button>
                </div>
              )}
            </For>
          </div>
        </Show>

        <Show when={props.scanErrors.length > 0}>
          <div class="scan-errors-box">
            <div class="card-header">
              <button class="link-btn" onClick={() => setShowErrors(!showErrors())}>
                <Show when={showErrors()} fallback={<ChevronRightIcon size={12} />}>
                  <ChevronDownIcon size={12} />
                </Show>
                {props.scanErrors.length} {props.scanErrors.length === 1 ? 'scan error' : 'scan errors'}
              </button>
              <button class="link-btn" onClick={() => props.onClearScanErrors()}>
                Clear
              </button>
            </div>
            <Show when={showErrors()}>
              <div class="error-log">
                <For each={props.scanErrors}>
                  {(err) => (
                    <div class="error-row">
                      <span class="mono">{err.file_path}</span>
                      <span>{err.error_message}</span>
                    </div>
                  )}
                </For>
              </div>
            </Show>
          </div>
        </Show>
      </section>
    </div>
  );
}
