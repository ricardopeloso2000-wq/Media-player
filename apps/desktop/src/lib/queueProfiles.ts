import { isValidHttpThumbnailUrl } from '@floatplay/protocol';
import type {
  ContextProfile,
  ContextProfileKeyType,
  PartialVideoModifiers,
  QueueItem,
} from '@floatplay/protocol';

/** Maximum number of total queue + recently played history items retained. */
export const MAX_QUEUE_ITEMS = 20;

const GENERIC_QUEUE_TITLES = new Set([
  'youtube',
  'twitch',
  'vimeo',
  'stremio',
  'stremio - freedom to stream',
  'freedom to stream',
  'untitled',
  'watch',
  'video',
  'new tab',
  'loading...',
  'loading…',
  'loading',
  'home',
]);

const RAW_URL_TITLE_RE = /^(?:https?:\/\/|file:\/\/|www\.)/i;
const YOUTUBE_VIDEO_ID_RE = /^[A-Za-z0-9_-]{11}$/;
const IMDB_TT_ID_RE = /^tt\d+$/i;

function safeDecodeURIComponent(value: string): string {
  try {
    return decodeURIComponent(value);
  } catch {
    return value;
  }
}

function stripFileExtension(fileName: string): string {
  const dotIdx = fileName.lastIndexOf('.');
  return dotIdx > 0 ? fileName.slice(0, dotIdx) : fileName;
}

function isStremioQueueItem(item: Pick<QueueItem, 'payload'>): boolean {
  if (item.payload.imdbId?.trim()) {
    return true;
  }
  if (item.payload.sourceOrigin?.toLowerCase().includes('stremio')) {
    return true;
  }
  try {
    const parsed = new URL(item.payload.url.trim());
    return (
      (parsed.hostname === '127.0.0.1' || parsed.hostname === 'localhost') &&
      parsed.port === '11470'
    );
  } catch {
    return false;
  }
}

function parseYouTubeUrlInfo(
  rawUrl: string,
): { isYouTubeWatchLike: boolean; videoId: string | null } {
  try {
    const parsed = new URL(rawUrl.trim());
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
      return { isYouTubeWatchLike: false, videoId: null };
    }
    const host = parsed.hostname.toLowerCase().replace(/^www\./, '');
    const segments = parsed.pathname.split('/').filter(Boolean);

    if (host === 'youtu.be') {
      const candidate = segments[0] ?? '';
      return {
        isYouTubeWatchLike: true,
        videoId: YOUTUBE_VIDEO_ID_RE.test(candidate) ? candidate : null,
      };
    }

    if (
      host === 'youtube.com' ||
      host.endsWith('.youtube.com') ||
      host === 'youtube-nocookie.com' ||
      host.endsWith('.youtube-nocookie.com')
    ) {
      const first = (segments[0] ?? '').toLowerCase();
      if (first === 'watch') {
        const v = parsed.searchParams.get('v')?.trim() ?? '';
        return {
          isYouTubeWatchLike: true,
          videoId: YOUTUBE_VIDEO_ID_RE.test(v) ? v : null,
        };
      }
      if (first === 'shorts' || first === 'embed' || first === 'live') {
        const candidate = segments[1] ?? '';
        return {
          isYouTubeWatchLike: true,
          videoId: YOUTUBE_VIDEO_ID_RE.test(candidate) ? candidate : null,
        };
      }
    }
  } catch {
    // Ignore malformed URLs.
  }
  return { isYouTubeWatchLike: false, videoId: null };
}

function getNormalizedImdbTtId(item: Pick<QueueItem, 'payload'>): string | null {
  const raw = item.payload.imdbId?.trim();
  if (!raw || !IMDB_TT_ID_RE.test(raw)) {
    return null;
  }
  return raw.toLowerCase();
}

function hasValidEpisodeNumbers(
  payload: QueueItem['payload'],
): payload is QueueItem['payload'] & { season: number; episode: number } {
  return (
    typeof payload.season === 'number' &&
    Number.isInteger(payload.season) &&
    payload.season >= 0 &&
    typeof payload.episode === 'number' &&
    Number.isInteger(payload.episode) &&
    payload.episode >= 0
  );
}

function isPlaceholderQueueTitle(title: string, item: Pick<QueueItem, 'payload'>): boolean {
  const normalized = title.trim().toLowerCase();
  if (!normalized) return true;
  if (GENERIC_QUEUE_TITLES.has(normalized)) return true;
  if (RAW_URL_TITLE_RE.test(title.trim())) return true;
  if (/^\d+$/.test(normalized)) {
    if (isStremioQueueItem(item)) return true;
    try {
      const parsed = new URL(item.payload.url.trim());
      const lastSeg = parsed.pathname.split('/').filter(Boolean).pop();
      if (lastSeg === normalized) return true;
    } catch {
      // Ignore malformed URLs.
    }
  }
  return false;
}

/** Derives a deterministic fallback thumbnail URL for a queue item when none is stored or valid. */
export function deriveFallbackQueueThumbnailUrl(
  item: Pick<QueueItem, 'thumbnailUrl' | 'payload'>,
): string | null {
  if (isValidHttpThumbnailUrl(item.thumbnailUrl)) {
    return item.thumbnailUrl;
  }
  const yt = parseYouTubeUrlInfo(item.payload.url);
  if (yt.videoId) {
    return `https://i.ytimg.com/vi/${yt.videoId}/mqdefault.jpg`;
  }
  const imdbId = getNormalizedImdbTtId(item);
  if (imdbId) {
    if (hasValidEpisodeNumbers(item.payload)) {
      return `https://episodes.metahub.space/${imdbId}/${item.payload.season}/${item.payload.episode}/w780.jpg`;
    }
    return `https://images.metahub.space/background/medium/${imdbId}/img`;
  }
  return null;
}

/** Derives the Metahub series/movie backdrop fallback URL for a Stremio IMDb item. */
export function deriveStremioBackdropFallbackUrl(
  item: Pick<QueueItem, 'payload'>,
): string | null {
  const imdbId = getNormalizedImdbTtId(item);
  if (!imdbId) {
    return null;
  }
  return `https://images.metahub.space/background/medium/${imdbId}/img`;
}

/** Formats a queue item's display label with clean fallbacks when untitled or placeholder-titled. */
export function formatQueueItemTitle(item: QueueItem): string {
  const title = item.payload.title?.trim();
  if (title && !isPlaceholderQueueTitle(title, item)) {
    return title;
  }
  const url = item.payload.url.trim();
  const imdbId = item.payload.imdbId?.trim();
  if (imdbId) {
    if (hasValidEpisodeNumbers(item.payload)) {
      const sPad = String(item.payload.season).padStart(2, '0');
      const ePad = String(item.payload.episode).padStart(2, '0');
      return `${imdbId} · S${sPad}E${ePad}`;
    }
    return imdbId;
  }
  const yt = parseYouTubeUrlInfo(url);
  if (yt.isYouTubeWatchLike) {
    return yt.videoId ? `YouTube · ${yt.videoId}` : 'YouTube video';
  }
  try {
    const parsed = new URL(url);
    const lastSeg = parsed.pathname.split('/').filter(Boolean).pop();
    if (parsed.protocol === 'file:') {
      if (lastSeg) {
        const decoded = safeDecodeURIComponent(lastSeg);
        return stripFileExtension(decoded) || decoded;
      }
      return 'Local Media';
    }
    const host = parsed.hostname.replace(/^www\./i, '');
    if (lastSeg) {
      const decoded = safeDecodeURIComponent(lastSeg);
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
