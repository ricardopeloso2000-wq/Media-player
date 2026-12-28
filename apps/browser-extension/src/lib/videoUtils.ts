import type { SubtitleInput } from '@floatplay/protocol';
import { isLiveStreamPageUrl } from './sniffer.ts';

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

/** Extracts the cleanest media title for YouTube, Twitch, or generic pages. */
export function extractBestPageTitle(
  doc: LiveDocumentLike,
  hostname: string,
  pathname?: string,
): string {
  const host = hostname.toLowerCase();

  if (host === 'youtube.com' || host.endsWith('.youtube.com')) {
    const allowWatchMetadata =
      !pathname || pathname === '/watch' || pathname.startsWith('/watch/') || pathname.startsWith('/shorts/') || pathname.startsWith('/live/');
    if (allowWatchMetadata) {
      const ytTitle = doc
        .querySelector?.('h1.ytd-watch-metadata yt-formatted-string, ytd-watch-metadata h1')
        ?.textContent
        ?.trim();
      if (ytTitle) {
        return ytTitle;
      }
    }
    const docTitle = doc.title?.replace(/\s*-\s*YouTube$/i, '').trim();
    if (docTitle && docTitle.toLowerCase() !== 'youtube') {
      return docTitle;
    }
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
    if (streamTitle) {
      return streamTitle;
    }
    const docTitle = doc.title?.replace(/\s*[-–|]\s*Twitch$/i, '').trim();
    if (docTitle && docTitle.toLowerCase() !== 'twitch') {
      return docTitle;
    }
  }

  // Prefer live document.title over meta[property="og:title"], which stays stale on SPAs.
  const docTitle = doc.title?.trim();
  if (docTitle) {
    return docTitle;
  }
  const ogTitle = doc
    .querySelector?.('meta[property="og:title"]')
    ?.getAttribute?.('content')
    ?.trim();
  return ogTitle || hostname;
}

export interface LinkElementLike {
  href?: string;
  title?: string;
  textContent?: string | null;
  getAttribute?: (name: string) => string | null;
  closest?: (selector: string) => LinkContainerLike | null;
}

export interface LinkContainerLike {
  querySelector?: (selector: string) => {
    textContent?: string | null;
    getAttribute?: (name: string) => string | null;
  } | null;
}

const PURE_DURATION_RE = /^\d{1,2}(?::\d{2}){1,2}$/;

function cleanCandidateLinkTitle(raw: string | null | undefined, linkUrl?: string): string | undefined {
  if (!raw) {
    return undefined;
  }
  const collapsed = raw.replace(/\s+/g, ' ').trim();
  if (!collapsed || collapsed.length > 240) {
    return undefined;
  }
  if (PURE_DURATION_RE.test(collapsed)) {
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
  'ytd-reel-item-renderer',
  'yt-lockup-view-model',
].join(', ');

const LINK_CARD_TITLE_SELECTOR = [
  '#video-title',
  '#video-title-link',
  '.yt-lockup-metadata-view-model__title',
  'a.yt-lockup-metadata-view-model__title',
  '[data-a-target="preview-card-title-link"]',
].join(', ');

/**
 * Extracts a clean display title for a right-clicked `<a href>` element, checking nearby
 * video-card title elements (e.g. YouTube's `#video-title`) before anchor attributes/text.
 */
export function extractTitleFromLinkElement(
  anchor: LinkElementLike | null | undefined,
  linkUrl?: string,
): string | undefined {
  if (!anchor) {
    return undefined;
  }
  const directTitle = cleanCandidateLinkTitle(
    anchor.getAttribute?.('title') ?? anchor.title,
    linkUrl,
  );
  if (directTitle) {
    return directTitle;
  }

  const card = anchor.closest?.(LINK_CARD_CONTAINER_SELECTOR);
  if (card?.querySelector) {
    const cardTitleEl = card.querySelector(LINK_CARD_TITLE_SELECTOR);
    const cardTitle = cleanCandidateLinkTitle(
      cardTitleEl?.getAttribute?.('title') ?? cardTitleEl?.textContent,
      linkUrl,
    );
    if (cardTitle) {
      return cardTitle;
    }
  }

  const ariaTitle = cleanCandidateLinkTitle(anchor.getAttribute?.('aria-label'), linkUrl);
  if (ariaTitle) {
    return ariaTitle;
  }

  return cleanCandidateLinkTitle(anchor.textContent, linkUrl);
}
