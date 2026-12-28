import type { OpenMediaPayload, SubtitleInput } from '@floatplay/protocol';
import {
  getBrowserApi,
  readStorageKeySafe,
  sendRuntimeMessageSafe,
} from '../lib/browserApi.ts';
import type {
  ContextVideoCaptureResponse,
  ExtensionRuntimeMessage,
  PopOutResult,
  TabInboundMessage,
} from '../lib/messages.ts';
import {
  buildStremioOpenMediaPayload,
  extractStremioDomSnapshot,
  isStremioWebUrl,
  parseStremioWebHash,
  type StremioParsedState,
} from '../lib/stremio.ts';
import {
  extractBestPageTitle,
  extractDirectVideoSrc,
  extractPageThumbnail,
  extractThumbnailFromLinkElement,
  extractTitleFromLinkElement,
  extractVideoTrackSubtitles,
  isLiveVideoElement,
} from '../lib/videoUtils.ts';
import { extractYouTubeVideoId } from '../lib/sniffer.ts';

declare global {
  interface Window {
    __floatplayStremioAdapterInstalled?: boolean;
    __floatplayVideoDetectorInstalled?: boolean;
    __floatplayLastContextVideo?: HTMLVideoElement | null;
    __floatplayLastPoppedVideo?: HTMLVideoElement | null;
    __floatplayContextMenuOpen?: boolean;
  }
}

function isHtmlVideoElement(node: unknown): node is HTMLVideoElement {
  if (!node || typeof node !== 'object') {
    return false;
  }
  if (typeof HTMLVideoElement !== 'undefined' && node instanceof HTMLVideoElement) {
    return true;
  }
  return String((node as { tagName?: unknown }).tagName ?? '').toUpperCase() === 'VIDEO';
}

function isVideoElementConnected(video: HTMLVideoElement): boolean {
  return video.isConnected !== false;
}

function isVideoVisible(video: HTMLVideoElement): {
  visible: boolean;
  rect: { top: number; left: number; right: number; bottom: number; width: number; height: number } | null;
} {
  if (!isVideoElementConnected(video)) {
    return { visible: false, rect: null };
  }
  if (typeof window.getComputedStyle === 'function') {
    const style = window.getComputedStyle(video);
    if (
      style?.display === 'none' ||
      style?.visibility === 'hidden' ||
      (style?.opacity !== undefined && style.opacity !== '' && Number(style.opacity) === 0)
    ) {
      return { visible: false, rect: null };
    }
  }
  if (typeof video.getBoundingClientRect === 'function') {
    const rect = video.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) {
      return { visible: false, rect };
    }
    if (
      typeof window.innerWidth === 'number' &&
      window.innerWidth > 0 &&
      typeof window.innerHeight === 'number' &&
      window.innerHeight > 0 &&
      (rect.bottom <= 0 ||
        rect.right <= 0 ||
        rect.top >= window.innerHeight ||
        rect.left >= window.innerWidth)
    ) {
      return { visible: false, rect };
    }
    return { visible: true, rect };
  }
  return { visible: true, rect: null };
}

function extractVideoSrcSafe(video: HTMLVideoElement): string | undefined {
  if (
    video.ownerDocument?.URL &&
    typeof video.getAttribute === 'function' &&
    typeof video.querySelectorAll === 'function'
  ) {
    const direct = extractDirectVideoSrc(video);
    if (direct) {
      return direct;
    }
  }
  const baseUrl = video.ownerDocument?.URL ?? window.location.href;
  const candidates: string[] = [];
  if (video.currentSrc) candidates.push(video.currentSrc);
  if (video.src) candidates.push(video.src);
  const attrSrc = typeof video.getAttribute === 'function' ? video.getAttribute('src') : null;
  if (attrSrc) candidates.push(attrSrc);
  for (const candidate of candidates) {
    try {
      const resolved = new URL(candidate, baseUrl).href;
      if (/^https?:\/\//i.test(resolved)) {
        return resolved;
      }
    } catch {
      // Ignore invalid source URLs.
    }
  }
  return undefined;
}

function findVideoAtContextEvent(event: {
  target?: EventTarget | null;
  clientX?: number;
  clientY?: number;
}): HTMLVideoElement | null {
  if (isHtmlVideoElement(event.target) && isVideoElementConnected(event.target)) {
    return event.target;
  }
  if (event.target && typeof (event.target as Element).closest === 'function') {
    const closest = (event.target as Element).closest('video');
    if (isHtmlVideoElement(closest) && isVideoElementConnected(closest)) {
      return closest;
    }
  }

  const clientX = event.clientX;
  const clientY = event.clientY;
  const hasCoords =
    typeof clientX === 'number' &&
    Number.isFinite(clientX) &&
    typeof clientY === 'number' &&
    Number.isFinite(clientY);

  if (hasCoords && typeof document.elementsFromPoint === 'function') {
    for (const el of document.elementsFromPoint(clientX, clientY)) {
      if (isHtmlVideoElement(el) && isVideoElementConnected(el)) {
        return el;
      }
    }
  }

  if (hasCoords) {
    let bestHit: HTMLVideoElement | null = null;
    let smallestArea = Infinity;
    for (const node of document.querySelectorAll('video')) {
      if (!isHtmlVideoElement(node)) {
        continue;
      }
      const { visible, rect } = isVideoVisible(node);
      if (!visible || !rect) {
        continue;
      }
      if (
        clientX >= rect.left &&
        clientX <= rect.right &&
        clientY >= rect.top &&
        clientY <= rect.bottom
      ) {
        const area = rect.width * rect.height;
        if (area < smallestArea) {
          smallestArea = area;
          bestHit = node;
        }
      }
    }
    if (bestHit) {
      return bestHit;
    }
  }

  return null;
}

function findLargestVisibleVideo(): HTMLVideoElement | null {
  let bestVisible: HTMLVideoElement | null = null;
  let bestScore = 0;
  let fallbackActive: HTMLVideoElement | null = null;

  for (const node of document.querySelectorAll('video')) {
    if (!isHtmlVideoElement(node) || !isVideoElementConnected(node)) {
      continue;
    }
    const { visible, rect } = isVideoVisible(node);
    if (visible) {
      const area = rect ? rect.width * rect.height : 1;
      const playingBoost = !node.paused ? 1.5 : 1.0;
      const score = area * playingBoost;
      if (score > bestScore) {
        bestScore = score;
        bestVisible = node;
      }
    } else if (!fallbackActive && (!node.paused || Boolean(extractVideoSrcSafe(node)))) {
      fallbackActive = node;
    }
  }

  return bestVisible ?? fallbackActive;
}

function mergeSubtitles(first: SubtitleInput[], second: SubtitleInput[]): SubtitleInput[] {
  const merged: SubtitleInput[] = [];
  const seen = new Set<string>();
  for (const sub of [...first, ...second]) {
    if (!seen.has(sub.url)) {
      seen.add(sub.url);
      merged.push(sub);
    }
  }
  return merged;
}

function parseStreamUrlFromM3uDataUri(rawUri: string): string | undefined {
  const match = rawUri.match(/^data:([^,]*),(.*)$/is);
  if (!match) {
    return undefined;
  }
  const meta = match[1] ?? '';
  const body = match[2] ?? '';
  let decoded = '';
  try {
    if (/;base64/i.test(meta)) {
      decoded = typeof atob === 'function' ? atob(body) : Buffer.from(body, 'base64').toString('utf8');
    } else {
      decoded = decodeURIComponent(body);
    }
  } catch {
    decoded = body;
  }
  for (const line of decoded.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (trimmed && !trimmed.startsWith('#') && /^https?:\/\//i.test(trimmed)) {
      return trimmed;
    }
  }
  return undefined;
}

function normalizeCandidateStreamHref(rawHref: string | null | undefined, pageHref: string): string | null {
  if (!rawHref) {
    return null;
  }
  const trimmed = rawHref.trim();
  if (!trimmed) {
    return null;
  }
  if (trimmed.includes('#/player/')) {
    try {
      return new URL(trimmed, pageHref).href;
    } catch {
      return trimmed;
    }
  }
  if (/^data:(?:audio|application)\/(?:x-)?mpegurl/i.test(trimmed)) {
    return trimmed;
  }
  const unwrappedVlc = trimmed.replace(/^vlc:\/\//i, '');
  if (unwrappedVlc !== trimmed && /^https?:\/\//i.test(unwrappedVlc)) {
    return unwrappedVlc;
  }
  if (/^https?:\/\//i.test(trimmed)) {
    try {
      const parsed = new URL(trimmed);
      if (parsed.hostname === '127.0.0.1' || parsed.hostname === 'localhost') {
        return parsed.href;
      }
      if (!isStremioWebUrl(parsed.hostname) && !/(?:^|\.)imdb\.com$/i.test(parsed.hostname)) {
        return parsed.href;
      }
    } catch {
      return null;
    }
  }
  return null;
}

function getElementClassString(el: unknown): string {
  if (!el || typeof el !== 'object') {
    return '';
  }
  const cls = (el as { className?: unknown }).className;
  if (typeof cls === 'string') {
    return cls;
  }
  if (typeof (el as { getAttribute?: (k: string) => string | null }).getAttribute === 'function') {
    return (el as { getAttribute: (k: string) => string | null }).getAttribute('class') ?? '';
  }
  return '';
}

function findStreamCandidateAtNode(
  node: unknown,
  pageHref: string,
): { href: string | null; isStreamCard: boolean } | null {
  if (!node || typeof node !== 'object') {
    return null;
  }
  const el = node as {
    tagName?: unknown;
    href?: unknown;
    download?: unknown;
    getAttribute?: (k: string) => string | null;
    closest?: (sel: string) => unknown;
    querySelector?: (sel: string) => unknown;
    parentElement?: unknown;
  };

  const inspectSingle = (target: typeof el): { href: string | null; isStreamCard: boolean } | null => {
    const attrHref =
      typeof target.getAttribute === 'function' ? target.getAttribute('href') : undefined;
    const propHref = typeof target.href === 'string' ? target.href : undefined;
    const dataStreamUrl =
      typeof target.getAttribute === 'function'
        ? target.getAttribute('data-stream-url') ?? target.getAttribute('data-url')
        : undefined;
    const normalized =
      normalizeCandidateStreamHref(dataStreamUrl, pageHref) ??
      normalizeCandidateStreamHref(attrHref ?? propHref, pageHref);
    if (normalized) {
      return { href: normalized, isStreamCard: true };
    }

    const cls = getElementClassString(target);
    const hasStreamClass = /\bstream(?:-[a-z0-9_-]+)?\b/i.test(cls);
    const isStremioMenu = /\bmenu(?:-[a-z0-9_-]+)?\b/i.test(cls);
    if (hasStreamClass || isStremioMenu) {
      if (typeof target.querySelector === 'function') {
        const child = target.querySelector(
          'a[href*="#/player/"], a[data-stream-url], a[download$=".m3u" i], a[download$=".m3u8" i], a[href^="data:"]',
        ) as typeof el | null;
        if (child) {
          const childAttr =
            typeof child.getAttribute === 'function'
              ? child.getAttribute('data-stream-url') ?? child.getAttribute('href')
              : undefined;
          const childProp = typeof child.href === 'string' ? child.href : undefined;
          const childNormalized = normalizeCandidateStreamHref(childAttr ?? childProp, pageHref);
          if (childNormalized) {
            return { href: childNormalized, isStreamCard: true };
          }
        }
      }
      if (hasStreamClass) {
        return { href: null, isStreamCard: true };
      }
    }
    return null;
  };

  const direct = inspectSingle(el);
  if (direct) {
    return direct;
  }

  if (typeof el.closest === 'function') {
    const ancestor = el.closest(
      'a[href*="#/player/"], a[download$=".m3u" i], a[download$=".m3u8" i], [data-stream-url], [class*="stream"], [class*="menu"]',
    ) as typeof el | null;
    if (ancestor) {
      const fromAncestor = inspectSingle(ancestor);
      if (fromAncestor) {
        return fromAncestor;
      }
    }
  }

  let parent = el.parentElement as typeof el | null | undefined;
  for (let depth = 0; parent && depth < 6; depth += 1) {
    const fromParent = inspectSingle(parent);
    if (fromParent) {
      return fromParent;
    }
    parent = parent.parentElement as typeof el | null | undefined;
  }

  return null;
}

function findStreamContextAtEvent(
  event: {
    target?: EventTarget | null;
    composedPath?: () => EventTarget[];
    clientX?: number;
    clientY?: number;
  },
  pageHashState: StremioParsedState,
): { payload: OpenMediaPayload | null } | null {
  const pageHref = window.location.href;
  const candidates: unknown[] = [];
  if (event.target) {
    candidates.push(event.target);
  }
  if (typeof event.composedPath === 'function') {
    for (const item of event.composedPath()) {
      if (!candidates.includes(item)) {
        candidates.push(item);
      }
    }
  }
  if (
    typeof event.clientX === 'number' &&
    Number.isFinite(event.clientX) &&
    typeof event.clientY === 'number' &&
    Number.isFinite(event.clientY) &&
    typeof document.elementsFromPoint === 'function'
  ) {
    for (const item of document.elementsFromPoint(event.clientX, event.clientY)) {
      if (!candidates.includes(item)) {
        candidates.push(item);
      }
    }
  }

  let matched: { href: string | null; isStreamCard: boolean } | null = null;
  for (const cand of candidates) {
    const found = findStreamCandidateAtNode(cand, pageHref);
    if (found) {
      matched = found;
      if (found.href) {
        break;
      }
    }
  }
  if (!matched) {
    return null;
  }

  if (!matched.href) {
    return { payload: null };
  }

  const dom = extractStremioDomSnapshot(document, pageHref);
  if (matched.href.includes('#/player/')) {
    const cardHash = parseStremioWebHash(matched.href);
    const mergedHash: StremioParsedState = {
      ...cardHash,
      imdbId: cardHash.imdbId ?? pageHashState.imdbId ?? dom.imdbId,
      season: cardHash.season ?? pageHashState.season ?? dom.season,
      episode: cardHash.episode ?? pageHashState.episode ?? dom.episode,
      title: cardHash.title ?? pageHashState.title ?? dom.title,
      subtitles: cardHash.subtitles.length > 0 ? cardHash.subtitles : dom.subtitles,
    };
    return {
      payload: buildStremioOpenMediaPayload({
        hashState: mergedHash,
        dom,
      }),
    };
  }

  const streamUrl = /^data:/i.test(matched.href)
    ? parseStreamUrlFromM3uDataUri(matched.href)
    : matched.href;
  if (!streamUrl) {
    return { payload: null };
  }

  const mergedHash: StremioParsedState = {
    ...pageHashState,
    route: 'player',
    streamUrl,
    imdbId: pageHashState.imdbId ?? dom.imdbId,
    season: pageHashState.season ?? dom.season,
    episode: pageHashState.episode ?? dom.episode,
    title: pageHashState.title ?? dom.title,
    subtitles: pageHashState.subtitles.length > 0 ? pageHashState.subtitles : dom.subtitles,
  };
  return {
    payload: buildStremioOpenMediaPayload({
      hashState: mergedHash,
      dom,
    }),
  };
}

function createShadowContextMenu(): {
  host: HTMLDivElement;
  menu: HTMLDivElement;
  button: HTMLButtonElement;
  showAt: (clientX: number, clientY: number) => void;
  showError: (message: string) => void;
  hide: () => void;
  isVisible: () => boolean;
} {
  const host = document.createElement('div');
  host.setAttribute('data-floatplay-context-menu-host', 'true');
  host.style.cssText = [
    'position: fixed',
    'top: 0',
    'left: 0',
    'z-index: 2147483647',
    'pointer-events: auto',
    'display: none',
  ].join(';');

  const shadow = host.attachShadow({ mode: 'open' });

  const style = document.createElement('style');
  style.textContent = `
    :host {
      all: initial;
    }
    .fp-ctx-menu {
      display: flex;
      flex-direction: column;
      min-width: 196px;
      padding: 4px;
      border-radius: 10px;
      border: 1px solid rgba(148, 163, 184, 0.28);
      background: rgba(15, 23, 42, 0.94);
      backdrop-filter: blur(14px);
      -webkit-backdrop-filter: blur(14px);
      box-shadow: 0 14px 36px rgba(2, 6, 23, 0.58);
      user-select: none;
    }
    .fp-ctx-item {
      display: flex;
      align-items: center;
      gap: 8px;
      width: 100%;
      padding: 8px 12px;
      border: none;
      border-radius: 7px;
      background: transparent;
      color: #f8fafc;
      font-family: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
      font-size: 13px;
      font-weight: 600;
      line-height: 1.2;
      cursor: pointer;
      text-align: left;
      transition: background-color 120ms ease, color 120ms ease;
    }
    .fp-ctx-item:hover,
    .fp-ctx-item:focus-visible {
      background: rgba(56, 189, 248, 0.18);
      color: #ffffff;
      outline: none;
    }
    .fp-ctx-icon {
      width: 14px;
      height: 14px;
      color: #38bdf8;
      flex-shrink: 0;
    }
    .fp-ctx-toast {
      position: fixed;
      right: 16px;
      bottom: 16px;
      z-index: 2147483647;
      max-width: 320px;
      padding: 10px 14px;
      border-radius: 10px;
      border: 1px solid rgba(244, 63, 94, 0.45);
      background: rgba(15, 23, 42, 0.96);
      color: #fecdd3;
      font-family: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
      font-size: 12px;
      font-weight: 500;
      line-height: 1.35;
      box-shadow: 0 12px 28px rgba(2, 6, 23, 0.58);
      pointer-events: none;
      display: none;
    }
  `;

  const menu = document.createElement('div');
  menu.setAttribute('role', 'menu');
  menu.className = 'fp-ctx-menu';

  const button = document.createElement('button');
  button.type = 'button';
  button.setAttribute('role', 'menuitem');
  button.className = 'fp-ctx-item';
  button.setAttribute('aria-label', 'Pop out to FloatPlay');

  const svgNs = 'http://www.w3.org/2000/svg';
  const icon = document.createElementNS(svgNs, 'svg');
  icon.setAttribute('viewBox', '0 0 24 24');
  icon.setAttribute('fill', 'none');
  icon.setAttribute('stroke', 'currentColor');
  icon.setAttribute('stroke-width', '2');
  icon.setAttribute('stroke-linecap', 'round');
  icon.setAttribute('stroke-linejoin', 'round');
  icon.setAttribute('class', 'fp-ctx-icon');

  const rectEl = document.createElementNS(svgNs, 'rect');
  rectEl.setAttribute('x', '3');
  rectEl.setAttribute('y', '4');
  rectEl.setAttribute('width', '18');
  rectEl.setAttribute('height', '14');
  rectEl.setAttribute('rx', '2.5');
  const pipEl = document.createElementNS(svgNs, 'rect');
  pipEl.setAttribute('x', '12');
  pipEl.setAttribute('y', '10');
  pipEl.setAttribute('width', '7');
  pipEl.setAttribute('height', '5');
  pipEl.setAttribute('rx', '1');
  pipEl.setAttribute('fill', 'currentColor');
  icon.append(rectEl, pipEl);

  const label = document.createElement('span');
  label.textContent = 'Pop out to FloatPlay';

  const toast = document.createElement('div');
  toast.setAttribute('role', 'status');
  toast.className = 'fp-ctx-toast';
  toast.style.display = 'none';

  button.append(icon, label);
  menu.append(button);
  shadow.append(style, menu, toast);

  let visible = false;
  let toastTimer: ReturnType<typeof setTimeout> | null = null;

  const ensureMounted = (): void => {
    const mountTarget = document.fullscreenElement ?? document.body ?? document.documentElement;
    if (mountTarget && host.parentElement !== mountTarget && typeof mountTarget.appendChild === 'function') {
      mountTarget.appendChild(host);
    }
  };

  const showAt = (clientX: number, clientY: number): void => {
    ensureMounted();
    menu.style.display = 'flex';
    host.style.display = 'block';
    visible = true;
    window.__floatplayContextMenuOpen = true;

    const vw = window.innerWidth || 1280;
    const vh = window.innerHeight || 720;
    const menuWidth = menu.offsetWidth || 208;
    const menuHeight = menu.offsetHeight || 40;
    const safeX = Number.isFinite(clientX) ? clientX : 16;
    const safeY = Number.isFinite(clientY) ? clientY : 16;
    const left = Math.max(8, Math.min(vw - menuWidth - 8, safeX));
    const top = Math.max(8, Math.min(vh - menuHeight - 8, safeY));
    host.style.left = `${Math.round(left)}px`;
    host.style.top = `${Math.round(top)}px`;
  };

  const showError = (message: string): void => {
    ensureMounted();
    toast.textContent = `FloatPlay: ${message}`;
    toast.style.display = 'block';
    if (host.style.display === 'none') {
      menu.style.display = 'none';
      host.style.display = 'block';
    }
    if (toastTimer !== null) {
      clearTimeout(toastTimer);
    }
    toastTimer = setTimeout(() => {
      toastTimer = null;
      toast.style.display = 'none';
      if (!visible) {
        host.style.display = 'none';
      }
    }, 4000);
  };

  const hide = (): void => {
    if (!visible && host.style.display === 'none') {
      return;
    }
    visible = false;
    menu.style.display = 'none';
    if (toast.style.display !== 'block') {
      host.style.display = 'none';
    }
    window.__floatplayContextMenuOpen = false;
  };

  return {
    host,
    menu,
    button,
    showAt,
    showError,
    hide,
    isVisible: () => visible,
  };
}

function collectCurrentStremioState(
  explicitStartTimeSec?: number,
  videoOverride?: HTMLVideoElement | null,
) {
  const hashState = parseStremioWebHash(window.location.href);
  const dom = extractStremioDomSnapshot(document, window.location.href);
  const video =
    videoOverride && isVideoElementConnected(videoOverride)
      ? videoOverride
      : findLargestVisibleVideo() ?? document.querySelector('video');
  const startTimeSec =
    explicitStartTimeSec ??
    (video && Number.isFinite(video.currentTime) ? video.currentTime : undefined);

  const mergedHashState = {
    ...hashState,
    imdbId: hashState.imdbId ?? dom.imdbId,
    season: hashState.season ?? dom.season,
    episode: hashState.episode ?? dom.episode,
    title: hashState.title ?? dom.title,
    thumbnailUrl: hashState.thumbnailUrl ?? dom.thumbnailUrl,
    subtitles:
      hashState.subtitles.length > 0 ? hashState.subtitles : dom.subtitles,
  };

  const payload = buildStremioOpenMediaPayload({
    hashState: mergedHashState,
    dom,
    startTimeSec,
  });

  return { stremio: mergedHashState, payload };
}

function initStremioWebAdapter(): void {
  if (window.__floatplayStremioAdapterInstalled) {
    return;
  }
  if (!isStremioWebUrl(window.location.href)) {
    return;
  }
  window.__floatplayStremioAdapterInstalled = true;
  if (typeof document.querySelectorAll === 'function') {
    for (const staleMenu of document.querySelectorAll(
      '[data-floatplay-context-menu-host="true"]',
    )) {
      if (typeof staleMenu.remove === 'function') {
        staleMenu.remove();
      } else if (
        staleMenu.parentElement &&
        typeof staleMenu.parentElement.removeChild === 'function'
      ) {
        staleMenu.parentElement.removeChild(staleMenu);
      }
    }
  }

  let lastSignature = '';
  let reportTimer: ReturnType<typeof setTimeout> | null = null;
  let extensionEnabled = true;
  let lastContextVideo: HTMLVideoElement | null = null;
  let activeMenuVideo: HTMLVideoElement | null = null;
  let activeMenuStreamPayload: OpenMediaPayload | null = null;

  const contextMenu = createShadowContextMenu();

  const dismissContextMenu = (): void => {
    activeMenuVideo = null;
    activeMenuStreamPayload = null;
    contextMenu.hide();
  };

  const resolveActiveContextVideo = (): HTMLVideoElement | null => {
    if (lastContextVideo && isVideoElementConnected(lastContextVideo)) {
      const { visible } = isVideoVisible(lastContextVideo);
      if (visible || !lastContextVideo.paused || Boolean(extractVideoSrcSafe(lastContextVideo))) {
        return lastContextVideo;
      }
    }
    return findLargestVisibleVideo();
  };

  const captureVideoState = (
    video: HTMLVideoElement,
    preservePlayback = false,
  ): ContextVideoCaptureResponse => {
    const isLive = isLiveVideoElement(video, window.location.href, document, window);
    const currentTimeSec =
      !isLive && Number.isFinite(video.currentTime) && video.currentTime >= 0
        ? video.currentTime
        : undefined;
    const durationSec =
      !isLive && Number.isFinite(video.duration) && video.duration >= 0
        ? video.duration
        : undefined;
    const videoSrc = extractVideoSrcSafe(video);
    const { stremio } = collectCurrentStremioState(undefined, video);
    const pageTitle =
      stremio.title ??
      (extractBestPageTitle(document, window.location.hostname, window.location.pathname).trim() ||
        undefined);
    const thumbnailUrl =
      stremio.thumbnailUrl ?? extractPageThumbnail(document, video, window.location.href);

    if (!preservePlayback) {
      if (!video.paused && typeof video.pause === 'function') {
        video.pause();
      }
      lastContextVideo = video;
      window.__floatplayLastContextVideo = video;
      window.__floatplayLastPoppedVideo = video;
    }

    return {
      ok: true,
      ...(videoSrc ? { videoSrc } : {}),
      ...(currentTimeSec !== undefined ? { currentTimeSec } : {}),
      ...(durationSec !== undefined ? { durationSec } : {}),
      isLive,
      ...(pageTitle ? { pageTitle } : {}),
      ...(thumbnailUrl ? { thumbnailUrl } : {}),
    };
  };

  const captureVideoStateAndPause = (video: HTMLVideoElement): ContextVideoCaptureResponse =>
    captureVideoState(video, false);

  const isEventInsideMenu = (event: {
    target?: EventTarget | null;
    composedPath?: () => EventTarget[];
  }): boolean => {
    if (
      event.target === contextMenu.host ||
      event.target === contextMenu.menu ||
      event.target === contextMenu.button
    ) {
      return true;
    }
    if (typeof event.composedPath === 'function') {
      const path = event.composedPath();
      if (
        path.includes(contextMenu.host) ||
        path.includes(contextMenu.menu) ||
        path.includes(contextMenu.button)
      ) {
        return true;
      }
    }
    return false;
  };

  const reportToBackground = (): void => {
    if (!extensionEnabled) {
      return;
    }
    const { stremio, payload } = collectCurrentStremioState(undefined, lastContextVideo);
    const sig = JSON.stringify({
      route: stremio.route,
      imdbId: stremio.imdbId,
      season: stremio.season,
      episode: stremio.episode,
      title: stremio.title,
      streamUrl: stremio.streamUrl,
      payloadUrl: payload?.url,
      subCount: stremio.subtitles.length,
    });
    if (sig === lastSignature) {
      return;
    }
    lastSignature = sig;

    const msg: ExtensionRuntimeMessage = {
      type: 'floatplay:stremioState',
      stremio,
      payload,
    };
    void sendRuntimeMessageSafe(msg);
  };

  const scheduleReport = (): void => {
    if (!extensionEnabled) {
      return;
    }
    if (reportTimer !== null) {
      clearTimeout(reportTimer);
    }
    reportTimer = setTimeout(() => {
      reportTimer = null;
      reportToBackground();
    }, 150);
  };

  const applyExtensionEnabled = (enabled: boolean): void => {
    extensionEnabled = enabled;
    if (!extensionEnabled) {
      if (reportTimer !== null) {
        clearTimeout(reportTimer);
        reportTimer = null;
      }
      dismissContextMenu();
      lastSignature = '';
    } else {
      scheduleReport();
    }
  };

  for (const evt of ['mousedown', 'pointerdown', 'mouseup', 'contextmenu'] as const) {
    contextMenu.button.addEventListener(evt, (e) => {
      e.stopPropagation();
    });
  }

  contextMenu.button.addEventListener('click', (event) => {
    event.preventDefault();
    event.stopPropagation();
    const streamPayload = activeMenuStreamPayload;
    const targetVideo = streamPayload
      ? null
      : activeMenuVideo ?? resolveActiveContextVideo();
    dismissContextMenu();
    if (!extensionEnabled) {
      return;
    }

    let captured: ContextVideoCaptureResponse | null = null;
    let videoSubtitles: SubtitleInput[] = [];
    if (targetVideo) {
      captured = captureVideoStateAndPause(targetVideo);
      if (typeof targetVideo.querySelectorAll === 'function') {
        videoSubtitles = extractVideoTrackSubtitles(targetVideo, window.location.href);
      }
    }

    reportToBackground();
    const { stremio, payload: collectedPayload } = collectCurrentStremioState(
      captured?.currentTimeSec,
      targetVideo,
    );
    const effectivePayload = streamPayload ?? collectedPayload;
    const mergedSubtitles = mergeSubtitles(
      streamPayload?.subtitles ?? stremio.subtitles,
      videoSubtitles,
    );

    const popOutMsg: ExtensionRuntimeMessage = {
      type: 'floatplay:popOut',
      pageUrl: window.location.href,
      pageTitle:
        streamPayload?.title ??
        captured?.pageTitle ??
        extractBestPageTitle(document, window.location.hostname),
      ...(streamPayload?.url
        ? { videoSrc: streamPayload.url }
        : captured?.videoSrc
          ? { videoSrc: captured.videoSrc }
          : {}),
      ...(captured?.currentTimeSec !== undefined
        ? { startTimeSec: captured.currentTimeSec }
        : {}),
      ...(captured?.isLive ? { isLive: true } : {}),
      ...(mergedSubtitles.length > 0 ? { subtitles: mergedSubtitles } : {}),
      ...(effectivePayload ? { payload: effectivePayload } : {}),
    };

    try {
      void sendRuntimeMessageSafe<PopOutResult>(popOutMsg).then(
        (result) => {
          if (result && result.ok === false) {
            const reason = result.error ?? 'Failed to open stream in FloatPlay';
            console.warn('[FloatPlay] Stremio pop-out failed:', reason);
            contextMenu.showError(reason);
          }
        },
        (err) => {
          const reason =
            err instanceof Error ? err.message : 'Could not reach FloatPlay extension background';
          console.warn('[FloatPlay] Stremio pop-out sendMessage error:', err);
          contextMenu.showError(reason);
        },
      );
    } catch (err) {
      const reason =
        err instanceof Error ? err.message : 'Could not send pop-out request to FloatPlay';
      console.warn('[FloatPlay] Stremio pop-out sendMessage threw:', err);
      contextMenu.showError(reason);
    }
  });

  try {
    const extApi = getBrowserApi();
    void readStorageKeySafe(extApi?.storage?.local, 'extensionEnabled').then((result) => {
      if (typeof result?.extensionEnabled === 'boolean') {
        applyExtensionEnabled(result.extensionEnabled);
      }
    });
    extApi?.storage?.onChanged?.addListener((changes, area) => {
      if (area === 'local' && changes.extensionEnabled) {
        const nextVal = changes.extensionEnabled.newValue;
        applyExtensionEnabled(typeof nextVal === 'boolean' ? nextVal : true);
      }
    });
  } catch {
    // Ignore storage access errors in restricted contexts.
  }

  window.addEventListener('hashchange', () => {
    dismissContextMenu();
    scheduleReport();
  });
  window.addEventListener('popstate', () => {
    dismissContextMenu();
    scheduleReport();
  });
  window.addEventListener('scroll', dismissContextMenu, { passive: true, capture: true });
  window.addEventListener('resize', dismissContextMenu, { passive: true });
  window.addEventListener('blur', dismissContextMenu);

  document.addEventListener('loadedmetadata', scheduleReport, true);
  document.addEventListener('scroll', dismissContextMenu, true);

  document.addEventListener(
    'mousedown',
    (event) => {
      if (contextMenu.isVisible() && !isEventInsideMenu(event)) {
        dismissContextMenu();
      }
    },
    true,
  );
  document.addEventListener(
    'click',
    (event) => {
      if (contextMenu.isVisible() && !isEventInsideMenu(event)) {
        dismissContextMenu();
      }
    },
    true,
  );
  document.addEventListener(
    'keydown',
    (event) => {
      if (contextMenu.isVisible() && event.key === 'Escape') {
        event.preventDefault?.();
        dismissContextMenu();
      }
    },
    true,
  );

  let lastContextLink: { href: string; title?: string; thumbnailUrl?: string } | null = null;

  // Capture phase: track the right-clicked/active <video> before Stremio handlers run.
  document.addEventListener(
    'contextmenu',
    (event) => {
      if (!extensionEnabled || isEventInsideMenu(event)) {
        return;
      }
      lastContextLink = null;
      let anchor: Element | null =
        event.target && typeof (event.target as Element).closest === 'function'
          ? (event.target as Element).closest('a[href]')
          : null;
      if (!anchor && typeof event.composedPath === 'function') {
        for (const item of event.composedPath()) {
          if (item && typeof (item as Element).closest === 'function') {
            const closestAnchor = (item as Element).closest('a[href]');
            if (closestAnchor) {
              anchor = closestAnchor;
              break;
            }
          }
        }
      }
      if (
        !anchor &&
        typeof event.clientX === 'number' &&
        Number.isFinite(event.clientX) &&
        typeof event.clientY === 'number' &&
        Number.isFinite(event.clientY) &&
        typeof document.elementsFromPoint === 'function'
      ) {
        for (const el of document.elementsFromPoint(event.clientX, event.clientY)) {
          if (el && typeof el.closest === 'function') {
            const closestAnchor = el.closest('a[href]');
            if (closestAnchor) {
              anchor = closestAnchor;
              break;
            }
          }
        }
      }
      if (anchor) {
        const rawHref =
          anchor.getAttribute?.('href') ?? (anchor as HTMLAnchorElement).href ?? '';
        if (rawHref) {
          try {
            const resolvedHref = new URL(rawHref, window.location.href).href;
            if (/^https?:\/\//i.test(resolvedHref)) {
              const linkTitle = extractTitleFromLinkElement(anchor, resolvedHref);
              const linkThumb = extractThumbnailFromLinkElement(
                anchor,
                resolvedHref,
                window.location.href,
              );
              lastContextLink = {
                href: resolvedHref,
                ...(linkTitle ? { title: linkTitle } : {}),
                ...(linkThumb ? { thumbnailUrl: linkThumb } : {}),
              };
            }
          } catch {
            // Ignore invalid anchor URLs.
          }
        }
      }
      dismissContextMenu();
      const hitVideo = findVideoAtContextEvent(event);
      const resolved = hitVideo ?? findLargestVisibleVideo();
      if (resolved) {
        lastContextVideo = resolved;
        window.__floatplayLastContextVideo = resolved;
      }
      reportToBackground();
    },
    true,
  );

  // Bubble phase fallback: if Stremio Web suppresses the native context menu on its player
  // surface (#/player/... or over a <video>) or on #/detail/... stream cards, render our
  // Shadow DOM "Pop out to FloatPlay" menu.
  document.addEventListener(
    'contextmenu',
    (event) => {
      if (!extensionEnabled || !event.defaultPrevented || isEventInsideMenu(event)) {
        return;
      }
      const parsedHash = parseStremioWebHash(window.location.href);
      const hitVideo = findVideoAtContextEvent(event);
      const streamContext =
        parsedHash.route === 'detail'
          ? findStreamContextAtEvent(event, parsedHash)
          : null;
      if (parsedHash.route !== 'player' && !hitVideo && !streamContext) {
        return;
      }
      activeMenuStreamPayload = streamContext?.payload ?? null;
      activeMenuVideo =
        hitVideo ?? (parsedHash.route === 'player' ? resolveActiveContextVideo() : null);
      contextMenu.showAt(event.clientX, event.clientY);
    },
    false,
  );

  const observer = new MutationObserver(() => {
    scheduleReport();
  });
  if (document.documentElement) {
    observer.observe(document.documentElement, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ['src', 'href', 'data-subtitle-url'],
    });
  }

  getBrowserApi()?.runtime?.onMessage?.addListener(
    (
      message: TabInboundMessage,
      _sender: chrome.runtime.MessageSender,
      sendResponse: (response?: unknown) => void,
    ) => {
      if (!message || typeof message !== 'object' || !('type' in message)) {
        return false;
      }
      if (message.type === 'floatplay:stremioPing') {
        sendResponse({ ok: true, stremio: true });
        return false;
      }
      if (message.type === 'floatplay:setExtensionEnabled') {
        applyExtensionEnabled(Boolean(message.enabled));
        sendResponse({ ok: true, enabled: extensionEnabled });
        return false;
      }
      if (message.type === 'floatplay:collectStremioMedia') {
        if (!extensionEnabled) {
          return false;
        }
        sendResponse(collectCurrentStremioState(message.startTimeSec, lastContextVideo));
        return false;
      }
      if (message.type === 'floatplay:captureContextVideo') {
        if (!extensionEnabled) {
          return false;
        }
        const preservePlayback = Boolean(message.preservePlayback);
        const requestedLinkUrl = message.linkUrl?.trim();
        let matchedLinkTitle: string | undefined;
        let matchedLinkThumb: string | undefined;
        if (requestedLinkUrl && lastContextLink) {
          let reqHref = requestedLinkUrl;
          try {
            reqHref = new URL(requestedLinkUrl, window.location.href).href;
          } catch {
            // Compare raw strings below.
          }
          const ytMatch =
            extractYouTubeVideoId(lastContextLink.href) !== null &&
            extractYouTubeVideoId(lastContextLink.href) === extractYouTubeVideoId(reqHref);
          if (lastContextLink.href === reqHref || lastContextLink.href === requestedLinkUrl || ytMatch) {
            matchedLinkTitle = lastContextLink.title;
            matchedLinkThumb = lastContextLink.thumbnailUrl;
          }
        }
        if (preservePlayback && requestedLinkUrl) {
          sendResponse({
            ok: true,
            ...(matchedLinkTitle ? { linkTitle: matchedLinkTitle } : {}),
            ...(matchedLinkThumb ? { thumbnailUrl: matchedLinkThumb } : {}),
          } satisfies ContextVideoCaptureResponse);
          return false;
        }
        dismissContextMenu();
        const targetVideo = resolveActiveContextVideo();
        if (!targetVideo) {
          const { stremio } = collectCurrentStremioState(undefined, null);
          const fallbackTitle =
            stremio.title ??
            (extractBestPageTitle(
              document,
              window.location.hostname,
              window.location.pathname,
            ).trim() ||
              undefined);
          const fallbackThumb =
            stremio.thumbnailUrl ?? extractPageThumbnail(document, null, window.location.href);
          sendResponse({
            ok: false,
            ...(fallbackTitle ? { pageTitle: fallbackTitle } : {}),
            ...(fallbackThumb ? { thumbnailUrl: fallbackThumb } : {}),
            ...(matchedLinkTitle ? { linkTitle: matchedLinkTitle } : {}),
          } satisfies ContextVideoCaptureResponse);
          return false;
        }
        const response = captureVideoState(targetVideo, preservePlayback);
        reportToBackground();
        sendResponse({
          ...response,
          ...(matchedLinkTitle ? { linkTitle: matchedLinkTitle } : {}),
        });
        return false;
      }
      return false;
    },
  );

  reportToBackground();
}

initStremioWebAdapter();
