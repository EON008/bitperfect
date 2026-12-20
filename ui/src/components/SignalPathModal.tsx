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

interface SignalPathModalProps {
  report: SignalPathReport;
  xrunCount: number;
  onClose: () => void;
}

export function SignalPathModal(props: SignalPathModalProps) {
  const tone = () => verdictTone(props.report.verdict);
  const reasons = () => verdictReasons(props.report);

  return (
    <div class="modal-backdrop" onClick={() => props.onClose()}>
      <div class="signal-popover" onClick={(e) => e.stopPropagation()}>
        <div class="signal-popover-head">
          <div class={`verdict-pill verdict-${tone()}`}>
            <span class="verdict-dot" />
            <span>{verdictTitle(props.report.verdict)}</span>
          </div>
          <button class="icon-btn" onClick={() => props.onClose()} title="Close">
            ✕
          </button>
        </div>

        <div class="signal-chain">
          <div class="signal-stage">
            <div class={`stage-node node-${props.report.source_lossless ? 'green' : 'amber'}`} />
            <div class="stage-body">
              <div class="stage-title">Source Stream</div>
              <div class="stage-meta mono">
                {props.report.source_codec} ({props.report.source_lossless ? 'Lossless' : 'Lossy'}) •{' '}
                {formatSampleRate(props.report.source_spec.sample_rate)} /{' '}
                {props.report.source_spec.valid_bits_per_sample}-bit •{' '}
                {formatChannelLabel(props.report.source_spec.channels)}
              </div>
              <div class="stage-sub">
                Transport:{' '}
                {props.report.transport_mode === 'CompressedRamPreload'
                  ? 'Compressed RAM Preload (Zero-Disk I/O)'
                  : 'Buffered Disk Streaming'}
              </div>
            </div>
          </div>

          <div class="signal-stage">
            <div
              class={`stage-node node-${
                props.report.format_adaptation === 'Direct'
                  ? 'green'
                  : props.report.format_adaptation === 'LossyToPcm'
                    ? 'amber'
                    : 'cyan'
              }`}
            />
            <div class="stage-body">
              <div class="stage-title">Sample Lane &amp; Alignment</div>
              <div class="stage-meta">{formatAdaptation(props.report.format_adaptation)}</div>
              <div class="stage-sub mono">
                Internal Container: {props.report.output_spec.sample_format} (
                {props.report.output_spec.valid_bits_per_sample}-bit valid)
              </div>
            </div>
          </div>

          <div class="signal-stage">
            <div class={`stage-node node-${props.report.volume_mode === 'LockedUnity' ? 'green' : 'cyan'}`} />
            <div class="stage-body">
              <div class="stage-title">Volume &amp; DSP Stage</div>
              <div class="stage-meta">{formatVolumeMode(props.report.volume_mode)}</div>
              <div class="stage-sub">
                {tone() === 'warn'
                  ? 'Fallback mixer / format adaptation active (see Signal Integrity Notes below)'
                  : 'No software gain, no EQ, no hidden resampler'}
              </div>
            </div>
          </div>

          <div class="signal-stage">
            <div
              class={`stage-node node-${
                props.report.output_backend === 'WasapiShared' ? 'amber' : 'green'
              }`}
            />
            <div class="stage-body">
              <div class="stage-title">Output Driver &amp; Endpoint</div>
              <div class="stage-meta">{formatOutputBackend(props.report.output_backend)}</div>
              <div class="stage-sub">{props.report.device_name}</div>
              <div class="stage-sub mono">
                Hardware Ring: {props.report.hardware_buffer_frames} frames •{' '}
                {formatSampleRate(props.report.output_spec.sample_rate)} • XRUNs: {props.xrunCount}
              </div>
            </div>
          </div>
        </div>

        <Show when={reasons().length > 0}>
          <div class="verdict-reasons">
            <div class="reasons-heading">Signal Integrity Notes</div>
            <ul>
              <For each={reasons()}>{(reason) => <li>{reason}</li>}</For>
            </ul>
          </div>
        </Show>
      </div>
    </div>
  );
}

