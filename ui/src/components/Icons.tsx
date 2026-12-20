interface IconProps {
  size?: number;
  class?: string;
}

const baseProps = (size = 15, cls?: string) => ({
  width: size,
  height: size,
  viewBox: '0 0 16 16',
  fill: 'none',
  stroke: 'currentColor',
  'stroke-width': 1.4,
  'stroke-linecap': 'round' as const,
  'stroke-linejoin': 'round' as const,
  class: cls,
  'aria-hidden': true as const,
});

export function BrandMarkIcon(props: IconProps) {
  const s = () => props.size ?? 22;
  return (
    <svg
      width={s()}
      height={s()}
      viewBox="0 0 24 24"
      fill="none"
      class={props.class}
      aria-hidden="true"
    >
      <circle cx="12" cy="12" r="9.5" stroke="currentColor" stroke-width="1.25" stroke-opacity="0.32" />
      <circle cx="12" cy="12" r="5.5" stroke="currentColor" stroke-width="1.25" stroke-opacity="0.68" />
      <circle cx="12" cy="12" r="2" fill="currentColor" />
    </svg>
  );
}

export function DiscIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size, props.class)}>
      <circle cx="8" cy="8" r="6" />
      <circle cx="8" cy="8" r="1.5" />
    </svg>
  );
}

export function SearchIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size, props.class)}>
      <circle cx="7" cy="7" r="4.5" />
      <path d="M10.5 10.5L13.5 13.5" />
    </svg>
  );
}

export function PlayIcon(props: IconProps) {
  const s = () => props.size ?? 14;
  return (
    <svg
      width={s()}
      height={s()}
      viewBox="0 0 16 16"
      fill="currentColor"
      class={props.class}
      aria-hidden="true"
    >
      <path d="M4.5 2.8v10.4L13 8 4.5 2.8z" />
    </svg>
  );
}

export function PauseIcon(props: IconProps) {
  const s = () => props.size ?? 14;
  return (
    <svg
      width={s()}
      height={s()}
      viewBox="0 0 16 16"
      fill="currentColor"
      class={props.class}
      aria-hidden="true"
    >
      <rect x="4" y="3" width="2.8" height="10" rx="0.6" />
      <rect x="9.2" y="3" width="2.8" height="10" rx="0.6" />
    </svg>
  );
}

export function StopIcon(props: IconProps) {
  const s = () => props.size ?? 12;
  return (
    <svg
      width={s()}
      height={s()}
      viewBox="0 0 16 16"
      fill="currentColor"
      class={props.class}
      aria-hidden="true"
    >
      <rect x="3.5" y="3.5" width="9" height="9" rx="1" />
    </svg>
  );
}

export function PrevIcon(props: IconProps) {
  const s = () => props.size ?? 14;
  return (
    <svg
      width={s()}
      height={s()}
      viewBox="0 0 16 16"
      fill="currentColor"
      class={props.class}
      aria-hidden="true"
    >
      <rect x="2.8" y="3.2" width="1.6" height="9.6" rx="0.4" />
      <path d="M12.6 3.2v9.6L5.4 8l7.2-4.8z" />
    </svg>
  );
}

export function NextIcon(props: IconProps) {
  const s = () => props.size ?? 14;
  return (
    <svg
      width={s()}
      height={s()}
      viewBox="0 0 16 16"
      fill="currentColor"
      class={props.class}
      aria-hidden="true"
    >
      <rect x="11.6" y="3.2" width="1.6" height="9.6" rx="0.4" />
      <path d="M3.4 3.2v9.6L10.6 8 3.4 3.2z" />
    </svg>
  );
}

export function FileAudioIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 14, props.class)}>
      <path d="M9.5 2H4.2A1.2 1.2 0 0 0 3 3.2v9.6A1.2 1.2 0 0 0 4.2 14h7.6a1.2 1.2 0 0 0 1.2-1.2V5.5L9.5 2z" />
      <path d="M9.2 2v3.8H13" />
      <path d="M6.2 10.6h3.6" />
    </svg>
  );
}

export function FolderIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size, props.class)}>
      <path d="M2 4.2A1.2 1.2 0 0 1 3.2 3h3l1.3 1.6h5.3A1.2 1.2 0 0 1 14 5.8v6a1.2 1.2 0 0 1-1.2 1.2H3.2A1.2 1.2 0 0 1 2 11.8V4.2z" />
    </svg>
  );
}

export function LockIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 12, props.class)}>
      <rect x="3.5" y="7" width="9" height="6.2" rx="1.2" />
      <path d="M5.5 7V5a2.5 2.5 0 0 1 5 0v2" />
    </svg>
  );
}

export function CloseIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 13, props.class)}>
      <path d="M4 4l8 8M12 4l-8 8" />
    </svg>
  );
}

export function ArrowLeftIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 14, props.class)}>
      <path d="M13 8H3.5M7 4.2L3.2 8 7 11.8" />
    </svg>
  );
}

export function ArrowUpIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 12, props.class)}>
      <path d="M8 12.5V3.5M4.5 7L8 3.5 11.5 7" />
    </svg>
  );
}

export function ArrowDownIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 12, props.class)}>
      <path d="M8 3.5v9M4.5 9L8 12.5 11.5 9" />
    </svg>
  );
}

export function ChevronDownIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 12, props.class)}>
      <path d="M4 6l4 4 4-4" />
    </svg>
  );
}

export function ChevronRightIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 12, props.class)}>
      <path d="M6 4l4 4-4 4" />
    </svg>
  );
}

export function PlusIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 13, props.class)}>
      <path d="M8 3.2v9.6M3.2 8h9.6" />
    </svg>
  );
}

export function QueueIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 14, props.class)}>
      <path d="M2.5 4h11M2.5 8h8M2.5 12h6M11.5 10.5l2.2 1.5-2.2 1.5v-3z" />
    </svg>
  );
}

export function AlbumsNavIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 14, props.class)}>
      <rect x="2.5" y="2.5" width="4.5" height="4.5" rx="0.8" />
      <rect x="9" y="2.5" width="4.5" height="4.5" rx="0.8" />
      <rect x="2.5" y="9" width="4.5" height="4.5" rx="0.8" />
      <rect x="9" y="9" width="4.5" height="4.5" rx="0.8" />
    </svg>
  );
}

export function ArtistsNavIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 14, props.class)}>
      <circle cx="8" cy="5.5" r="2.5" />
      <path d="M3.2 13.2c.6-2.4 2.4-3.7 4.8-3.7s4.2 1.3 4.8 3.7" />
    </svg>
  );
}

export function TracksNavIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 14, props.class)}>
      <path d="M6.5 11.5V4l6-1.2v7.2" />
      <circle cx="4.8" cy="11.8" r="1.7" />
      <circle cx="10.8" cy="10.3" r="1.7" />
    </svg>
  );
}

export function PlaylistNavIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 14, props.class)}>
      <path d="M2.5 4h11M2.5 7.5h11M2.5 11h7" />
    </svg>
  );
}

export function SlidersNavIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 14, props.class)}>
      <path d="M2.5 4.5h3M8.5 4.5h5M2.5 8h7M12.5 8h1M2.5 11.5h2M7.5 11.5h6" />
      <circle cx="7" cy="4.5" r="1.5" />
      <circle cx="11" cy="8" r="1.5" />
      <circle cx="6" cy="11.5" r="1.5" />
    </svg>
  );
}

export function RefreshIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 13, props.class)}>
      <path d="M13 8a5 5 0 1 1-1.2-3.2L13 6" />
      <path d="M13 2.5V6H9.5" />
    </svg>
  );
}

export function SettingsGearIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 15, props.class)}>
      <circle cx="8" cy="8" r="2.1" />
      <path d="M8 2v1.4M8 12.6V14M2 8h1.4M12.6 8H14M3.76 3.76l1 1M11.24 11.24l1 1M12.24 3.76l-1 1M4.76 11.24l-1 1" />
    </svg>
  );
}

export function SpeakerIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 15, props.class)}>
      <rect x="3.5" y="2" width="9" height="12" rx="1.6" />
      <circle cx="8" cy="9.4" r="2.3" />
      <circle cx="8" cy="4.8" r="0.6" fill="currentColor" stroke="none" />
    </svg>
  );
}

export function VolumeIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 15, props.class)}>
      <path d="M2.5 6.4h2.6L8.4 3.6v8.8L5.1 9.6H2.5V6.4z" />
      <path d="M10.8 5.8a3.2 3.2 0 0 1 0 4.4M12.6 4.1a5.5 5.5 0 0 1 0 7.8" />
    </svg>
  );
}

export function TrayIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 14, props.class)}>
      <rect x="2.2" y="3" width="11.6" height="10" rx="1.5" />
      <rect x="8.2" y="7.8" width="3.8" height="3.2" rx="0.5" fill="currentColor" stroke="none" />
    </svg>
  );
}

export function FilePlusIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 14, props.class)}>
      <path d="M7.5 11.5V4l4.5-1v6.2" />
      <circle cx="5.8" cy="11.8" r="1.6" />
      <path d="M12.2 11v3M10.7 12.5h3" />
    </svg>
  );
}

export function BarsIcon(props: IconProps) {
  const s = () => props.size ?? 13;
  return (
    <svg
      width={s()}
      height={s()}
      viewBox="0 0 16 16"
      fill="currentColor"
      class={props.class}
      aria-hidden="true"
    >
      <rect x="2.5" y="7" width="2" height="6" rx="1" />
      <rect x="7" y="3" width="2" height="10" rx="1" />
      <rect x="11.5" y="5.5" width="2" height="7.5" rx="1" />
    </svg>
  );
}

export function CheckIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 13, props.class)}>
      <path d="M3.2 8.2l3.1 3.1 6.5-6.6" />
    </svg>
  );
}

export function ShuffleIcon(props: IconProps) {
  return (
    <svg {...baseProps(props.size ?? 15, props.class)}>
      <path d="M2 4.5h2.4c1.3 0 2.1.6 2.9 1.9l1.4 2.2c.8 1.3 1.6 1.9 2.9 1.9H14" />
      <path d="M11.8 8.5l2.2 2-2.2 2" />
      <path d="M2 11.5h2.4c1.1 0 1.8-.4 2.4-1.3" />
      <path d="M9.2 6.8c.6-.9 1.3-1.3 2.4-1.3H14" />
      <path d="M11.8 3.5l2.2 2-2.2 2" />
    </svg>
  );
}
