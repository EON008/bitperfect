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
  onEnterPureAudio: () => void;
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
        <h2>Audio &amp; Engine Settings</h2>
        <button class="btn btn-secondary" onClick={() => props.onEnterPureAudio()}>
          Enter Pure Audio Mode (Destroy UI)
        </button>
      </div>

      <section class="settings-card">
        <div class="card-header">
          <div>
            <h3>Audio Output Endpoint</h3>
            <p class="card-desc">Select physical DAC, Bluetooth/HDMI endpoint (WASAPI), or ASIO driver.</p>
          </div>
          <button class="btn btn-secondary" onClick={() => props.onRefreshDevices()}>
            Refresh Devices
          </button>
        </div>

        <div class="device-list">
          <button
            class={`device-row ${props.settings.selected_device_id === null ? 'selected' : ''}`}
            onClick={() => props.onSelectDevice(null)}
          >
            <div class="device-name">Windows Default Render Endpoint</div>
            <div class="device-caps">Follows active Windows default playback device</div>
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
                      <span class="badge badge-cyan">ASIO</span>
                    </Show>
                    <Show when={dev.supports_exclusive} fallback={<span class="badge badge-amber">SHARED ONLY</span>}>
                      <span class="badge badge-green">EXCLUSIVE</span>
                    </Show>
                    <Show when={dev.supports_hardware_volume}>
                      <span class="badge badge-cyan">HW-VOL</span>
                    </Show>
                  </div>
                </div>
                <div class="device-caps mono">
                  {dev.max_channels} ch •{' '}
                  {dev.supported_sample_rates.map((r) => formatSampleRate(r)).join(', ') || 'Probed at open'}{' '}
                  • [{dev.supported_formats.join(', ')}]
                </div>
              </button>
            )}
          </For>
        </div>
      </section>

      <div class="settings-grid">
        <section class="settings-card">
          <h3>Output Driver &amp; Integrity</h3>

          <label class="field">
            <span>Output Mode</span>
            <select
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
                WASAPI Exclusive / ASIO Preferred (Auto Fallback for All Outputs)
              </option>
              <option value="ExclusiveOnly">
                WASAPI Exclusive / ASIO Only (Strict Bit-Perfect — Error on Unsupported)
              </option>
              <option value="ExclusivePoll">WASAPI Exclusive — Timer Polling Fallback</option>
              <option value="SharedAlways">WASAPI Shared — Windows Mixer (Non-Bit-Perfect)</option>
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
            <div class="warning-banner">
              The selected endpoint does not support WASAPI Exclusive Mode (common on Bluetooth speakers/headsets). Enable Auto Shared Fallback to play through the Windows mixer when Exclusive is unavailable.
              <div style={{ 'margin-top': '8px' }}>
                <button
                  class="btn btn-primary"
                  onClick={() => patchPolicy({ mode: 'ExclusiveEvent', allow_shared_fallback: true })}
                >
                  Enable Auto Shared Fallback
                </button>
              </div>
            </div>
          </Show>

          <Show when={props.settings.output_policy.allow_shared_fallback}>
            <div class="warning-banner">
              Auto fallback is enabled: Exclusive / ASIO bit-perfect mode is tried first, and endpoints or formats requiring mixer/channel/rate adaptation play automatically with an amber <strong>Non-Bit-Perfect</strong> badge.
            </div>
          </Show>

          <label class="field">
            <span>Hardware Buffer Latency Tier</span>
            <select
              value={props.settings.latency_tier}
              onChange={(e) =>
                props.onSaveSettings({
                  ...props.settings,
                  latency_tier: e.currentTarget.value as LatencyTier,
                })
              }
            >
              <option value="Low">Low (Minimum Device Period)</option>
              <option value="Balanced">Balanced (Default Device Period)</option>
              <option value="Safe">Safe (2x Default — High Sample Rate Resilience)</option>
            </select>
          </label>

          <label class="checkbox-field">
            <input
              type="checkbox"
              checked={props.settings.output_policy.allow_hardware_volume}
              onChange={(e) => patchPolicy({ allow_hardware_volume: e.currentTarget.checked })}
            />
            <span>
              Allow DAC Hardware Endpoint Volume (automatically locked to Unity during DSD / DoP)
            </span>
          </label>
        </section>

        <section class="settings-card">
          <h3>Engine Buffers &amp; Power</h3>

          <label class="field">
            <span>
              DAC Clock-Lock Digital Silence:{' '}
              <strong class="mono">{props.settings.clock_lock_silence_ms} ms</strong>
            </span>
            <input
              type="range"
              min={0}
              max={500}
              step={25}
              value={props.settings.clock_lock_silence_ms}
              onInput={(e) =>
                props.onSaveSettings({
                  ...props.settings,
                  clock_lock_silence_ms: Number(e.currentTarget.value),
                })
              }
            />
            <span class="hint">
              Prevents clipped first transients while external USB DACs lock onto new sample rates.
            </span>
          </label>

          <label class="field">
            <span>Compressed RAM Preload Cap</span>
            <select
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
              <option value={String(512 * 1024 * 1024)}>512 MiB (Default)</option>
              <option value={String(1024 * 1024 * 1024)}>1 GiB</option>
            </select>
          </label>

          <label class="field">
            <span>Pause DAC Auto-Release Delay</span>
            <select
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
              <option value="10000">10 seconds (Default)</option>
              <option value="30000">30 seconds</option>
              <option value="60000">60 seconds</option>
              <option value="never">Never (Hold Exclusive Lock)</option>
            </select>
          </label>

          <label class="checkbox-field">
            <input
              type="checkbox"
              checked={props.settings.pure_audio_mode}
              onChange={(e) =>
                props.onSaveSettings({ ...props.settings, pure_audio_mode: e.currentTarget.checked })
              }
            />
            <span>
              Pure Audio Mode: closing window destroys WebView2 GPU/DOM memory while SMTC &amp; audio keep running
            </span>
          </label>
        </section>
      </div>

      <section class="settings-card">
        <div class="card-header">
          <div>
            <h3>Music Library Folders</h3>
            <p class="card-desc">Watched recursively for incremental updates and embedded CUE sheets.</p>
          </div>
          <div class="btn-group">
            <button class="btn btn-primary" onClick={() => props.onAddFolder()}>
              + Add Music Folder
            </button>
            <button class="btn btn-secondary" onClick={() => props.onRescan(false)}>
              Incremental Scan
            </button>
            <button class="btn btn-secondary" onClick={() => props.onRescan(true)}>
              Full Rescan
            </button>
          </div>
        </div>

        <Show
          when={props.roots.length > 0}
          fallback={<div class="empty-inline">No library folders configured yet.</div>}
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
                {props.scanErrors.length} Scan Error(s) {showErrors() ? '▾' : '▸'}
              </button>
              <button class="link-btn" onClick={() => props.onClearScanErrors()}>
                Clear Errors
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

