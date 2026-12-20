import { For, Show } from 'solid-js';
import type { SignalPathReport } from '../types';
import {
  formatAdaptation,
  formatChannelLabel,
  formatOutputBackend,
  formatSampleRate,
  formatVolumeMode,
  verdictReasons,
  verdictTitle,
  verdictTone,
} from '../utils/format';
import { CloseIcon } from './Icons';

interface SignalPathModalProps {
  report: SignalPathReport;
  peakL: number;
  peakR: number;
  xrunCount: number;
  onClose: () => void;
}

export function SignalPathModal(props: SignalPathModalProps) {
  const tone = () => verdictTone(props.report.verdict);
  const reasons = () => verdictReasons(props.report);
  const pct = (val: number) => `${Math.max(0, Math.min(1, val)) * 100}%`;

  return (
    <div class="modal-backdrop" onClick={() => props.onClose()}>
      <div class="signal-popover" onClick={(e) => e.stopPropagation()}>
        <div class="signal-popover-head">
          <div class={`verdict-pill verdict-${tone()}`}>
            <span class="verdict-dot" />
            <span>{verdictTitle(props.report.verdict)}</span>
          </div>
          <button class="icon-btn" onClick={() => props.onClose()} title="Close">
            <CloseIcon size={13} />
          </button>
        </div>

        <div class="signal-chain">
          <div class="signal-stage">
            <div class={`stage-node ${props.report.source_lossless ? 'node-solid' : 'node-dashed'}`} />
            <div class="stage-body">
              <div class="stage-title">Source</div>
              <div class="stage-meta mono">
                {props.report.source_codec}, {props.report.source_lossless ? 'lossless' : 'lossy'} /{' '}
                {formatSampleRate(props.report.source_spec.sample_rate)} /{' '}
                {props.report.source_spec.valid_bits_per_sample}-bit /{' '}
                {formatChannelLabel(props.report.source_spec.channels)}
              </div>
              <div class="stage-sub">
                {props.report.transport_mode === 'CompressedRamPreload'
                  ? 'Loaded into RAM before playback'
                  : 'Streamed from disk'}
              </div>
            </div>
          </div>

          <div class="signal-stage">
            <div
              class={`stage-node ${
                props.report.format_adaptation === 'Direct'
                  ? 'node-solid'
                  : props.report.format_adaptation === 'LossyToPcm'
                    ? 'node-dashed'
                    : 'node-ring'
              }`}
            />
            <div class="stage-body">
              <div class="stage-title">Format alignment</div>
              <div class="stage-meta">{formatAdaptation(props.report.format_adaptation)}</div>
              <div class="stage-sub mono">
                {props.report.output_spec.sample_format}, {props.report.output_spec.valid_bits_per_sample}-bit valid
              </div>
            </div>
          </div>

          <div class="signal-stage">
            <div class={`stage-node ${props.report.volume_mode === 'LockedUnity' ? 'node-solid' : 'node-ring'}`} />
            <div class="stage-body">
              <div class="stage-title">Volume and processing</div>
              <div class="stage-meta">{formatVolumeMode(props.report.volume_mode)}</div>
              <div class="stage-sub">
                {tone() === 'warn'
                  ? 'Mixer or format adaptation is active. See notes below.'
                  : 'No software gain, EQ, or resampling.'}
              </div>
            </div>
          </div>

          <div class="signal-stage">
            <div
              class={`stage-node ${
                props.report.output_backend === 'WasapiShared' ? 'node-dashed' : 'node-solid'
              }`}
            />
            <div class="stage-body">
              <div class="stage-title">Output</div>
              <div class="stage-meta">{formatOutputBackend(props.report.output_backend)}</div>
              <div class="stage-sub">{props.report.device_name}</div>
              <div class="stage-sub mono">
                {props.report.hardware_buffer_frames} frames /{' '}
                {formatSampleRate(props.report.output_spec.sample_rate)} / {props.xrunCount} xruns
              </div>
            </div>
          </div>
        </div>

        <div class="signal-meters">
          <div class="signal-meter-row">
            <span class="meter-ch mono">L</span>
            <div class="meter-track">
              <div class="meter-fill" style={{ width: pct(props.peakL) }} />
            </div>
          </div>
          <div class="signal-meter-row">
            <span class="meter-ch mono">R</span>
            <div class="meter-track">
              <div class="meter-fill" style={{ width: pct(props.peakR) }} />
            </div>
          </div>
        </div>

        <Show when={reasons().length > 0}>
          <div class="verdict-reasons">
            <div class="reasons-heading">Notes</div>
            <ul>
              <For each={reasons()}>{(reason) => <li>{reason}</li>}</For>
            </ul>
          </div>
        </Show>
      </div>
    </div>
  );
}
