import type {
  FormatAdaptation,
  OutputBackendInfo,
  PlaybackState,
  SignalPathReport,
  SignalVerdict,
  UiError,
  VolumeMode,
} from '../types';

export function formatDurationSeconds(totalSeconds: number): string {
  if (!Number.isFinite(totalSeconds) || totalSeconds < 0) return '0:00';
  const whole = Math.floor(totalSeconds);
  const hours = Math.floor(whole / 3600);
  const mins = Math.floor((whole % 3600) / 60);
  const secs = whole % 60;
  if (hours > 0) {
    return `${hours}:${String(mins).padStart(2, '0')}:${String(secs).padStart(2, '0')}`;
  }
  return `${mins}:${String(secs).padStart(2, '0')}`;
}

export function formatDurationMs(ms: number): string {
  return formatDurationSeconds(ms / 1000);
}

export function formatSampleRate(hz: number): string {
  if (!hz) return '—';
  const khz = hz / 1000;
  return Number.isInteger(khz) ? `${khz} kHz` : `${khz.toFixed(1)} kHz`;
}

export function formatChannelLabel(ch: number): string {
  switch (ch) {
    case 1:
      return 'Mono';
    case 2:
      return '2.0 Stereo';
    case 6:
      return '5.1 Surround';
    case 8:
      return '7.1 Surround';
    default:
      return `${ch} ch`;
  }
}

export function formatOutputBackend(backend: OutputBackendInfo): string {
  switch (backend) {
    case 'WasapiExclusiveEvent':
      return 'WASAPI Exclusive (Event)';
    case 'WasapiExclusivePoll':
      return 'WASAPI Exclusive (Poll)';
    case 'WasapiShared':
      return 'WASAPI Shared (OS Mixer)';
    case 'AsioNative':
      return 'ASIO Native';
    case 'MockCapture':
      return 'Diagnostic Capture';
  }
}

export function formatAdaptation(adapt: FormatAdaptation): string {
  if (adapt === 'Direct') return 'Direct Native Bit-Exact';
  if (adapt === 'DoP24') return 'DoP v1.1 (0x05/0xFA Encapsulation)';
  if (adapt === 'LossyToPcm') return 'Lossy Codec Decode to PCM';
  if ('ZeroPadded' in adapt) {
    return `MSB-Aligned Zero-Pad (${adapt.ZeroPadded.from_bits}-bit -> ${adapt.ZeroPadded.to_container_bits}-bit container)`;
  }
  return 'Unknown';
}

export function formatVolumeMode(vm: VolumeMode): string {
  if (vm === 'LockedUnity') return 'Unity 0.0 dB (DSP Volume Bypassed)';
  return `Hardware Endpoint (${vm.HardwareEndpointDb.toFixed(1)} dB)`;
}

export function verdictTone(verdict: SignalVerdict | undefined): 'bitperfect' | 'zero-pad' | 'warn' | 'idle' {
  if (!verdict) return 'idle';
  if (verdict === 'BitPerfect') return 'bitperfect';
  if (verdict === 'LosslessZeroPadded') return 'zero-pad';
  return 'warn';
}

export function verdictTitle(verdict: SignalVerdict | undefined): string {
  if (!verdict) return 'Idle';
  if (verdict === 'BitPerfect') return 'Bit-Perfect';
  if (verdict === 'LosslessZeroPadded') return 'Bit-Identical (Zero-Padded)';
  return 'Non-Bit-Perfect';
}

export function verdictReasons(report: SignalPathReport | null | undefined): string[] {
  if (!report) return [];
  if (typeof report.verdict === 'object' && 'NonBitPerfect' in report.verdict) {
    return report.verdict.NonBitPerfect.reasons;
  }
  return [];
}

export function playbackStateLabel(state: PlaybackState): string {
  switch (state) {
    case 'Stopped':
      return 'Stopped';
    case 'Loading':
      return 'Loading…';
    case 'Playing':
      return 'Playing';
    case 'PausedLocked':
      return 'Paused (DAC Locked)';
    case 'PausedReleased':
      return 'Paused (DAC Released)';
    case 'Reconfiguring':
      return 'Clock Switch…';
    case 'DeviceLost':
      return 'Device Lost';
    case 'Error':
      return 'Error';
  }
}

export function parseUiError(err: unknown): UiError {
  if (typeof err === 'object' && err !== null && 'message' in err) {
    const obj = err as Partial<UiError>;
    return {
      code: obj.code ?? 'ERROR',
      message: obj.message ?? 'Operation failed',
      hint: obj.hint ?? null,
    };
  }
  return {
    code: 'ERROR',
    message: typeof err === 'string' ? err : 'Unexpected error occurred',
    hint: null,
  };
}

