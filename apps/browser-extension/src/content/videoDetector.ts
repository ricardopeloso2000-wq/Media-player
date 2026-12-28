import {
  formatPipTimestamp,
  getBrowserApi,
  readStorageKeySafe,
  sendRuntimeMessageSafe,
} from '../lib/browserApi.ts';
import type {
  ActiveTabVideoState,
  ContextVideoCaptureResponse,
  ExtensionRuntimeMessage,
  PopOutResult,
  TabInboundMessage,
} from '../lib/messages.ts';
import {
  disableNativePictureInPicture,
  extractBestPageTitle,
  extractDirectVideoSrc,
  extractPageThumbnail,
  extractThumbnailFromLinkElement,
  extractTitleFromLinkElement,
  extractVideoTrackSubtitles,
  isEligibleVideoSize,
  isLiveVideoElement,
  restoreNativePictureInPicture,
} from '../lib/videoUtils.ts';
import { extractYouTubeVideoId } from '../lib/sniffer.ts';
import { urlsMatchForSync } from '../lib/youtubeSync.ts';

declare global {
  interface Window {
    __floatplayVideoDetectorInstalled?: boolean;
    __floatplayStremioAdapterInstalled?: boolean;
    __floatplayLastContextVideo?: HTMLVideoElement | null;
    __floatplayLastPoppedVideo?: HTMLVideoElement | null;
    __floatplayContextMenuOpen?: boolean;
  }
}

function getBestPageTitle(): string {
  return extractBestPageTitle(document, window.location.hostname, window.location.pathname);
}

function linkMatchesContext(storedHref: string, requestedHref: string, baseUrl: string): boolean {
  let reqResolved = requestedHref;
  try {
    reqResolved = new URL(requestedHref, baseUrl).href;
  } catch {
    // Keep raw value for exact fallback comparison.
  }
  if (storedHref === reqResolved || storedHref === requestedHref) {
    return true;
  }
  const storedYtId = extractYouTubeVideoId(storedHref);
  if (storedYtId && storedYtId === extractYouTubeVideoId(reqResolved)) {
    return true;
  }
  return false;
}

function detectIsLiveVideo(video: HTMLVideoElement): boolean {
  return isLiveVideoElement(video, window.location.href, document, window);
}

function isVideoVisible(video: HTMLVideoElement): { visible: boolean; rect: DOMRect } {
  const rect = video.getBoundingClientRect();
  if (!isEligibleVideoSize(rect.width, rect.height)) {
    return { visible: false, rect };
  }
  const style = window.getComputedStyle(video);
  if (style.display === 'none' || style.visibility === 'hidden' || Number(style.opacity) === 0) {
    return { visible: false, rect };
  }
  if (
    rect.bottom <= 0 ||
    rect.right <= 0 ||
    rect.top >= window.innerHeight ||
    rect.left >= window.innerWidth
  ) {
    return { visible: false, rect };
  }
  return { visible: true, rect };
}

function createShadowPill(): {
  host: HTMLDivElement;
  button: HTMLButtonElement;
  label: HTMLSpanElement;
  setStatus: (text: string, busy?: boolean) => void;
} {
  const host = document.createElement('div');
  host.setAttribute('data-floatplay-pill-host', 'true');
  host.style.cssText = [
    'position: fixed',
    'top: 0',
    'left: 0',
    'z-index: 2147483647',
    'pointer-events: none',
    'display: none',
  ].join(';');

  const shadow = host.attachShadow({ mode: 'open' });

  const style = document.createElement('style');
  style.textContent = `
    :host {
      all: initial;
    }
    .fp-pill {
      pointer-events: auto;
      display: inline-flex;
      align-items: center;
      gap: 7px;
      padding: 6px 12px;
      border-radius: 9999px;
      border: 1px solid rgba(148, 163, 184, 0.35);
      background: rgba(15, 23, 42, 0.86);
      backdrop-filter: blur(12px);
      -webkit-backdrop-filter: blur(12px);
      color: #f8fafc;
      font-family: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
      font-size: 12px;
      font-weight: 600;
      line-height: 1;
      letter-spacing: 0.01em;
      cursor: pointer;
      box-shadow: 0 8px 24px rgba(2, 6, 23, 0.45);
      transition: transform 140ms ease, background-color 140ms ease, border-color 140ms ease, box-shadow 140ms ease;
      user-select: none;
    }
    .fp-pill:hover {
      background: rgba(15, 23, 42, 0.96);
      border-color: rgba(56, 189, 248, 0.75);
      transform: translateY(-1px);
      box-shadow: 0 10px 28px rgba(14, 165, 233, 0.28);
    }
    .fp-pill:active {
      transform: translateY(0);
    }
    .fp-pill[data-busy="true"] {
      opacity: 0.78;
      cursor: progress;
    }
    .fp-icon {
      width: 14px;
      height: 14px;
      color: #38bdf8;
      flex-shrink: 0;
    }
  `;

  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'fp-pill';
  button.setAttribute('aria-label', 'Pop out to FloatPlay');

  const svgNs = 'http://www.w3.org/2000/svg';
  const icon = document.createElementNS(svgNs, 'svg');
  icon.setAttribute('viewBox', '0 0 24 24');
  icon.setAttribute('fill', 'none');
  icon.setAttribute('stroke', 'currentColor');
  icon.setAttribute('stroke-width', '2');
  icon.setAttribute('stroke-linecap', 'round');
  icon.setAttribute('stroke-linejoin', 'round');
  icon.setAttribute('class', 'fp-icon');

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
  shadow.append(style, button);

  return {
    host,
    button,
    label,
    setStatus: (text: string, busy = false) => {
      label.textContent = text;
      button.dataset.busy = busy ? 'true' : 'false';
    },
  };
}

function createPipOverlay(onReturnToTab: () => void): {
  host: HTMLDivElement;
  show: (video: HTMLVideoElement, timePosSec?: number, opts?: { opening?: boolean }) => void;
  updateTime: (timePosSec?: number) => void;
  hide: () => void;
  reposition: () => void;
} {
  const host = document.createElement('div');
  host.setAttribute('data-floatplay-pip-overlay', 'true');
  host.style.cssText = 'display: none;';

  const shadow = host.attachShadow({ mode: 'open' });

  const style = document.createElement('style');
  style.textContent = `
    :host {
      all: initial;
    }
    .fp-pip-backdrop {
      box-sizing: border-box;
      width: 100%;
      height: 100%;
      display: flex;
      flex-direction: column;
      align-items: center;
      justify-content: center;
      gap: 12px;
      padding: 20px;
      background: radial-gradient(circle at 50% 42%, rgba(14, 165, 233, 0.16), rgba(8, 12, 22, 0.94) 68%);
      backdrop-filter: blur(12px);
      -webkit-backdrop-filter: blur(12px);
      color: #f8fafc;
      font-family: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
      text-align: center;
      user-select: none;
    }
    .fp-pip-badge {
      width: 54px;
      height: 54px;
      border-radius: 16px;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      background: rgba(14, 165, 233, 0.14);
      border: 1px solid rgba(56, 189, 248, 0.45);
      box-shadow: 0 0 28px rgba(14, 165, 233, 0.28);
      color: #38bdf8;
    }
    .fp-pip-badge svg {
      width: 28px;
      height: 28px;
    }
    .fp-pip-title {
      font-size: 18px;
      font-weight: 700;
      letter-spacing: -0.01em;
      color: #f8fafc;
    }
    .fp-pip-subtitle {
      font-size: 13px;
      font-weight: 500;
      color: rgba(203, 213, 225, 0.88);
    }
    .fp-pip-btn {
      margin-top: 4px;
      padding: 8px 18px;
      border-radius: 9999px;
      border: 1px solid rgba(56, 189, 248, 0.55);
      background: rgba(15, 23, 42, 0.88);
      color: #e0f2fe;
      font-family: inherit;
      font-size: 13px;
      font-weight: 600;
      cursor: pointer;
      transition: background-color 140ms ease, border-color 140ms ease, transform 140ms ease;
    }
    .fp-pip-btn:hover {
      background: rgba(14, 165, 233, 0.24);
      border-color: rgba(125, 211, 252, 0.9);
      transform: translateY(-1px);
    }
    .fp-pip-btn:active {
      transform: translateY(0);
    }
  `;

  const backdrop = document.createElement('div');
  backdrop.className = 'fp-pip-backdrop';

  const badge = document.createElement('div');
  badge.className = 'fp-pip-badge';

  const svgNs = 'http://www.w3.org/2000/svg';
  const icon = document.createElementNS(svgNs, 'svg');
  icon.setAttribute('viewBox', '0 0 24 24');
  icon.setAttribute('fill', 'none');
  icon.setAttribute('stroke', 'currentColor');
  icon.setAttribute('stroke-width', '2');
  icon.setAttribute('stroke-linecap', 'round');
  icon.setAttribute('stroke-linejoin', 'round');
  const outer = document.createElementNS(svgNs, 'rect');
  outer.setAttribute('x', '3');
  outer.setAttribute('y', '4');
  outer.setAttribute('width', '18');
  outer.setAttribute('height', '14');
  outer.setAttribute('rx', '2.5');
  const inner = document.createElementNS(svgNs, 'rect');
  inner.setAttribute('x', '12');
  inner.setAttribute('y', '10');
  inner.setAttribute('width', '7');
  inner.setAttribute('height', '5');
  inner.setAttribute('rx', '1');
  inner.setAttribute('fill', 'currentColor');
  icon.append(outer, inner);
  badge.append(icon);

  const titleEl = document.createElement('div');
  titleEl.className = 'fp-pip-title';
  titleEl.textContent = 'Playing in FloatPlay';

  const subtitleEl = document.createElement('div');
  subtitleEl.className = 'fp-pip-subtitle';
  subtitleEl.textContent = 'This video is open in FloatPlay';

  const returnBtn = document.createElement('button');
  returnBtn.type = 'button';
  returnBtn.className = 'fp-pip-btn';
  returnBtn.setAttribute('aria-label', 'Return to tab');
  returnBtn.textContent = 'Return to tab';

  for (const evt of ['mousedown', 'pointerdown', 'mouseup'] as const) {
    returnBtn.addEventListener(evt, (e) => {
      e.stopPropagation?.();
    });
  }
  returnBtn.addEventListener('click', (e) => {
    e.preventDefault?.();
    e.stopPropagation?.();
    onReturnToTab();
  });

  backdrop.append(badge, titleEl, subtitleEl, returnBtn);
  shadow.append(style, backdrop);

  let currentVideo: HTMLVideoElement | null = null;
  let savedVideoVisibility: string | null = null;
  let anchored = false;
  let resizeObserver: ResizeObserver | null = null;

  const restoreVideoVisibility = (): void => {
    if (
      currentVideo &&
      currentVideo.style &&
      typeof currentVideo.style === 'object' &&
      savedVideoVisibility !== null
    ) {
      currentVideo.style.visibility =
        savedVideoVisibility === 'hidden' ? '' : savedVideoVisibility;
    }
    savedVideoVisibility = null;
  };

  const formatSubtitle = (timePosSec?: number, opening?: boolean): string => {
    if (opening) {
      return 'Opening in FloatPlay...';
    }
    const formatted = formatPipTimestamp(timePosSec);
    return formatted ? `Synced at ${formatted}` : 'This video is open in FloatPlay';
  };

  const resolveAnchorParent = (video: HTMLVideoElement): HTMLElement | null => {
    const isContaining = (el: HTMLElement | null): el is HTMLElement => {
      if (!el) return false;
      if (typeof el.contains === 'function') {
        try {
          return el.contains(video);
        } catch {
          return false;
        }
      }
      return false;
    };
    const movieEl =
      typeof document.getElementById === 'function'
        ? document.getElementById('movie_player')
        : null;
    if (isContaining(movieEl)) {
      return movieEl;
    }
    const shortsEl =
      typeof document.getElementById === 'function'
        ? document.getElementById('shorts-player')
        : null;
    if (isContaining(shortsEl)) {
      return shortsEl;
    }
    const parent = video.parentElement;
    if (parent && typeof window.getComputedStyle === 'function') {
      try {
        if (window.getComputedStyle(parent).position !== 'static') {
          return parent;
        }
      } catch {
        // Fall through to fixed positioning.
      }
    }
    return null;
  };

  const applyFixedRect = (video: HTMLVideoElement): void => {
    if (typeof video.getBoundingClientRect !== 'function') {
      return;
    }
    const rect = video.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) {
      host.style.display = 'none';
      return;
    }
    host.style.display = 'block';
    host.style.position = 'fixed';
    host.style.inset = 'auto';
    host.style.top = `${Math.round(rect.top)}px`;
    host.style.left = `${Math.round(rect.left)}px`;
    host.style.width = `${Math.round(rect.width)}px`;
    host.style.height = `${Math.round(rect.height)}px`;
    host.style.zIndex = '2147483645';
    host.style.pointerEvents = 'auto';
  };

  const disconnectObserver = (): void => {
    if (resizeObserver) {
      resizeObserver.disconnect();
      resizeObserver = null;
    }
  };

  const reposition = (): void => {
    if (!currentVideo || anchored) {
      return;
    }
    applyFixedRect(currentVideo);
  };

  return {
    host,
    show: (video: HTMLVideoElement, timePosSec?: number, opts?: { opening?: boolean }) => {
      if (currentVideo !== video) {
        restoreVideoVisibility();
      }
      currentVideo = video;
      if (savedVideoVisibility === null && video.style && typeof video.style === 'object') {
        const prevVis = video.style.visibility ?? '';
        savedVideoVisibility = prevVis === 'hidden' ? '' : prevVis;
        video.style.visibility = 'hidden';
      }
      subtitleEl.textContent = formatSubtitle(timePosSec, opts?.opening);
      const anchor = resolveAnchorParent(video);
      if (anchor) {
        anchored = true;
        disconnectObserver();
        if (host.parentElement !== anchor) {
          anchor.appendChild(host);
        }
        host.style.cssText =
          'position: absolute; inset: 0; width: 100%; height: 100%; z-index: 2147483645; pointer-events: auto; display: block;';
      } else {
        anchored = false;
        const mountTarget = document.documentElement ?? document.body;
        if (mountTarget && host.parentElement !== mountTarget) {
          mountTarget.appendChild(host);
        }
        applyFixedRect(video);
        disconnectObserver();
        if (typeof ResizeObserver === 'function') {
          try {
            resizeObserver = new ResizeObserver(() => reposition());
            resizeObserver.observe(video);
          } catch {
            resizeObserver = null;
          }
        }
      }
    },
    updateTime: (timePosSec?: number) => {
      subtitleEl.textContent = formatSubtitle(timePosSec);
    },
    hide: () => {
      restoreVideoVisibility();
      currentVideo = null;
      anchored = false;
      disconnectObserver();
      host.style.display = 'none';
      if (typeof host.remove === 'function') {
        host.remove();
      } else if (host.parentElement && typeof host.parentElement.removeChild === 'function') {
        host.parentElement.removeChild(host);
      }
      if (typeof document.querySelectorAll === 'function') {
        for (const orphan of document.querySelectorAll('[data-floatplay-pip-overlay="true"]')) {
          if (orphan !== host) {
            if (typeof orphan.remove === 'function') {
              orphan.remove();
            } else if (
              orphan.parentElement &&
              typeof orphan.parentElement.removeChild === 'function'
            ) {
              orphan.parentElement.removeChild(orphan);
            }
          }
        }
      }
    },
    reposition,
  };
}

function initVideoDetector(): void {
  if (window.__floatplayVideoDetectorInstalled) {
    return;
  }
  window.__floatplayVideoDetectorInstalled = true;
  if (typeof document.querySelectorAll === 'function') {
    for (const stalePill of document.querySelectorAll('[data-floatplay-pill-host="true"]')) {
      if (typeof stalePill.remove === 'function') {
        stalePill.remove();
      } else if (stalePill.parentElement && typeof stalePill.parentElement.removeChild === 'function') {
        stalePill.parentElement.removeChild(stalePill);
      }
    }
  }

  const trackedVideos = new Set<HTMLVideoElement>();
  let hoveredVideo: HTMLVideoElement | null = null;
  let lastPoppedVideo: HTMLVideoElement | null = null;
  let lastContextVideo: HTMLVideoElement | null = null;
  let lastContextLink: { href: string; title?: string; thumbnailUrl?: string } | null = null;
  let hideTimer: ReturnType<typeof setTimeout> | null = null;
  let rafScheduled = false;
  let pointerInsidePill = false;
  let lastPrewarmUrl = '';
  let lastPrewarmAt = 0;
  let lastPrewarmAvailable = false;
  let popOutAttemptSeq = 0;
  let pipHideStyleEl: HTMLStyleElement | null = null;
  let pipActive = false;
  let pipUrl: string | undefined;
  let pipVideo: HTMLVideoElement | null = null;
  let pipPort: chrome.runtime.Port | null = null;
  let pipHeartbeatTimer: ReturnType<typeof setInterval> | null = null;
  let consecutiveFailedHeartbeats = 0;
  let lastObservedHref = window.location.href;
  let resumedByOverlayMsg = false;

  const stopPipKeepalive = (): void => {
    consecutiveFailedHeartbeats = 0;
    if (pipHeartbeatTimer !== null) {
      clearInterval(pipHeartbeatTimer);
      pipHeartbeatTimer = null;
    }
    if (pipPort) {
      const port = pipPort;
      pipPort = null;
      try {
        port.disconnect();
      } catch {
        // Ignore disconnect errors on already-closed ports.
      }
    }
  };

  const connectPipPort = (): void => {
    if (pipPort || !pipActive) {
      return;
    }
    const api = getBrowserApi();
    if (typeof api?.runtime?.connect !== 'function') {
      return;
    }
    try {
      const port = api.runtime.connect({ name: 'floatplay:pipSession' });
      pipPort = port;
      port.onMessage?.addListener((raw: unknown) => {
        const reply = raw as { active?: boolean; opening?: boolean } | null | undefined;
        if (typeof reply?.active === 'boolean') {
          consecutiveFailedHeartbeats = 0;
        }
        if (reply?.active === false && pipActive) {
          clearPipOverlay();
        } else if (reply?.active === true && reply.opening === false && pipActive) {
          pipOverlay.updateTime(undefined);
        }
      });
      port.onDisconnect?.addListener(() => {
        if (pipPort === port) {
          pipPort = null;
        }
      });
    } catch {
      pipPort = null;
    }
  };

  const startPipKeepalive = (): void => {
    consecutiveFailedHeartbeats = 0;
    connectPipPort();
    if (pipHeartbeatTimer !== null) {
      return;
    }
    pipHeartbeatTimer = setInterval(() => {
      if (!pipActive) {
        stopPipKeepalive();
        return;
      }
      if (!pipPort) {
        connectPipPort();
      }
      if (pipPort) {
        try {
          pipPort.postMessage({
            type: 'floatplay:pipHeartbeat',
            pageUrl: window.location.href,
          });
          return;
        } catch {
          pipPort = null;
        }
      }
      void sendRuntimeMessageSafe<{ active?: boolean; opening?: boolean }>({
        type: 'floatplay:pipHeartbeat',
        pageUrl: window.location.href,
      }).then((res) => {
        if (typeof res?.active === 'boolean') {
          consecutiveFailedHeartbeats = 0;
        } else if (res === undefined) {
          consecutiveFailedHeartbeats += 1;
          if (consecutiveFailedHeartbeats >= 2 && pipActive) {
            clearPipOverlay();
          }
          return;
        }
        if (res?.active === false && pipActive) {
          clearPipOverlay();
        } else if (res?.active === true && res.opening === false && pipActive) {
          pipOverlay.updateTime(undefined);
        }
      });
    }, 2_500);
    (pipHeartbeatTimer as unknown as { unref?: () => void })?.unref?.();
  };

  const syncPipHideStyle = (enabled: boolean): void => {
    if (!enabled) {
      if (pipHideStyleEl) {
        if (typeof pipHideStyleEl.remove === 'function') {
          pipHideStyleEl.remove();
        } else if (
          pipHideStyleEl.parentElement &&
          typeof pipHideStyleEl.parentElement.removeChild === 'function'
        ) {
          pipHideStyleEl.parentElement.removeChild(pipHideStyleEl);
        }
        pipHideStyleEl = null;
      }
      return;
    }
    if (pipHideStyleEl) {
      return;
    }
    const mountTarget = document.head ?? document.documentElement;
    if (!mountTarget || typeof document.createElement !== 'function') {
      return;
    }
    const styleEl = document.createElement('style');
    styleEl.setAttribute?.('data-floatplay-pip-block', 'true');
    styleEl.textContent = '.ytp-pip-button { display: none !important; }';
    try {
      mountTarget.appendChild(styleEl);
      pipHideStyleEl = styleEl;
    } catch {
      // Ignore DOM append errors in restricted/detached frames.
    }
  };

  const prewarmCurrentVideo = (force = false): void => {
    if (!extensionEnabled) {
      return;
    }
    const href = window.location.href;
    const nowMs = Date.now();
    const minIntervalMs = lastPrewarmAvailable ? 10_000 : force ? 500 : 1_500;
    if (href === lastPrewarmUrl && nowMs - lastPrewarmAt < minIntervalMs) {
      return;
    }
    lastPrewarmUrl = href;
    lastPrewarmAt = nowMs;
    try {
      const msg: ExtensionRuntimeMessage = {
        type: 'floatplay:prewarm',
        pageUrl: href,
      };
      void sendRuntimeMessageSafe<{ ok?: boolean; available?: boolean }>(msg).then((res) => {
        if (res && typeof res.available === 'boolean') {
          lastPrewarmAvailable = res.available;
        }
      });
    } catch {
      // Ignore runtime messaging errors in detached frames.
    }
  };

  const pill = createShadowPill();

  const clearPipOverlay = (): void => {
    popOutAttemptSeq += 1;
    stopPipKeepalive();
    pipActive = false;
    pipUrl = undefined;
    pipVideo = null;
    pipOverlay.hide();
  };

  const checkPipNavigationMismatch = (): void => {
    if (!pipActive || !pipUrl) {
      return;
    }
    const activeSrc = pipVideo ? extractDirectVideoSrc(pipVideo) : undefined;
    if (!urlsMatchForSync(pipUrl, window.location.href, activeSrc)) {
      clearPipOverlay();
    }
  };

  const pipOverlay = createPipOverlay(() => {
    const target = pipVideo ?? findPrimaryVideo();
    resumedByOverlayMsg = false;
    clearPipOverlay();
    void sendRuntimeMessageSafe({ type: 'floatplay:returnToTab' }).then(() => {
      if (!resumedByOverlayMsg && target && target.paused) {
        try {
          void target.play?.()?.catch?.(() => undefined);
        } catch {
          // Ignore autoplay/play errors.
        }
      }
    });
  });

  const ensureHostMounted = (): void => {
    const mountTarget = document.fullscreenElement ?? document.body ?? document.documentElement;
    if (mountTarget && pill.host.parentElement !== mountTarget) {
      mountTarget.appendChild(pill.host);
    }
  };

  const positionPillOverVideo = (video: HTMLVideoElement): void => {
    if (pipActive) {
      pill.host.style.display = 'none';
      return;
    }
    const { visible, rect } = isVideoVisible(video);
    if (!visible) {
      pill.host.style.display = 'none';
      return;
    }

    ensureHostMounted();
    pill.host.style.display = 'block';
    const top = Math.max(8, Math.min(window.innerHeight - 40, rect.top + 12));
    const rightEdge = Math.min(window.innerWidth - 12, rect.right - 12);
    const pillWidth = pill.button.offsetWidth || 168;
    const left = Math.max(8, rightEdge - pillWidth);
    pill.host.style.top = `${Math.round(top)}px`;
    pill.host.style.left = `${Math.round(left)}px`;
  };

  const clearHideTimer = (): void => {
    if (hideTimer !== null) {
      clearTimeout(hideTimer);
      hideTimer = null;
    }
  };

  const scheduleHide = (): void => {
    clearHideTimer();
    hideTimer = setTimeout(() => {
      if (!pointerInsidePill) {
        hoveredVideo = null;
        pill.host.style.display = 'none';
      }
    }, 1200);
  };

  const findPrimaryVideo = (): HTMLVideoElement | null => {
    if (lastPoppedVideo && lastPoppedVideo.isConnected) {
      return lastPoppedVideo;
    }
    if (
      window.__floatplayLastPoppedVideo &&
      window.__floatplayLastPoppedVideo.isConnected
    ) {
      return window.__floatplayLastPoppedVideo;
    }
    if (lastContextVideo && lastContextVideo.isConnected) {
      return lastContextVideo;
    }
    if (
      window.__floatplayLastContextVideo &&
      window.__floatplayLastContextVideo.isConnected
    ) {
      return window.__floatplayLastContextVideo;
    }
    if (hoveredVideo && hoveredVideo.isConnected) {
      return hoveredVideo;
    }

    let best: HTMLVideoElement | null = null;
    let bestArea = 0;
    for (const video of trackedVideos) {
      if (!video.isConnected) {
        trackedVideos.delete(video);
        continue;
      }
      const { visible, rect } = isVideoVisible(video);
      if (!visible) {
        continue;
      }
      const area = rect.width * rect.height;
      const playingBoost = !video.paused ? 1.5 : 1.0;
      if (area * playingBoost > bestArea) {
        bestArea = area * playingBoost;
        best = video;
      }
    }
    return best;
  };

  let extensionEnabled = true;

  const syncPipOnVideo = (video: HTMLVideoElement): void => {
    if (extensionEnabled) {
      disableNativePictureInPicture(video);
    } else {
      restoreNativePictureInPicture(video);
    }
  };

  const applyExtensionEnabled = (enabled: boolean): void => {
    extensionEnabled = enabled;
    syncPipHideStyle(extensionEnabled);
    if (!extensionEnabled) {
      clearHideTimer();
      hoveredVideo = null;
      pointerInsidePill = false;
      pill.host.style.display = 'none';
      clearPipOverlay();
    }
    for (const video of document.querySelectorAll('video')) {
      trackedVideos.add(video);
      syncPipOnVideo(video);
    }
    for (const tracked of trackedVideos) {
      if (tracked.isConnected) {
        syncPipOnVideo(tracked);
      } else {
        trackedVideos.delete(tracked);
      }
    }
  };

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

  const scanVideos = (): void => {
    const videos = document.querySelectorAll('video');
    for (const video of videos) {
      trackedVideos.add(video);
      syncPipOnVideo(video);
    }
    for (const tracked of trackedVideos) {
      if (!tracked.isConnected) {
        trackedVideos.delete(tracked);
      }
    }
  };

  const hitTestVideoAtPoint = (clientX: number, clientY: number): HTMLVideoElement | null => {
    let best: HTMLVideoElement | null = null;
    let smallestArea = Infinity;
    for (const video of trackedVideos) {
      if (!video.isConnected) {
        trackedVideos.delete(video);
        continue;
      }
      const { visible, rect } = isVideoVisible(video);
      if (!visible) {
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
          best = video;
        }
      }
    }
    return best;
  };

  const triggerPopOut = async (video: HTMLVideoElement): Promise<void> => {
    if (!extensionEnabled) {
      return;
    }
    const attemptSeq = ++popOutAttemptSeq;
    lastPoppedVideo = video;
    window.__floatplayLastPoppedVideo = video;
    const isLive = detectIsLiveVideo(video);
    const currentTime = !isLive && Number.isFinite(video.currentTime) ? video.currentTime : undefined;
    video.pause();

    clearHideTimer();
    hoveredVideo = null;
    pointerInsidePill = false;
    pill.host.style.display = 'none';
    pipActive = true;
    pipUrl = window.location.href;
    pipVideo = video;
    pipOverlay.show(video, currentTime, { opening: true });
    startPipKeepalive();

    pill.setStatus('Opening FloatPlay...', true);
    const directSrc = extractDirectVideoSrc(video);
    const subtitles = extractVideoTrackSubtitles(video);

    const msg: ExtensionRuntimeMessage = {
      type: 'floatplay:popOut',
      pageUrl: window.location.href,
      pageTitle: getBestPageTitle(),
      ...(directSrc ? { videoSrc: directSrc } : {}),
      ...(currentTime !== undefined ? { startTimeSec: currentTime } : {}),
      ...(isLive ? { isLive: true } : {}),
      ...(subtitles.length > 0 ? { subtitles } : {}),
    };

    try {
      const result = await sendRuntimeMessageSafe<PopOutResult>(msg);
      if (result?.ok) {
        if (attemptSeq === popOutAttemptSeq && pipActive) {
          pipOverlay.updateTime(undefined);
        }
        pill.button.title = 'Pop out to FloatPlay';
        pill.setStatus('Opened in FloatPlay', false);
      } else {
        if (attemptSeq === popOutAttemptSeq) {
          clearPipOverlay();
        }
        if (result?.error) {
          pill.button.title = result.error;
          console.warn('[FloatPlay] pop-out failed:', result.error);
        }
        pill.setStatus(result?.error ? 'Launch Failed' : 'Pop out to FloatPlay', false);
      }
    } catch {
      if (attemptSeq === popOutAttemptSeq) {
        clearPipOverlay();
      }
      pill.setStatus('Pop out to FloatPlay', false);
    }

    setTimeout(() => {
      pill.setStatus('Pop out to FloatPlay', false);
    }, 1800);
  };

  pill.button.addEventListener('mouseenter', () => {
    pointerInsidePill = true;
    clearHideTimer();
    prewarmCurrentVideo(true);
  });

  pill.button.addEventListener('mouseleave', () => {
    pointerInsidePill = false;
    scheduleHide();
  });

  for (const evt of ['mousedown', 'pointerdown', 'mouseup'] as const) {
    pill.button.addEventListener(evt, (e) => {
      e.stopPropagation();
    });
  }

  pill.button.addEventListener('click', (e) => {
    e.preventDefault();
    e.stopPropagation();
    if (!extensionEnabled) {
      return;
    }
    const target = hoveredVideo ?? findPrimaryVideo();
    if (target) {
      void triggerPopOut(target);
    }
  });

  let lastPointerX = -1;
  let lastPointerY = -1;

  const scheduleRaf = (cb: () => void): void => {
    if (typeof requestAnimationFrame === 'function') {
      requestAnimationFrame(cb);
    } else {
      setTimeout(cb, 0);
    }
  };

  const scheduleHoverCheck = (): void => {
    if (rafScheduled) {
      return;
    }
    rafScheduled = true;
    scheduleRaf(() => {
      rafScheduled = false;
      if (!extensionEnabled || pipActive) {
        pill.host.style.display = 'none';
        return;
      }
      if (lastPointerX < 0 || lastPointerY < 0) {
        return;
      }
      scanVideos();
      const hit = hitTestVideoAtPoint(lastPointerX, lastPointerY);
      if (hit) {
        clearHideTimer();
        if (hit !== hoveredVideo) {
          prewarmCurrentVideo();
        }
        hoveredVideo = hit;
        positionPillOverVideo(hit);
      } else if (hoveredVideo && !pointerInsidePill) {
        scheduleHide();
      }
    });
  };

  const maybeRecheckStationaryHover = (): void => {
    if (extensionEnabled && !pipActive && !hoveredVideo && lastPointerX >= 0 && lastPointerY >= 0) {
      scheduleHoverCheck();
    }
  };

  const onPointerMove = (e: MouseEvent | PointerEvent): void => {
    if (!extensionEnabled) {
      return;
    }
    if (window.__floatplayContextMenuOpen) {
      pill.host.style.display = 'none';
      return;
    }
    lastPointerX = e.clientX;
    lastPointerY = e.clientY;
    scheduleHoverCheck();
  };

  document.addEventListener('mousemove', onPointerMove, { passive: true, capture: true });
  document.addEventListener('pointermove', onPointerMove, { passive: true, capture: true });

  const repositionIfVisible = (): void => {
    if (hoveredVideo && pill.host.style.display !== 'none') {
      positionPillOverVideo(hoveredVideo);
    }
    if (pipActive) {
      pipOverlay.reposition();
    }
  };

  window.addEventListener('scroll', repositionIfVisible, { passive: true, capture: true });
  window.addEventListener('resize', repositionIfVisible, { passive: true });
  window.addEventListener('popstate', checkPipNavigationMismatch);
  window.addEventListener('hashchange', checkPipNavigationMismatch);
  document.addEventListener('fullscreenchange', () => {
    ensureHostMounted();
    repositionIfVisible();
  });
  document.addEventListener('visibilitychange', () => {
    if (extensionEnabled && !document.hidden && !pipActive) {
      prewarmCurrentVideo();
    }
  });
  document.addEventListener(
    'loadedmetadata',
    (e) => {
      if (e.target instanceof HTMLVideoElement) {
        trackedVideos.add(e.target);
        syncPipOnVideo(e.target);
        maybeRecheckStationaryHover();
        if (extensionEnabled && !document.hidden) {
          prewarmCurrentVideo();
        }
      }
    },
    true,
  );

  for (const mediaEvt of ['play', 'playing', 'canplay'] as const) {
    document.addEventListener(
      mediaEvt,
      (e) => {
        if (e.target instanceof HTMLVideoElement) {
          trackedVideos.add(e.target);
          syncPipOnVideo(e.target);
          if (pipActive && e.target === pipVideo && !e.target.paused) {
            try {
              e.target.pause();
            } catch {
              // Ignore pause errors on detached/restricted media elements.
            }
          } else if (mediaEvt === 'playing' || mediaEvt === 'canplay') {
            maybeRecheckStationaryHover();
          }
        }
      },
      true,
    );
  }

  document.addEventListener('yt-navigate-finish', () => {
    lastObservedHref = window.location.href;
    checkPipNavigationMismatch();
    scanVideos();
    maybeRecheckStationaryHover();
    if (extensionEnabled && !document.hidden) {
      prewarmCurrentVideo();
    }
  });

  const observer = new MutationObserver((mutations) => {
    if (window.location.href !== lastObservedHref) {
      lastObservedHref = window.location.href;
      checkPipNavigationMismatch();
    }
    let sawVideo = false;
    for (const mutation of mutations) {
      if (mutation.type === 'childList') {
        for (const node of mutation.addedNodes) {
          if (node instanceof HTMLVideoElement) {
            trackedVideos.add(node);
            syncPipOnVideo(node);
            sawVideo = true;
          } else if (node instanceof Element) {
            for (const nested of node.querySelectorAll('video')) {
              trackedVideos.add(nested);
              syncPipOnVideo(nested);
              sawVideo = true;
            }
          }
        }
      } else if (mutation.target instanceof HTMLVideoElement) {
        trackedVideos.add(mutation.target);
        if (extensionEnabled) {
          disableNativePictureInPicture(mutation.target);
        }
        sawVideo = true;
      }
    }
    if (sawVideo) {
      maybeRecheckStationaryHover();
    }
  });

  if (document.documentElement) {
    observer.observe(document.documentElement, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ['src', 'style', 'class', 'disablepictureinpicture'],
    });
  }

  syncPipHideStyle(extensionEnabled);
  scanVideos();

  document.addEventListener(
    'contextmenu',
    (e) => {
      if (!extensionEnabled) {
        return;
      }
      lastContextLink = null;
      if (window.__floatplayContextMenuOpen) {
        pill.host.style.display = 'none';
      }
      let anchor: Element | null = null;
      if (e.target instanceof Element && typeof e.target.closest === 'function') {
        anchor = e.target.closest('a[href]');
      }
      if (!anchor && typeof e.composedPath === 'function') {
        for (const item of e.composedPath()) {
          if (item instanceof Element && typeof item.closest === 'function') {
            const closestAnchor = item.closest('a[href]');
            if (closestAnchor) {
              anchor = closestAnchor;
              break;
            }
          }
        }
      }
      if (
        !anchor &&
        Number.isFinite(e.clientX) &&
        Number.isFinite(e.clientY) &&
        typeof document.elementsFromPoint === 'function'
      ) {
        for (const el of document.elementsFromPoint(e.clientX, e.clientY)) {
          if (typeof el.closest === 'function') {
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
      scanVideos();
      let hit: HTMLVideoElement | null = null;
      if (e.target instanceof HTMLVideoElement) {
        hit = e.target;
      } else if (e.target instanceof Element && typeof e.target.closest === 'function') {
        const closest = e.target.closest('video');
        if (closest instanceof HTMLVideoElement) {
          hit = closest;
        }
      }
      if (
        !hit &&
        Number.isFinite(e.clientX) &&
        Number.isFinite(e.clientY) &&
        typeof document.elementsFromPoint === 'function'
      ) {
        for (const el of document.elementsFromPoint(e.clientX, e.clientY)) {
          if (el instanceof HTMLVideoElement) {
            hit = el;
            break;
          }
        }
      }
      if (!hit && Number.isFinite(e.clientX) && Number.isFinite(e.clientY)) {
        hit = hitTestVideoAtPoint(e.clientX, e.clientY);
      }
      if (hit) {
        lastContextVideo = hit;
        window.__floatplayLastContextVideo = hit;
      }
    },
    true,
  );

  // Redirect site/player Picture-in-Picture triggers into FloatPlay while extension is enabled.
  let handlingPip = false;
  document.addEventListener(
    'enterpictureinpicture',
    (event) => {
      if (!extensionEnabled || handlingPip) return;
      const target = event.target;
      if (!(target instanceof HTMLVideoElement)) return;
      handlingPip = true;
      if (document.pictureInPictureElement === target && typeof document.exitPictureInPicture === 'function') {
        void document.exitPictureInPicture().catch(() => undefined);
      }
      void triggerPopOut(target).finally(() => {
        handlingPip = false;
      });
    },
    true,
  );

  getBrowserApi()?.runtime?.onMessage?.addListener(
    (
      message: TabInboundMessage,
      _sender: chrome.runtime.MessageSender,
      sendResponse: (response?: unknown) => void,
    ) => {
      if (!message || typeof message !== 'object' || !('type' in message)) {
        return false;
      }

      switch (message.type) {
        case 'floatplay:ping':
          sendResponse({ ok: true, detector: true });
          return false;

        case 'floatplay:pipOverlay': {
          const target =
            pipVideo && pipVideo.isConnected ? pipVideo : findPrimaryVideo();
          const activeSrc = target ? extractDirectVideoSrc(target) : undefined;
          if (message.active) {
            if (!urlsMatchForSync(message.url, window.location.href, activeSrc)) {
              clearPipOverlay();
              sendResponse({ ok: true, shown: false });
              return false;
            }
            if (!target) {
              sendResponse({ ok: true, shown: false });
              return false;
            }
            if (!target.paused) {
              try {
                target.pause?.();
              } catch {
                // Ignore pause errors.
              }
            }
            clearHideTimer();
            hoveredVideo = null;
            pointerInsidePill = false;
            pill.host.style.display = 'none';
            pipActive = true;
            pipUrl = message.url ?? window.location.href;
            pipVideo = target;
            pipOverlay.show(target, message.timePosSec, { opening: Boolean(message.opening) });
            startPipKeepalive();
            sendResponse({ ok: true, shown: true });
            return false;
          }

          clearPipOverlay();
          if (message.resumeInTab && target) {
            resumedByOverlayMsg = true;
            const isLive = detectIsLiveVideo(target);
            const isYouTube =
              window.location.hostname.toLowerCase().includes('youtube.com') ||
              window.location.hostname.toLowerCase() === 'youtu.be';
            if (
              !isLive &&
              typeof message.timePosSec === 'number' &&
              Number.isFinite(message.timePosSec) &&
              message.timePosSec >= 0 &&
              (!isYouTube || Math.abs(target.currentTime - message.timePosSec) >= 1.5)
            ) {
              try {
                target.currentTime = message.timePosSec;
              } catch {
                // Ignore seek errors on unready media elements.
              }
            }
            try {
              void target.play?.()?.catch?.(() => undefined);
            } catch {
              // Ignore autoplay/play errors.
            }
          }
          sendResponse({ ok: true, shown: false });
          return false;
        }

        case 'floatplay:syncTime': {
          const target = findPrimaryVideo();
          const activeSrc = target ? extractDirectVideoSrc(target) : undefined;
          if (!urlsMatchForSync(message.url, window.location.href, activeSrc)) {
            sendResponse({ ok: true, synced: false });
            return false;
          }
          const moviePlayer =
            document.getElementById?.('movie_player') ?? document.getElementById?.('shorts-player');
          if (
            moviePlayer &&
            (moviePlayer.classList?.contains('ad-showing') ||
              moviePlayer.classList?.contains('ad-interrupting'))
          ) {
            sendResponse({ ok: true, synced: false });
            return false;
          }
          if (
            target &&
            Number.isFinite(message.timePosSec) &&
            message.timePosSec >= 0 &&
            target.readyState !== 0 &&
            !(!target.paused && !target.ended)
          ) {
            try {
              const duration = target.duration;
              const clamped =
                Number.isFinite(duration) && duration > 1
                  ? Math.min(message.timePosSec, Math.max(0, duration - 0.5))
                  : Math.max(0, message.timePosSec);
              target.currentTime = clamped;
              if (!target.paused && typeof target.pause === 'function') {
                target.pause();
              }
              sendResponse({ ok: true, synced: true });
            } catch {
              sendResponse({ ok: false, synced: false });
            }
          } else {
            sendResponse({ ok: true, synced: false });
          }
          return false;
        }

        case 'floatplay:getVideoState': {
          if (!extensionEnabled) {
            return false;
          }
          scanVideos();
          const target = findPrimaryVideo();
          const pageTitle = getBestPageTitle().trim() || undefined;
          const pageThumb = extractPageThumbnail(document, target, window.location.href);
          if (!target) {
            const emptyState: ActiveTabVideoState = {
              hasVideo: false,
              currentTime: 0,
              duration: 0,
              paused: true,
              ...(pageTitle ? { title: pageTitle } : {}),
              ...(pageThumb ? { thumbnailUrl: pageThumb } : {}),
              subtitles: [],
            };
            sendResponse(emptyState);
            return false;
          }
          const isLive = detectIsLiveVideo(target);
          const directSrc = extractDirectVideoSrc(target);
          const state: ActiveTabVideoState = {
            hasVideo: true,
            currentTime: !isLive && Number.isFinite(target.currentTime) ? target.currentTime : 0,
            duration: !isLive && Number.isFinite(target.duration) ? target.duration : 0,
            paused: target.paused,
            ...(isLive ? { isLive: true } : {}),
            ...(directSrc ? { src: directSrc } : {}),
            ...(pageTitle ? { title: pageTitle } : {}),
            ...(pageThumb ? { thumbnailUrl: pageThumb } : {}),
            subtitles: extractVideoTrackSubtitles(target),
          };
          sendResponse(state);
          return false;
        }

        case 'floatplay:captureContextVideo': {
          // On Stremio Web, `stremioWebAdapter.ts` owns context video capture; never shadow it.
          if (!extensionEnabled || window.__floatplayStremioAdapterInstalled) {
            return false;
          }
          const preservePlayback = Boolean(message.preservePlayback);
          const requestedLinkUrl = message.linkUrl?.trim();
          let matchedLinkTitle: string | undefined;
          let matchedLinkThumb: string | undefined;
          if (requestedLinkUrl && lastContextLink) {
            if (linkMatchesContext(lastContextLink.href, requestedLinkUrl, window.location.href)) {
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
          scanVideos();
          const target = findPrimaryVideo();
          const pageTitle = getBestPageTitle().trim() || undefined;
          const pageThumb = extractPageThumbnail(document, target, window.location.href);
          if (!target) {
            if (window.top === undefined || window === window.top) {
              sendResponse({
                ok: false,
                ...(pageTitle ? { pageTitle } : {}),
                ...(pageThumb ? { thumbnailUrl: pageThumb } : {}),
                ...(matchedLinkTitle ? { linkTitle: matchedLinkTitle } : {}),
              } satisfies ContextVideoCaptureResponse);
            }
            return false;
          }
          const isLive = detectIsLiveVideo(target);
          const currentTimeSec =
            !isLive && Number.isFinite(target.currentTime) && target.currentTime >= 0
              ? target.currentTime
              : undefined;
          const durationSec =
            !isLive && Number.isFinite(target.duration) && target.duration >= 0
              ? target.duration
              : undefined;
          const directSrc = extractDirectVideoSrc(target);
          if (!preservePlayback) {
            if (!target.paused) {
              target.pause();
            }
            lastPoppedVideo = target;
            window.__floatplayLastPoppedVideo = target;
          }
          const captured: ContextVideoCaptureResponse = {
            ok: true,
            ...(directSrc ? { videoSrc: directSrc } : {}),
            ...(currentTimeSec !== undefined ? { currentTimeSec } : {}),
            ...(durationSec !== undefined ? { durationSec } : {}),
            isLive,
            ...(pageTitle ? { pageTitle } : {}),
            ...(pageThumb ? { thumbnailUrl: pageThumb } : {}),
            ...(matchedLinkTitle ? { linkTitle: matchedLinkTitle } : {}),
          };
          sendResponse(captured);
          return false;
        }

        case 'floatplay:pauseVideo': {
          const target = findPrimaryVideo();
          if (target) {
            target.pause();
          }
          sendResponse({ ok: true });
          return false;
        }

        case 'floatplay:setExtensionEnabled': {
          applyExtensionEnabled(Boolean(message.enabled));
          sendResponse({ ok: true, enabled: extensionEnabled });
          return false;
        }

        default:
          return false;
      }
    },
  );
}

initVideoDetector();
