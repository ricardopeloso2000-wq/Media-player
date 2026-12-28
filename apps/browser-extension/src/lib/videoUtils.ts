import { isValidHttpThumbnailUrl, type SubtitleInput } from '@floatplay/protocol';
import { extractYouTubeVideoId, isLiveStreamPageUrl } from './sniffer.ts';

export const MIN_VIDEO_WIDTH = 160;
export const MIN_VIDEO_HEIGHT = 100;

/** Returns `true` when a `<video>` bounding rect meets the minimum size for overlay pill injection. */
export function isEligibleVideoSize(width: number, height: number): boolean {
  return (
    Number.isFinite(width) &&
    Number.isFinite(height) &&
    width >= MIN_VIDEO_WIDTH &&
    height >= MIN_VIDEO_HEIGHT
  );
}

/** Extracts HTTP(S) subtitle tracks from `<video>` `<track>` elements. */
export function extractVideoTrackSubtitles(video: HTMLVideoElement, baseUrl?: string): SubtitleInput[] {
  const out: SubtitleInput[] = [];
  const seen = new Set<string>();

  for (const track of video.querySelectorAll('track')) {
    const kind = (track.getAttribute('kind') ?? track.kind ?? '').toLowerCase();
    if (kind && kind !== 'subtitles' && kind !== 'captions') {
      continue;
    }
    const rawSrc = track.getAttribute('src') ?? track.src;
    if (!rawSrc) {
      continue;
    }
    let resolved: string;
    try {
      resolved = new URL(rawSrc, baseUrl ?? video.ownerDocument.URL).href;
    } catch {
      continue;
    }
    if (!/^https?:\/\//i.test(resolved) || seen.has(resolved)) {
      continue;
    }
    seen.add(resolved);
    const lang = track.srclang?.trim() || 'und';
    const label = track.label?.trim() || lang.toUpperCase();
    out.push({
      url: resolved,
      lang,
      label,
      ...(track.default ? { isDefault: true } : {}),
      source: 'external',
    });
  }

  return out;
}

/** Returns the best direct HTTP(S) source URL from a `<video>` element, ignoring `blob:`/`data:`. */
export function extractDirectVideoSrc(video: HTMLVideoElement): string | undefined {
  const candidates: string[] = [];
  if (video.currentSrc) candidates.push(video.currentSrc);
  const srcAttr = video.getAttribute('src');
  if (srcAttr) candidates.push(srcAttr);
  for (const source of video.querySelectorAll('source')) {
    const childSrc = source.getAttribute('src') ?? source.src;
    if (childSrc) candidates.push(childSrc);
  }

  for (const candidate of candidates) {
    try {
      const resolved = new URL(candidate, video.ownerDocument.URL).href;
      if (/^https?:\/\//i.test(resolved)) {
        return resolved;
      }
    } catch {
      // Ignore invalid source URLs.
    }
  }
  return undefined;
}

export interface PipConfigurableVideo {
  disablePictureInPicture?: boolean;
  hasAttribute?: (name: string) => boolean;
  setAttribute?: (name: string, value: string) => void;
  removeAttribute?: (name: string) => void;
}

/** Disables the browser's built-in Picture-in-Picture option on a `<video>` element. */
export function disableNativePictureInPicture(video: PipConfigurableVideo): void {
  if (!video.disablePictureInPicture) {
    try {
      video.disablePictureInPicture = true;
    } catch {
      // Fall back to attribute mutation when a browser wrapper rejects the property setter.
    }
  }
  if (typeof video.setAttribute === 'function' && !video.hasAttribute?.('disablepictureinpicture')) {
    video.setAttribute('disablepictureinpicture', '');
  }
}

/** Re-enables the browser's built-in Picture-in-Picture option on a `<video>` element. */
export function restoreNativePictureInPicture(video: PipConfigurableVideo): void {
  if (video.disablePictureInPicture) {
    try {
      video.disablePictureInPicture = false;
    } catch {
      // Fall back to attribute removal when a browser wrapper rejects the property setter.
    }
  }
  if (typeof video.removeAttribute === 'function' && video.hasAttribute?.('disablepictureinpicture')) {
    video.removeAttribute('disablepictureinpicture');
  }
}

export interface LiveBadgeElementLike {
  disabled?: boolean;
  hasAttribute?: (name: string) => boolean;
  classList?: { contains: (token: string) => boolean };
  style?: { display?: string; visibility?: string; opacity?: string };
  getBoundingClientRect?: () => { width: number; height: number };
}

export interface LiveDocumentLike {
  title?: string;
  querySelector?: (selector: string) => { textContent?: string | null; getAttribute?: (name: string) => string | null } | null;
  querySelectorAll?: (selector: string) => Iterable<LiveBadgeElementLike>;
}

export interface LiveWindowLike {
  getComputedStyle?: (elt: Element) => {
    display?: string;
    visibility?: string;
    opacity?: string;
  };
}

/** Returns `true` when any YouTube `.ytp-live-badge` in the document is active and visible. */
export function isYouTubeLiveBadgeActive(
  doc: Pick<LiveDocumentLike, 'querySelectorAll'>,
  win?: LiveWindowLike,
): boolean {
  const badges = doc.querySelectorAll?.('.ytp-live-badge');
  if (!badges) {
    return false;
  }

  for (const badge of badges) {
    if (badge.disabled === true || badge.hasAttribute?.('disabled') || badge.hasAttribute?.('hidden')) {
      continue;
    }

    const computed = win?.getComputedStyle?.(badge as unknown as Element);
    const display = computed?.display ?? badge.style?.display;
    const visibility = computed?.visibility ?? badge.style?.visibility;
    const opacity = computed?.opacity ?? badge.style?.opacity;
    if (
      display === 'none' ||
      visibility === 'hidden' ||
      (opacity !== undefined && opacity !== '' && Number(opacity) === 0)
    ) {
      continue;
    }

    if (badge.classList?.contains('ytp-live-badge-is-live')) {
      return true;
    }

    if (typeof badge.getBoundingClientRect === 'function') {
      const rect = badge.getBoundingClientRect();
      if (rect.width > 0 && rect.height > 0) {
        return true;
      }
      continue;
    }

    return true;
  }

  return false;
}

/**
 * Determines whether a `<video>` element represents an active live stream using
 * `duration === Infinity`, YouTube `.ytp-live-badge`, or Twitch/YouTube live page URLs.
 */
export function isLiveVideoElement(
  video: { duration: number },
  pageUrl?: string,
  doc?: Pick<LiveDocumentLike, 'querySelectorAll'>,
  win?: LiveWindowLike,
): boolean {
  if (video.duration === Infinity) {
    return true;
  }
  if (pageUrl && isLiveStreamPageUrl(pageUrl)) {
    return true;
  }
  if (doc && isYouTubeLiveBadgeActive(doc, win)) {
    return true;
  }
  return false;
}

const NOTIFICATION_COUNT_PREFIX_RE = /^\(\d+\+?\)\s*/;
const PURE_DURATION_RE = /^\d{1,2}(?::\d{2}){1,2}$/;
const DURATION_BADGE_HYBRID_RE =
  /^(?:\d{1,2}(?::\d{2}){1,2}\s+(?:now playing|watch later|live|new|hd|4k|cc|shorts?|playing)|(?:now playing|live|new)\s+\d{1,2}(?::\d{2}){1,2})$/i;

const GENERIC_PLACEHOLDER_TITLES = new Set([
  'youtube',
  'twitch',
  'vimeo',
  'stremio',
  'stremio web',
  'freedom to stream',
  'stremio - freedom to stream',
  'new tab',
  'untitled',
  'loading',
  'loading...',
]);

const LINK_NOISE_TITLES = new Set([
  ...GENERIC_PLACEHOLDER_TITLES,
  'now playing',
  'watch later',
  'add to queue',
  'live',
  'shorts',
  'short',
  'mix',
  'playlist',
  'up next',
  'play',
  'pause',
  'mute',
  'unmute',
  'cc',
  'subtitles',
  'hd',
  '4k',
  'new',
  'sponsored',
  'ad',
]);

function stripNotificationPrefix(raw: string): string {
  return raw.replace(NOTIFICATION_COUNT_PREFIX_RE, '').trim();
}

function isGenericPlaceholderTitle(raw: string): boolean {
  return GENERIC_PLACEHOLDER_TITLES.has(raw.trim().toLowerCase());
}

/**
 * Sanitizes a browser `tab.title` fallback by stripping notification badges and known site
 * suffixes, returning `undefined` for generic/placeholder labels (e.g. `"YouTube"`, `"Stremio"`).
 */
export function sanitizeTabTitleFallback(
  title: string | undefined,
  pageUrl?: string,
): string | undefined {
  if (!title) {
    return undefined;
  }
  let cleaned = stripNotificationPrefix(title.replace(/\s+/g, ' ').trim());
  if (!cleaned) {
    return undefined;
  }

  let host = '';
  if (pageUrl) {
    try {
      host = new URL(pageUrl).hostname.toLowerCase();
    } catch {
      host = '';
    }
  }

  const isYt = !host || host === 'youtube.com' || host.endsWith('.youtube.com') || host === 'youtu.be';
  const isTwitch = !host || host === 'twitch.tv' || host.endsWith('.twitch.tv');
  const isVimeo = !host || host === 'vimeo.com' || host.endsWith('.vimeo.com');
  const isStremio =
    !host ||
    host === 'web.stremio.com' ||
    host === 'app.stremio.com' ||
    host === 'strem.io' ||
    host.endsWith('.strem.io');

  if (isYt) {
    cleaned = cleaned.replace(/\s*[-–|]\s*YouTube$/i, '').trim();
  }
  if (isTwitch) {
    cleaned = cleaned.replace(/\s*[-–|]\s*Twitch$/i, '').trim();
  }
  if (isVimeo) {
    cleaned = cleaned.replace(/\s*[-–|]\s*Vimeo$/i, '').trim();
  }
  if (isStremio) {
    cleaned = cleaned
      .replace(/^Stremio\s*[-–|:]\s*/i, '')
      .replace(/\s*[-–|:]\s*Stremio$/i, '')
      .trim();
  }

  cleaned = stripNotificationPrefix(cleaned);
  if (!cleaned || cleaned.length > 240) {
    return undefined;
  }
  if (/^https?:\/\//i.test(cleaned)) {
    return undefined;
  }
  if (isGenericPlaceholderTitle(cleaned)) {
    return undefined;
  }
  return cleaned;
}

/** Extracts the cleanest media title for YouTube, Twitch, Stremio, or generic pages. */
export function extractBestPageTitle(
  doc: LiveDocumentLike,
  hostname: string,
  pathname?: string,
): string {
  const host = hostname.toLowerCase();

  if (host === 'youtube.com' || host.endsWith('.youtube.com')) {
    const isShorts = Boolean(pathname?.startsWith('/shorts/'));
    if (isShorts) {
      const shortsTitle = doc
        .querySelector?.(
          'ytd-reel-video-renderer[is-active] h2.title, ytd-reel-video-renderer[is-active] [class*="title"], yt-shorts-video-title-view-model, [class*="ReelPlayerHeader"] h2',
        )
        ?.textContent
        ?.trim();
      if (shortsTitle && !isGenericPlaceholderTitle(shortsTitle)) {
        return stripNotificationPrefix(shortsTitle);
      }
    }
    const allowWatchMetadata =
      !pathname ||
      pathname === '/watch' ||
      pathname.startsWith('/watch/') ||
      isShorts ||
      pathname.startsWith('/live/');
    if (allowWatchMetadata) {
      const ytTitle = doc
        .querySelector?.('h1.ytd-watch-metadata yt-formatted-string, ytd-watch-metadata h1')
        ?.textContent
        ?.trim();
      if (ytTitle && !isGenericPlaceholderTitle(ytTitle)) {
        return stripNotificationPrefix(ytTitle);
      }
    }
    const docTitle = doc.title
      ? stripNotificationPrefix(doc.title.replace(/\s*[-–|]\s*YouTube$/i, '').trim())
      : '';
    if (docTitle && !isGenericPlaceholderTitle(docTitle)) {
      return docTitle;
    }
    return '';
  }

  if (host === 'twitch.tv' || host.endsWith('.twitch.tv')) {
    const streamTitle = doc
      .querySelector?.('[data-a-target="stream-title"]')
      ?.textContent
      ?.trim();
    const channelName = doc
      .querySelector?.('h1.tw-title, [data-a-target="stream-host-name"]')
      ?.textContent
      ?.trim();
    if (
      streamTitle &&
      channelName &&
      !streamTitle.toLowerCase().includes(channelName.toLowerCase())
    ) {
      return `${channelName} — ${streamTitle}`;
    }
    if (streamTitle && !isGenericPlaceholderTitle(streamTitle)) {
      return streamTitle;
    }
    const docTitle = doc.title
      ? stripNotificationPrefix(doc.title.replace(/\s*[-–|]\s*Twitch$/i, '').trim())
      : '';
    if (docTitle && !isGenericPlaceholderTitle(docTitle)) {
      return docTitle;
    }
    return '';
  }

  if (
    host === 'web.stremio.com' ||
    host === 'app.stremio.com' ||
    host === 'strem.io' ||
    host.endsWith('.strem.io')
  ) {
    const docTitle = doc.title
      ? stripNotificationPrefix(
          doc.title
            .replace(/^Stremio\s*[-–|:]\s*/i, '')
            .replace(/\s*[-–|:]\s*Stremio$/i, '')
            .trim(),
        )
      : '';
    if (docTitle && !isGenericPlaceholderTitle(docTitle)) {
      return docTitle;
    }
    return '';
  }

  // Prefer live document.title over meta[property="og:title"], which stays stale on SPAs.
  const docTitle = doc.title ? stripNotificationPrefix(doc.title.trim()) : '';
  if (docTitle && !isGenericPlaceholderTitle(docTitle)) {
    return docTitle;
  }
  const ogTitle = doc
    .querySelector?.('meta[property="og:title"]')
    ?.getAttribute?.('content')
    ?.trim();
  const cleanOgTitle = ogTitle ? stripNotificationPrefix(ogTitle) : '';
  if (cleanOgTitle && !isGenericPlaceholderTitle(cleanOgTitle)) {
    return cleanOgTitle;
  }
  return '';
}

export interface LinkElementLike {
  href?: string;
  title?: string;
  textContent?: string | null;
  getAttribute?: (name: string) => string | null;
  closest?: (selector: string) => LinkContainerLike | null;
  querySelector?: (selector: string) => ThumbnailImageLike | null;
  querySelectorAll?: (selector: string) => Iterable<ThumbnailImageLike>;
}

export interface ThumbnailImageLike {
  currentSrc?: string;
  src?: string;
  alt?: string;
  className?: string;
  naturalWidth?: number;
  naturalHeight?: number;
  getAttribute?: (name: string) => string | null;
}

export interface LinkContainerLike {
  querySelector?: (selector: string) => {
    textContent?: string | null;
    getAttribute?: (name: string) => string | null;
    currentSrc?: string;
    src?: string;
    alt?: string;
    className?: string;
    naturalWidth?: number;
    naturalHeight?: number;
  } | null;
  querySelectorAll?: (selector: string) => Iterable<{
    textContent?: string | null;
    getAttribute?: (name: string) => string | null;
    currentSrc?: string;
    src?: string;
    alt?: string;
    className?: string;
    naturalWidth?: number;
    naturalHeight?: number;
  }>;
}

function cleanCandidateLinkTitle(raw: string | null | undefined, linkUrl?: string): string | undefined {
  if (!raw) {
    return undefined;
  }
  const collapsed = stripNotificationPrefix(raw.replace(/\s+/g, ' ').trim());
  if (!collapsed || collapsed.length > 240) {
    return undefined;
  }
  if (PURE_DURATION_RE.test(collapsed) || DURATION_BADGE_HYBRID_RE.test(collapsed)) {
    return undefined;
  }
  if (LINK_NOISE_TITLES.has(collapsed.toLowerCase())) {
    return undefined;
  }
  if (/^https?:\/\//i.test(collapsed)) {
    return undefined;
  }
  if (linkUrl && collapsed === linkUrl.trim()) {
    return undefined;
  }
  return collapsed;
}

const LINK_CARD_CONTAINER_SELECTOR = [
  'ytd-rich-item-renderer',
  'ytd-video-renderer',
  'ytd-compact-video-renderer',
  'ytd-grid-video-renderer',
  'ytd-playlist-video-renderer',
  'ytd-playlist-panel-video-renderer',
  'ytd-compact-playlist-renderer',
  'ytd-reel-item-renderer',
  'ytd-rich-grid-slim-media',
  'ytm-shorts-lockup-view-model',
  'ytm-shorts-lockup-view-model-v2',
  'yt-lockup-view-model',
].join(', ');

const LINK_CARD_TITLE_SELECTOR = [
  '#video-title',
  '#video-title-link',
  'span#video-title',
  '.yt-lockup-metadata-view-model__title',
  'a.yt-lockup-metadata-view-model__title',
  'h3.yt-lockup-metadata-view-model__heading-reset',
  '[class*="yt-lockup-metadata-view-model__title"]',
  '[class*="shortsLockupViewModelHostMetadataTitle"]',
  '[data-a-target="preview-card-title-link"]',
].join(', ');

const LINK_CARD_IMAGE_SELECTORS = [
  'yt-thumbnail-view-model img',
  'ytd-thumbnail img',
  'img[src*="ytimg.com"]',
  'img[src*="metahub.space"]',
  'img',
] as const;

function readNonEmptyAttr(
  el: { getAttribute?: (name: string) => string | null } | null | undefined,
  attr: string,
): string | undefined {
  const val = el?.getAttribute?.(attr)?.trim();
  return val ? val : undefined;
}

/**
 * Extracts a clean display title for a right-clicked `<a href>` element, checking nearby
 * video-card title elements (e.g. YouTube's `#video-title`, `yt-lockup-view-model`, Shorts)
 * before anchor attributes/text. Handles empty `title=""` attributes without skipping `textContent`.
 */
export function extractTitleFromLinkElement(
  anchor: LinkElementLike | null | undefined,
  linkUrl?: string,
): string | undefined {
  if (!anchor) {
    return undefined;
  }
  const directTitle = cleanCandidateLinkTitle(
    readNonEmptyAttr(anchor, 'title') ?? anchor.title?.trim(),
    linkUrl,
  );
  if (directTitle) {
    return directTitle;
  }

  const card = anchor.closest?.(LINK_CARD_CONTAINER_SELECTOR);
  if (card) {
    const titleCandidates =
      typeof card.querySelectorAll === 'function'
        ? Array.from(card.querySelectorAll(LINK_CARD_TITLE_SELECTOR))
        : card.querySelector?.(LINK_CARD_TITLE_SELECTOR)
          ? [card.querySelector(LINK_CARD_TITLE_SELECTOR)!]
          : [];
    for (const cardTitleEl of titleCandidates) {
      const cardTitle = cleanCandidateLinkTitle(
        readNonEmptyAttr(cardTitleEl, 'title') ?? cardTitleEl.textContent,
        linkUrl,
      );
      if (cardTitle) {
        return cardTitle;
      }
    }
  }

  const ariaTitle = cleanCandidateLinkTitle(readNonEmptyAttr(anchor, 'aria-label'), linkUrl);
  if (ariaTitle) {
    return ariaTitle;
  }

  return cleanCandidateLinkTitle(anchor.textContent, linkUrl);
}

/**
 * Derives a deterministic HTTP(S) thumbnail URL directly from a media URL when known
 * (currently YouTube watch, Shorts, live, embed, and `youtu.be` links).
 */
export function extractThumbnailForUrl(rawUrl: string | undefined): string | undefined {
  if (!rawUrl) {
    return undefined;
  }
  const ytId = extractYouTubeVideoId(rawUrl);
  if (ytId) {
    const url = `https://i.ytimg.com/vi/${ytId}/mqdefault.jpg`;
    return isValidHttpThumbnailUrl(url) ? url : undefined;
  }
  return undefined;
}

function normalizeHttpThumbnailUrl(
  raw: string | null | undefined,
  baseUrl?: string,
): string | undefined {
  if (!raw) {
    return undefined;
  }
  const trimmed = raw.trim();
  if (!trimmed || /^(?:data|blob|javascript|chrome-extension|moz-extension):/i.test(trimmed)) {
    return undefined;
  }
  try {
    const parsed = baseUrl ? new URL(trimmed, baseUrl) : new URL(trimmed);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
      return undefined;
    }
    parsed.hash = '';
    const href = parsed.href;
    return isValidHttpThumbnailUrl(href) ? href : undefined;
  } catch {
    return undefined;
  }
}

function isLikelyAvatarOrTinyImage(img: ThumbnailImageLike, resolvedUrl: string): boolean {
  if (/yt3\.ggpht\.com|\/avatar|profile[-_]?image|channel[-_]?avatar/i.test(resolvedUrl)) {
    return true;
  }
  const classStr = typeof img.className === 'string' ? img.className : (readNonEmptyAttr(img, 'class') ?? '');
  const altStr = typeof img.alt === 'string' ? img.alt : (readNonEmptyAttr(img, 'alt') ?? '');
  if (/\bavatar\b/i.test(classStr) || /\bavatar\b/i.test(altStr)) {
    return true;
  }
  if (typeof img.naturalWidth === 'number' && img.naturalWidth > 0 && img.naturalWidth < 100) {
    return true;
  }
  if (typeof img.naturalHeight === 'number' && img.naturalHeight > 0 && img.naturalHeight < 56) {
    return true;
  }
  const widthAttr = Number(readNonEmptyAttr(img, 'width') ?? '');
  const heightAttr = Number(readNonEmptyAttr(img, 'height') ?? '');
  if (
    Number.isFinite(widthAttr) &&
    widthAttr > 0 &&
    widthAttr < 100 &&
    Number.isFinite(heightAttr) &&
    heightAttr > 0 &&
    heightAttr < 56
  ) {
    return true;
  }
  return false;
}

/**
 * Extracts a safe HTTP(S) thumbnail URL for a right-clicked link element, preferring
 * deterministic YouTube thumbnails and falling back to card `<img>` elements (ignoring
 * `data:` placeholders and avatars/tiny icons).
 */
export function extractThumbnailFromLinkElement(
  anchor: LinkElementLike | null | undefined,
  linkUrl?: string,
  baseUrl?: string,
): string | undefined {
  const fromUrl = extractThumbnailForUrl(linkUrl);
  if (fromUrl) {
    return fromUrl;
  }
  if (!anchor) {
    return undefined;
  }

  const card = anchor.closest?.(LINK_CARD_CONTAINER_SELECTOR) ?? anchor;
  for (const selector of LINK_CARD_IMAGE_SELECTORS) {
    const imgs: ThumbnailImageLike[] =
      typeof card.querySelectorAll === 'function'
        ? Array.from(card.querySelectorAll(selector))
        : card.querySelector?.(selector)
          ? [card.querySelector(selector)!]
          : [];
    for (const img of imgs) {
      const rawCandidates = [
        img.currentSrc,
        readNonEmptyAttr(img, 'src'),
        img.src,
        readNonEmptyAttr(img, 'data-thumb'),
        readNonEmptyAttr(img, 'data-src'),
      ];
      for (const raw of rawCandidates) {
        const resolved = normalizeHttpThumbnailUrl(raw, baseUrl);
        if (!resolved) {
          continue;
        }
        if (isLikelyAvatarOrTinyImage(img, resolved)) {
          continue;
        }
        return resolved;
      }
    }
  }
  return undefined;
}

/**
 * Extracts a safe HTTP(S) thumbnail URL for the current page/video, preferring
 * URL-derived YouTube thumbnails (avoiding stale SPA `og:image`), then `<video poster>`,
 * then `og:image` / `twitter:image` on non-YouTube pages.
 */
export function extractPageThumbnail(
  doc: LiveDocumentLike & { URL?: string },
  video: { getAttribute?: (name: string) => string | null; poster?: string } | null | undefined,
  pageUrl?: string,
): string | undefined {
  const fromUrl = extractThumbnailForUrl(pageUrl);
  if (fromUrl) {
    return fromUrl;
  }
  const baseUrl = pageUrl ?? doc.URL;
  const posterRaw = readNonEmptyAttr(video, 'poster') ?? video?.poster?.trim();
  const poster = normalizeHttpThumbnailUrl(posterRaw, baseUrl);
  if (poster) {
    return poster;
  }

  let isYtHost = false;
  if (pageUrl) {
    try {
      const host = new URL(pageUrl).hostname.toLowerCase();
      isYtHost =
        host === 'youtube.com' ||
        host.endsWith('.youtube.com') ||
        host === 'youtu.be' ||
        host === 'youtube-nocookie.com' ||
        host.endsWith('.youtube-nocookie.com');
    } catch {
      isYtHost = false;
    }
  }
  if (isYtHost) {
    return undefined;
  }

  for (const sel of [
    'meta[property="og:image"]',
    'meta[name="twitter:image"]',
    'meta[property="twitter:image"]',
  ]) {
    const content = doc.querySelector?.(sel)?.getAttribute?.('content');
    const resolved = normalizeHttpThumbnailUrl(content, baseUrl);
    if (resolved) {
      return resolved;
    }
  }
  return undefined;
}
