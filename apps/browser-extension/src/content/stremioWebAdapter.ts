import type { SubtitleInput } from '@floatplay/protocol';
import type {
  ContextVideoCaptureResponse,
  ExtensionRuntimeMessage,
  TabInboundMessage,
} from '../lib/messages.ts';
import {
  buildStremioOpenMediaPayload,
  extractStremioDomSnapshot,
  isStremioWebUrl,
  parseStremioWebHash,
} from '../lib/stremio.ts';
import {
  extractBestPageTitle,
  extractDirectVideoSrc,
  extractVideoTrackSubtitles,
  isLiveVideoElement,
} from '../lib/videoUtils.ts';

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

function createShadowContextMenu(): {
  host: HTMLDivElement;
  menu: HTMLDivElement;
  button: HTMLButtonElement;
  showAt: (clientX: number, clientY: number) => void;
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

  button.append(icon, label);
  menu.append(button);
  shadow.append(style, menu);

  let visible = false;

  const showAt = (clientX: number, clientY: number): void => {
    const mountTarget = document.fullscreenElement ?? document.body ?? document.documentElement;
    if (mountTarget && host.parentElement !== mountTarget) {
      mountTarget.appendChild(host);
    }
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

  const hide = (): void => {
    if (!visible && host.style.display === 'none') {
      return;
    }
    visible = false;
    host.style.display = 'none';
    window.__floatplayContextMenuOpen = false;
  };

  return {
    host,
    menu,
    button,
    showAt,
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

  let lastSignature = '';
  let reportTimer: ReturnType<typeof setTimeout> | null = null;
  let extensionEnabled = true;
  let lastContextVideo: HTMLVideoElement | null = null;
  let activeMenuVideo: HTMLVideoElement | null = null;

  const contextMenu = createShadowContextMenu();

  const dismissContextMenu = (): void => {
    activeMenuVideo = null;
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

  const captureVideoStateAndPause = (video: HTMLVideoElement): ContextVideoCaptureResponse => {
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
    const pageTitle = extractBestPageTitle(document, window.location.hostname);

    if (!video.paused && typeof video.pause === 'function') {
      video.pause();
    }
    lastContextVideo = video;
    window.__floatplayLastContextVideo = video;
    window.__floatplayLastPoppedVideo = video;

    return {
      ok: true,
      ...(videoSrc ? { videoSrc } : {}),
      ...(currentTimeSec !== undefined ? { currentTimeSec } : {}),
      ...(durationSec !== undefined ? { durationSec } : {}),
      isLive,
      pageTitle,
    };
  };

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
    void chrome.runtime.sendMessage(msg)?.catch?.(() => {
      // Service worker may be waking up.
    });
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
    const targetVideo = activeMenuVideo ?? resolveActiveContextVideo();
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
    const { stremio, payload } = collectCurrentStremioState(
      captured?.currentTimeSec,
      targetVideo,
    );
    const mergedSubtitles = mergeSubtitles(stremio.subtitles, videoSubtitles);

    const popOutMsg: ExtensionRuntimeMessage = {
      type: 'floatplay:popOut',
      pageUrl: window.location.href,
      pageTitle:
        captured?.pageTitle ?? extractBestPageTitle(document, window.location.hostname),
      ...(captured?.videoSrc ? { videoSrc: captured.videoSrc } : {}),
      ...(captured?.currentTimeSec !== undefined
        ? { startTimeSec: captured.currentTimeSec }
        : {}),
      ...(captured?.isLive ? { isLive: true } : {}),
      ...(mergedSubtitles.length > 0 ? { subtitles: mergedSubtitles } : {}),
      ...(payload ? { payload } : {}),
    };
    void chrome.runtime.sendMessage(popOutMsg)?.catch?.(() => {
      // Service worker may be waking up.
    });
  });

  try {
    chrome.storage?.local?.get('extensionEnabled', (result) => {
      if (typeof result?.extensionEnabled === 'boolean') {
        applyExtensionEnabled(result.extensionEnabled);
      }
    });
    chrome.storage?.onChanged?.addListener((changes, area) => {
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

  // Capture phase: track the right-clicked/active <video> before Stremio handlers run.
  document.addEventListener(
    'contextmenu',
    (event) => {
      if (!extensionEnabled || isEventInsideMenu(event)) {
        return;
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
  // surface (#/player/... or over a <video>), render our Shadow DOM "Pop out to FloatPlay" menu.
  document.addEventListener(
    'contextmenu',
    (event) => {
      if (!extensionEnabled || !event.defaultPrevented || isEventInsideMenu(event)) {
        return;
      }
      const parsedHash = parseStremioWebHash(window.location.href);
      const hitVideo = findVideoAtContextEvent(event);
      if (parsedHash.route !== 'player' && !hitVideo) {
        return;
      }
      activeMenuVideo = hitVideo ?? resolveActiveContextVideo();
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

  chrome.runtime.onMessage.addListener(
    (
      message: TabInboundMessage,
      _sender: chrome.runtime.MessageSender,
      sendResponse: (response?: unknown) => void,
    ) => {
      if (!message || typeof message !== 'object' || !('type' in message)) {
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
        dismissContextMenu();
        const targetVideo = resolveActiveContextVideo();
        if (!targetVideo) {
          sendResponse({ ok: false } satisfies ContextVideoCaptureResponse);
          return false;
        }
        const response = captureVideoStateAndPause(targetVideo);
        reportToBackground();
        sendResponse(response);
        return false;
      }
      return false;
    },
  );

  reportToBackground();
}

initStremioWebAdapter();
