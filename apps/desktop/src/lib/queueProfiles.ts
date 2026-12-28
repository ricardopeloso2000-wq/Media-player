import type {
  ContextProfile,
  ContextProfileKeyType,
  PartialVideoModifiers,
  QueueItem,
} from '@floatplay/protocol';

/** Maximum number of total queue + recently played history items retained. */
export const MAX_QUEUE_ITEMS = 20;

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

/** Returns the first unplayed queue item excluding the currently active item, or `null`. */
export function findNextUnplayedQueueItem(
  items: readonly QueueItem[],
  activeItemId?: string | null,
): QueueItem | null {
  for (const item of items) {
    if (!item.played && item.id !== activeItemId) {
      return item;
    }
  }
  return null;
}

/** Splits queue items into active/unplayed `upcoming` order and newest-first `recentlyPlayed` history. */
export function partitionQueueItems(
  items: readonly QueueItem[],
  activeItemId?: string | null,
): { upcoming: QueueItem[]; recentlyPlayed: QueueItem[] } {
  const upcoming: QueueItem[] = [];
  const recentlyPlayed: QueueItem[] = [];
  for (const item of items) {
    if (item.played && item.id !== activeItemId) {
      recentlyPlayed.push(item);
    } else {
      upcoming.push(item);
    }
  }
  recentlyPlayed.sort((a, b) => {
    const aKey = a.lastPlayedAt ?? a.addedAt ?? '';
    const bKey = b.lastPlayedAt ?? b.addedAt ?? '';
    return bKey.localeCompare(aKey);
  });
  return { upcoming, recentlyPlayed };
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
