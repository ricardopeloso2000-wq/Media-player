import { FLOATPLAY_RPC_PORT, STREMIO_STREAM_PORT } from '@floatplay/protocol';

export type StreamKind = 'hls' | 'dash' | 'mp4' | 'mkv' | 'webm' | 'stremio';

export interface WebRequestHeaderLike {
  name: string;
  value?: string;
}

export interface StreamClassification {
  url: string;
  kind: StreamKind;
  score: number;
  contentType?: string;
}

export interface SniffedStream {
  tabId: number;
  url: string;
  kind: StreamKind;
  score: number;
  headers: Record<string, string>;
  contentType?: string;
  firstSeenAt: number;
  lastSeenAt: number;
}

const HEADER_CANONICAL_NAMES: Readonly<Record<string, string>> = {
  referer: 'Referer',
  cookie: 'Cookie',
  'user-agent': 'User-Agent',
  authorization: 'Authorization',
};

const YTDLP_PREFERRED_HOSTS = new Set([
  'youtube.com',
  'youtu.be',
  'twitch.tv',
  'vimeo.com',
  'dailymotion.com',
  'bilibili.com',
  'tiktok.com',
  'kick.com',
  'rumble.com',
  'nicovideo.jp',
]);

export const DRM_STREAMING_HOSTS = new Set([
  'netflix.com',
  'disneyplus.com',
  'primevideo.com',
  'max.com',
  'hbomax.com',
  'tv.apple.com',
  'hulu.com',
  'paramountplus.com',
  'peacocktv.com',
  'crunchyroll.com',
  'globoplay.globo.com',
  'starplus.com',
  'skyshowtime.com',
  'discoveryplus.com',
  'dazn.com',
]);

const SEGMENT_FILENAME_RE =
  /(?:^|[/_-])(?:init|seg|segment|chunk|frag|fragment|part|media)[_-]?\d*\.(?:mp4|m4s|m4a|cmfv|cmfa|ts)$/i;

const EXTENSION_PATTERNS: ReadonlyArray<{
  kind: Exclude<StreamKind, 'stremio'>;
  regex: RegExp;
  baseScore: number;
}> = [
  { kind: 'hls', regex: /\.m3u8(?:$|[?#])/i, baseScore: 100 },
  { kind: 'dash', regex: /\.mpd(?:$|[?#])/i, baseScore: 95 },
  { kind: 'mkv', regex: /\.mkv(?:$|[?#])/i, baseScore: 90 },
  { kind: 'mp4', regex: /\.mp4(?:$|[?#])/i, baseScore: 80 },
  { kind: 'webm', regex: /\.webm(?:$|[?#])/i, baseScore: 75 },
];

const CONTENT_TYPE_PATTERNS: ReadonlyArray<{
  kind: Exclude<StreamKind, 'stremio'>;
  match: (ct: string) => boolean;
  baseScore: number;
}> = [
  {
    kind: 'hls',
    match: (ct) =>
      ct.includes('application/vnd.apple.mpegurl') ||
      ct.includes('application/x-mpegurl') ||
      ct.includes('audio/mpegurl'),
    baseScore: 100,
  },
  {
    kind: 'dash',
    match: (ct) => ct.includes('application/dash+xml'),
    baseScore: 95,
  },
  {
    kind: 'mkv',
    match: (ct) => ct.includes('video/x-matroska') || ct.includes('application/x-matroska'),
    baseScore: 90,
  },
  {
    kind: 'mp4',
    match: (ct) => ct.includes('video/mp4'),
    baseScore: 80,
  },
  {
    kind: 'webm',
    match: (ct) => ct.includes('video/webm'),
    baseScore: 75,
  },
];

/**
 * Extracts playback-critical HTTP headers (`Referer`, `Cookie`, `User-Agent`, `Authorization`)
 * from `chrome.webRequest.onBeforeSendHeaders` header entries.
 */
export function extractPlaybackHeaders(
  rawHeaders?: ReadonlyArray<WebRequestHeaderLike>,
): Record<string, string> {
  if (!rawHeaders || rawHeaders.length === 0) {
    return {};
  }

  const out: Record<string, string> = {};
  for (const header of rawHeaders) {
    if (!header?.name || typeof header.value !== 'string') {
      continue;
    }
    const canonical = HEADER_CANONICAL_NAMES[header.name.toLowerCase()];
    if (!canonical) {
      continue;
    }
    const trimmed = header.value.trim();
    if (!trimmed) {
      continue;
    }
    if (canonical === 'Cookie' && out.Cookie) {
      out.Cookie = `${out.Cookie}; ${trimmed}`;
    } else {
      out[canonical] = trimmed;
    }
  }
  return out;
}

/** Returns `true` if the URL points to a domain best resolved by `yt-dlp` via page URL. */
export function isYtdlpPreferredSite(rawUrl: string): boolean {
  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return false;
  }

  const host = parsed.hostname.toLowerCase();
  for (const target of YTDLP_PREFERRED_HOSTS) {
    if (host === target || host.endsWith(`.${target}`)) {
      return true;
    }
  }
  return false;
}

const YOUTUBE_VIDEO_ID_RE = /^[A-Za-z0-9_-]{6,32}$/;

const TWITCH_NON_LIVE_SEGMENTS = new Set([
  'videos',
  'video',
  'clip',
  'clips',
  'directory',
  'settings',
  'u',
  'search',
  'downloads',
  'jobs',
  'turbo',
  'wallet',
  'inventory',
  'drops',
  'subscriptions',
  'friends',
  'messages',
  'activity',
  'p',
  'store',
  'team',
  'squad',
  'collections',
  'popout',
  'embed',
  'moderator',
]);

function isYouTubeHost(host: string): boolean {
  return (
    host === 'youtube.com' ||
    host.endsWith('.youtube.com') ||
    host === 'youtube-nocookie.com' ||
    host.endsWith('.youtube-nocookie.com')
  );
}

/**
 * Extracts the YouTube video ID from watch, shorts, live, embed, or `youtu.be` URLs,
 * or returns `null` for non-video pages (feeds, search, channels, non-YouTube URLs).
 */
export function extractYouTubeVideoId(rawUrl: string): string | null {
  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return null;
  }

  const protocol = parsed.protocol.toLowerCase();
  if (protocol !== 'http:' && protocol !== 'https:') {
    return null;
  }

  const host = parsed.hostname.toLowerCase();
  if (host === 'youtu.be') {
    const id = parsed.pathname.split('/').filter(Boolean)[0] ?? '';
    return YOUTUBE_VIDEO_ID_RE.test(id) ? id : null;
  }

  if (!isYouTubeHost(host)) {
    return null;
  }

  const path = parsed.pathname;
  if (path === '/watch' || path === '/watch/') {
    const id = parsed.searchParams.get('v')?.trim() ?? '';
    return YOUTUBE_VIDEO_ID_RE.test(id) ? id : null;
  }

  const match = path.match(/^\/(?:shorts|live|embed)\/([^/?#]+)/i);
  if (match?.[1] && YOUTUBE_VIDEO_ID_RE.test(match[1])) {
    return match[1];
  }

  return null;
}

/**
 * Returns `true` when the URL points to a Twitch live channel page (`twitch.tv/<channel>`),
 * excluding VODs, clips, directory, settings, user pages, and search routes.
 */
export function isTwitchLiveUrl(rawUrl: string): boolean {
  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return false;
  }

  const protocol = parsed.protocol.toLowerCase();
  if (protocol !== 'http:' && protocol !== 'https:') {
    return false;
  }

  const host = parsed.hostname.toLowerCase();
  if (host !== 'twitch.tv' && host !== 'www.twitch.tv' && host !== 'm.twitch.tv') {
    return false;
  }

  const segments = parsed.pathname
    .split('/')
    .filter(Boolean)
    .map((segment) => segment.toLowerCase());
  if (segments.length !== 1) {
    return false;
  }

  return !TWITCH_NON_LIVE_SEGMENTS.has(segments[0]!);
}

/**
 * Returns `true` when the URL represents a known live stream page (Twitch live channel
 * or YouTube `/live` route such as `/live/<id>`, `/@handle/live`, `/channel/.../live`, `/c/.../live`).
 */
export function isLiveStreamPageUrl(rawUrl: string): boolean {
  if (isTwitchLiveUrl(rawUrl)) {
    return true;
  }

  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return false;
  }

  const protocol = parsed.protocol.toLowerCase();
  if (protocol !== 'http:' && protocol !== 'https:') {
    return false;
  }

  const host = parsed.hostname.toLowerCase();
  if (!isYouTubeHost(host)) {
    return false;
  }

  const path = parsed.pathname.toLowerCase();
  return (
    /^\/live(?:\/[^/?#]+)?\/?$/.test(path) ||
    /^\/@[^/?#]+\/live\/?$/.test(path) ||
    /^\/channel\/[^/?#]+\/live\/?$/.test(path) ||
    /^\/c\/[^/?#]+\/live\/?$/.test(path) ||
    /^\/user\/[^/?#]+\/live\/?$/.test(path)
  );
}

/** Returns `true` when the URL is a specific YouTube VOD/short URL suitable for prefetching. */
export function isPrefetchableYouTubeUrl(rawUrl: string): boolean {
  if (isLiveStreamPageUrl(rawUrl)) {
    return false;
  }
  return extractYouTubeVideoId(rawUrl) !== null;
}

/**
 * Returns `true` when the URL belongs to a Widevine/PlayReady DRM streaming service that
 * should open inside FloatPlay's embedded WebView2 DRM player instead of `yt-dlp` / `libmpv`.
 */
export function isDrmStreamingSite(rawUrl: string): boolean {
  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return false;
  }

  const protocol = parsed.protocol.toLowerCase();
  if (protocol !== 'http:' && protocol !== 'https:') {
    return false;
  }

  const host = parsed.hostname.toLowerCase();
  for (const target of DRM_STREAMING_HOSTS) {
    if (host === target || host.endsWith(`.${target}`)) {
      return true;
    }
  }

  // Amazon Prime Video is also served under regional `amazon.*` storefront domains.
  if (
    /(?:^|\.)amazon\.[a-z.]{2,}$/i.test(host) &&
    (/(?:^|\/)gp\/video(?:\/|$)/i.test(parsed.pathname) ||
      /(?:^|\/)dp\/[A-Z0-9]+/i.test(parsed.pathname))
  ) {
    return true;
  }

  return false;
}

/** Returns `true` if a URL appears to be an MSE/DASH/HLS media chunk rather than a playable master URL. */
export function isLikelyMediaChunk(parsed: URL): boolean {
  const lowerPath = parsed.pathname.toLowerCase();
  const host = parsed.hostname.toLowerCase();

  // YouTube / Google Video MSE streaming segments are audio-less or chunked.
  if (host.endsWith('googlevideo.com') && lowerPath.includes('videoplayback')) {
    return true;
  }

  if (/\.(?:m4s|cmfv|cmfa|vtt|srt|ass|ssa|ttml)$/i.test(lowerPath)) {
    return true;
  }

  if (SEGMENT_FILENAME_RE.test(lowerPath)) {
    return true;
  }

  // Explicit byte-range segment query parameters used by segmented players.
  if (parsed.searchParams.has('sq') && parsed.searchParams.has('rn')) {
    return true;
  }

  return false;
}

/**
 * Classifies a network request URL (and optional `Content-Type`) as a playable stream candidate.
 * Returns `null` for non-media requests, MSE chunks, or FloatPlay's own local RPC traffic.
 */
export function classifyStreamUrl(
  rawUrl: string,
  contentType?: string,
  resourceType?: string,
): StreamClassification | null {
  if (!rawUrl || typeof rawUrl !== 'string') {
    return null;
  }

  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return null;
  }

  const protocol = parsed.protocol.toLowerCase();
  if (protocol !== 'http:' && protocol !== 'https:') {
    return null;
  }

  const host = parsed.hostname.toLowerCase();
  // Never sniff FloatPlay's own RPC server requests.
  if (
    (host === '127.0.0.1' || host === 'localhost') &&
    parsed.port === String(FLOATPLAY_RPC_PORT)
  ) {
    return null;
  }

  if (resourceType === 'image' || resourceType === 'stylesheet' || resourceType === 'font') {
    return null;
  }

  if (isLikelyMediaChunk(parsed)) {
    return null;
  }

  // Stremio Desktop local torrent streaming server (`http://127.0.0.1:11470/<hash>/<index>`).
  if (
    (host === '127.0.0.1' || host === 'localhost') &&
    parsed.port === String(STREMIO_STREAM_PORT)
  ) {
    const pathLower = parsed.pathname.toLowerCase();
    if (
      pathLower !== '/' &&
      !pathLower.startsWith('/stats') &&
      !pathLower.startsWith('/settings') &&
      !pathLower.startsWith('/subtitles') &&
      !pathLower.startsWith('/thumb') &&
      !pathLower.endsWith('.json')
    ) {
      return {
        url: rawUrl,
        kind: 'stremio',
        score: 98,
        ...(contentType ? { contentType } : {}),
      };
    }
  }

  const normalizedCt = contentType?.toLowerCase().split(';')[0]?.trim() ?? '';
  let detectedKind: StreamKind | null = null;
  let score = 0;

  for (const pattern of EXTENSION_PATTERNS) {
    if (pattern.regex.test(parsed.pathname) || pattern.regex.test(rawUrl)) {
      detectedKind = pattern.kind;
      score = pattern.baseScore;
      break;
    }
  }

  if (!detectedKind) {
    // Support CDN query indicators such as `?format=m3u8` or `?mime=video/mp4`.
    const formatParam = (
      parsed.searchParams.get('format') ??
      parsed.searchParams.get('type') ??
      parsed.searchParams.get('ext') ??
      ''
    ).toLowerCase();
    if (formatParam === 'm3u8' || formatParam === 'hls') {
      detectedKind = 'hls';
      score = 96;
    } else if (formatParam === 'mpd' || formatParam === 'dash') {
      detectedKind = 'dash';
      score = 92;
    }
  }

  if (!detectedKind && normalizedCt) {
    for (const ctPattern of CONTENT_TYPE_PATTERNS) {
      if (ctPattern.match(normalizedCt)) {
        detectedKind = ctPattern.kind;
        score = ctPattern.baseScore;
        break;
      }
    }
  }

  if (!detectedKind) {
    return null;
  }

  if (detectedKind === 'hls') {
    const lowerUrl = rawUrl.toLowerCase();
    if (/(?:master|playlist|manifest|index)\.m3u8/i.test(lowerUrl)) {
      score += 15;
    } else if (/(?:chunklist|_\d{3,4}p|\b\d{3,4}p)\.m3u8/i.test(lowerUrl)) {
      score -= 10;
    }
  }

  return {
    url: rawUrl,
    kind: detectedKind,
    score,
    ...(normalizedCt ? { contentType: normalizedCt } : {}),
  };
}

/**
 * Bounded per-tab ring buffer retaining the highest-value sniffed media stream URLs
 * alongside their captured playback headers (`Referer`, `Cookie`, `User-Agent`, `Authorization`).
 */
export class TabStreamRingBuffer {
  private readonly maxPerTab: number;
  private readonly tabs = new Map<number, SniffedStream[]>();

  constructor(maxPerTab = 25) {
    this.maxPerTab = Math.max(1, maxPerTab);
  }

  record(
    tabId: number,
    classification: StreamClassification,
    headers: Record<string, string>,
    now = Date.now(),
  ): SniffedStream | null {
    if (!Number.isInteger(tabId) || tabId < 0) {
      return null;
    }

    const headerBonus =
      (headers.Cookie ? 5 : 0) +
      (headers.Authorization ? 5 : 0) +
      (headers.Referer ? 3 : 0);
    const effectiveScore = classification.score + headerBonus;

    let list = this.tabs.get(tabId);
    if (!list) {
      list = [];
      this.tabs.set(tabId, list);
    }

    const existing = list.find((item) => item.url === classification.url);
    if (existing) {
      existing.lastSeenAt = now;
      existing.score = Math.max(existing.score, effectiveScore);
      if (classification.contentType && !existing.contentType) {
        existing.contentType = classification.contentType;
      }
      existing.headers = { ...existing.headers, ...headers };
      return existing;
    }

    const entry: SniffedStream = {
      tabId,
      url: classification.url,
      kind: classification.kind,
      score: effectiveScore,
      headers: { ...headers },
      ...(classification.contentType ? { contentType: classification.contentType } : {}),
      firstSeenAt: now,
      lastSeenAt: now,
    };

    if (list.length >= this.maxPerTab) {
      // Evict the lowest-scoring oldest item so master HLS/DASH playlists stay pinned.
      let evictIndex = 0;
      for (let i = 1; i < list.length; i++) {
        const candidate = list[i]!;
        const worst = list[evictIndex]!;
        if (
          candidate.score < worst.score ||
          (candidate.score === worst.score && candidate.lastSeenAt < worst.lastSeenAt)
        ) {
          evictIndex = i;
        }
      }
      list.splice(evictIndex, 1);
    }

    list.push(entry);
    return entry;
  }

  getStreams(tabId: number): SniffedStream[] {
    const list = this.tabs.get(tabId);
    if (!list || list.length === 0) {
      return [];
    }
    return [...list].sort((a, b) => {
      if (b.score !== a.score) {
        return b.score - a.score;
      }
      return b.lastSeenAt - a.lastSeenAt;
    });
  }

  getBestStream(tabId: number, videoSrcHint?: string): SniffedStream | null {
    const streams = this.getStreams(tabId);
    if (streams.length === 0) {
      return null;
    }

    if (videoSrcHint && /^https?:\/\//i.test(videoSrcHint)) {
      const exact = streams.find((s) => s.url === videoSrcHint);
      if (exact) {
        return exact;
      }
    }

    return streams[0] ?? null;
  }

  clearTab(tabId: number): void {
    this.tabs.delete(tabId);
  }

  clearAll(): void {
    this.tabs.clear();
  }
}
