import type {
  ContextProfile,
  ContextProfileKeyType,
  PartialVideoModifiers,
  QueueItem,
  SleepTimerAction,
  SleepTimerStateDto,
} from '@floatplay/protocol';

/** Preset countdown durations surfaced as quick chips in the Sleep Timer panel. */
export const SLEEP_TIMER_PRESET_MINUTES = [15, 30, 45, 60] as const;

/** Action options presented in the Sleep Timer selector. */
export const SLEEP_TIMER_ACTION_OPTIONS: ReadonlyArray<{
  id: SleepTimerAction;
  label: string;
}> = [
  { id: 'pause', label: 'Pause' },
  { id: 'stop', label: 'Stop' },
  { id: 'minimize', label: 'Minimize' },
  { id: 'close_app', label: 'Close App' },
];

/** Formats a queue item's display label with fallback to hostname/path when untitled. */
export function formatQueueItemTitle(item: QueueItem): string {
  const title = item.payload.title?.trim();
  if (title) {
    return title;
  }
  const url = item.payload.url.trim();
  try {
    const parsed = new URL(url);
    const host = parsed.hostname.replace(/^www\./i, '');
    const lastSeg = parsed.pathname.split('/').filter(Boolean).pop();
    if (lastSeg) {
      const decoded = decodeURIComponent(lastSeg);
      return host ? `${decoded} · ${host}` : decoded;
    }
    return host || url;
  } catch {
    return url || 'Untitled item';
  }
}

/** Formats optional duration in seconds into `M:SS` or `H:MM:SS`. */
export function formatDurationCompact(sec?: number | null): string | null {
  if (sec === undefined || sec === null || !Number.isFinite(sec) || sec <= 0) {
    return null;
  }
  const total = Math.floor(sec);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  if (h > 0) {
    return `${h}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`;
  }
  return `${m}:${String(s).padStart(2, '0')}`;
}

/** Counts unplayed queue items excluding the currently active item when present. */
export function countUpcomingQueueItems(
  items: readonly QueueItem[],
  activeItemId?: string | null,
): number {
  let count = 0;
  for (const item of items) {
    if (!item.played && item.id !== activeItemId) {
      count += 1;
    }
  }
  return count;
}

/** Computes a target reorder index from a relative offset (`-1` up, `+1` down), or `null` if no move is valid. */
export function computeMovedIndex(
  length: number,
  fromIndex: number,
  delta: number,
): number | null {
  if (length <= 1 || fromIndex < 0 || fromIndex >= length || delta === 0) {
    return null;
  }
  const target = Math.max(0, Math.min(length - 1, fromIndex + delta));
  return target === fromIndex ? null : target;
}

/** Returns concise modifier summary badges for a saved `ContextProfile`. */
export function summarizeProfileModifiers(modifiers: PartialVideoModifiers): string[] {
  const chips: string[] = [];
  if (modifiers.speed !== undefined && Math.abs(modifiers.speed - 1.0) > 0.01) {
    chips.push(`${Number(modifiers.speed.toFixed(2))}×`);
  }
  if (modifiers.silenceSkip?.enabled) {
    chips.push('Silence Skip');
  }
  if (modifiers.shaderPreset && modifiers.shaderPreset !== 'none') {
    chips.push(modifiers.shaderPreset.toUpperCase());
  }
  if (modifiers.audio?.nightMode) {
    chips.push('Night Mode');
  }
  if (modifiers.audio?.eqBandsDb?.some((b) => Math.abs(b) > 0.1)) {
    chips.push('EQ');
  }
  if (modifiers.crop) {
    chips.push(modifiers.crop === 'auto' ? 'Auto Crop' : 'Crop');
  }
  if (modifiers.aspectOverride && modifiers.aspectOverride !== 'auto') {
    chips.push(modifiers.aspectOverride);
  }
  if (modifiers.deband) {
    chips.push('Deband');
  }
  if (modifiers.subtitle) {
    const sub = modifiers.subtitle;
    if (
      (sub.scale !== undefined && Math.abs(sub.scale - 1.0) > 0.02) ||
      (sub.bgOpacity !== undefined && sub.bgOpacity > 0.02) ||
      (sub.pos !== undefined && Math.abs(sub.pos - 100) > 1) ||
      sub.autoScalePip === false
    ) {
      chips.push('Sub Style');
    }
  }
  if (modifiers.color) {
    const c = modifiers.color;
    const hasColor = [c.brightness, c.contrast, c.saturation, c.gamma, c.hue].some(
      (v) => v !== undefined && Math.abs(v) > 0.1,
    );
    if (hasColor) {
      chips.push('Color');
    }
  }
  return chips;
}

/** Formats a `ContextProfileKeyType` label for compact badges. */
export function formatProfileKeyTypeLabel(keyType: ContextProfileKeyType): string {
  switch (keyType) {
    case 'imdb':
      return 'Title';
    case 'domain':
      return 'Site';
    case 'preset':
      return 'Preset';
  }
}

/** Sorts profiles cleanly for display: `imdb` first, then `domain`, then `preset`, alphabetically inside each group. */
export function sortContextProfiles(
  profiles: readonly ContextProfile[],
): ContextProfile[] {
  const rank = (k: ContextProfileKeyType): number => {
    switch (k) {
      case 'imdb':
        return 0;
      case 'domain':
        return 1;
      case 'preset':
        return 2;
    }
  };
  return [...profiles].sort((a, b) => {
    const rDiff = rank(a.keyType) - rank(b.keyType);
    if (rDiff !== 0) return rDiff;
    return a.name.localeCompare(b.name);
  });
}

/** Formats remaining countdown seconds as compact badge text (`14m`, `1h 5m`, `0:42`). */
export function formatSleepCountdown(remainingSec?: number | null): string {
  if (remainingSec === undefined || remainingSec === null || !Number.isFinite(remainingSec)) {
    return '0:00';
  }
  const sec = Math.max(0, Math.ceil(remainingSec));
  if (sec < 60) {
    return `0:${String(sec).padStart(2, '0')}`;
  }
  const mins = Math.floor(sec / 60);
  const remS = sec % 60;
  if (mins >= 60) {
    const h = Math.floor(mins / 60);
    const m = mins % 60;
    return m > 0 ? `${h}h ${m}m` : `${h}h`;
  }
  return remS > 0 && mins < 10 ? `${mins}:${String(remS).padStart(2, '0')}` : `${mins}m`;
}

/** Builds a concise label for the compact HUD sleep timer pill. */
export function formatSleepTimerBadge(state: SleepTimerStateDto): string | null {
  if (state.mode === 'off') {
    return null;
  }
  if (state.fadingOut) {
    return `Fade ${Math.max(0, Math.ceil(state.remainingSec ?? 0))}s`;
  }
  if (state.mode === 'end_of_episode') {
    return 'After ep';
  }
  return formatSleepCountdown(state.remainingSec);
}

/** Parses custom sleep timer minutes input safely (`1..=1440`), returning seconds or `null`. */
export function parseCustomSleepMinutes(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const num = Number(trimmed);
  if (!Number.isFinite(num) || num <= 0) {
    return null;
  }
  const mins = Math.min(1440, Math.max(1, Math.round(num)));
  return mins * 60;
}

/** Checks whether a user-entered queue URL is a valid HTTP(S) or stream URL. */
export function isQueueableUrl(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed) return false;
  try {
    const parsed = new URL(trimmed);
    return ['http:', 'https:', 'rtsp:', 'rtmp:', 'rtmps:', 'file:'].includes(
      parsed.protocol.toLowerCase(),
    );
  } catch {
    return false;
  }
}
