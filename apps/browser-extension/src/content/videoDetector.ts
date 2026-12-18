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
  extractVideoTrackSubtitles,
  isEligibleVideoSize,
  isLiveVideoElement,
  restoreNativePictureInPicture,
} from '../lib/videoUtils.ts';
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
  return extractBestPageTitle(document, window.location.hostname);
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

function initVideoDetector(): void {
  if (window.__floatplayVideoDetectorInstalled) {
    return;
  }
  window.__floatplayVideoDetectorInstalled = true;

  const trackedVideos = new Set<HTMLVideoElement>();
  let hoveredVideo: HTMLVideoElement | null = null;
  let lastPoppedVideo: HTMLVideoElement | null = null;
  let lastContextVideo: HTMLVideoElement | null = null;
  let hideTimer: ReturnType<typeof setTimeout> | null = null;
  let rafScheduled = false;
  let pointerInsidePill = false;
  let lastPrewarmUrl = '';
  let lastPrewarmAt = 0;

  const prewarmCurrentVideo = (): void => {
    if (!extensionEnabled) {
      return;
    }
    const href = window.location.href;
    const nowMs = Date.now();
    if (href === lastPrewarmUrl && nowMs - lastPrewarmAt < 10_000) {
      return;
    }
    lastPrewarmUrl = href;
    lastPrewarmAt = nowMs;
    try {
      const msg: ExtensionRuntimeMessage = {
        type: 'floatplay:prewarm',
        pageUrl: href,
      };
      void chrome.runtime?.sendMessage(msg)?.catch?.(() => undefined);
    } catch {
      // Ignore runtime messaging errors in detached frames.
    }
  };

  const pill = createShadowPill();

  const ensureHostMounted = (): void => {
    const mountTarget = document.fullscreenElement ?? document.body ?? document.documentElement;
    if (mountTarget && pill.host.parentElement !== mountTarget) {
      mountTarget.appendChild(pill.host);
    }
  };

  const positionPillOverVideo = (video: HTMLVideoElement): void => {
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
    if (!extensionEnabled) {
      clearHideTimer();
      hoveredVideo = null;
      pointerInsidePill = false;
      pill.host.style.display = 'none';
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
    lastPoppedVideo = video;
    window.__floatplayLastPoppedVideo = video;
    const isLive = detectIsLiveVideo(video);
    const currentTime = !isLive && Number.isFinite(video.currentTime) ? video.currentTime : undefined;
    video.pause();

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
      const result = (await chrome.runtime.sendMessage(msg)) as PopOutResult | undefined;
      if (result?.ok) {
        pill.button.title = 'Pop out to FloatPlay';
        pill.setStatus('Opened in FloatPlay', false);
      } else {
        if (result?.error) {
          pill.button.title = result.error;
          console.warn('[FloatPlay] pop-out failed:', result.error);
        }
        pill.setStatus(result?.error ? 'Launch Failed' : 'Pop out to FloatPlay', false);
      }
    } catch {
      pill.setStatus('Pop out to FloatPlay', false);
    }

    setTimeout(() => {
      pill.setStatus('Pop out to FloatPlay', false);
    }, 1800);
  };

  pill.button.addEventListener('mouseenter', () => {
    pointerInsidePill = true;
    clearHideTimer();
    prewarmCurrentVideo();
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

  document.addEventListener(
    'mousemove',
    (e) => {
      if (!extensionEnabled) {
        return;
      }
      if (window.__floatplayContextMenuOpen) {
        pill.host.style.display = 'none';
        return;
      }
      lastPointerX = e.clientX;
      lastPointerY = e.clientY;
      if (rafScheduled) {
        return;
      }
      rafScheduled = true;
      requestAnimationFrame(() => {
        rafScheduled = false;
        if (!extensionEnabled) {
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
    },
    { passive: true },
  );

  const repositionIfVisible = (): void => {
    if (hoveredVideo && pill.host.style.display !== 'none') {
      positionPillOverVideo(hoveredVideo);
    }
  };

  window.addEventListener('scroll', repositionIfVisible, { passive: true, capture: true });
  window.addEventListener('resize', repositionIfVisible, { passive: true });
  document.addEventListener('fullscreenchange', () => {
    ensureHostMounted();
    repositionIfVisible();
  });
  document.addEventListener(
    'loadedmetadata',
    (e) => {
      if (e.target instanceof HTMLVideoElement) {
        trackedVideos.add(e.target);
        syncPipOnVideo(e.target);
        if (extensionEnabled && !document.hidden) {
          prewarmCurrentVideo();
        }
      }
    },
    true,
  );

  document.addEventListener('yt-navigate-finish', () => {
    if (extensionEnabled && !document.hidden) {
      prewarmCurrentVideo();
    }
  });

  const observer = new MutationObserver((mutations) => {
    for (const mutation of mutations) {
      if (mutation.type === 'childList') {
        for (const node of mutation.addedNodes) {
          if (node instanceof HTMLVideoElement) {
            trackedVideos.add(node);
            syncPipOnVideo(node);
          } else if (node instanceof Element) {
            for (const nested of node.querySelectorAll('video')) {
              trackedVideos.add(nested);
              syncPipOnVideo(nested);
            }
          }
        }
      } else if (mutation.target instanceof HTMLVideoElement) {
        trackedVideos.add(mutation.target);
        if (extensionEnabled) {
          disableNativePictureInPicture(mutation.target);
        }
      }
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

  scanVideos();

  document.addEventListener(
    'contextmenu',
    (e) => {
      if (!extensionEnabled) {
        return;
      }
      if (window.__floatplayContextMenuOpen) {
        pill.host.style.display = 'none';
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

  chrome.runtime.onMessage.addListener(
    (
      message: TabInboundMessage,
      _sender: chrome.runtime.MessageSender,
      sendResponse: (response?: unknown) => void,
    ) => {
      if (!message || typeof message !== 'object' || !('type' in message)) {
        return false;
      }

      switch (message.type) {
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
          if (!target) {
            const emptyState: ActiveTabVideoState = {
              hasVideo: false,
              currentTime: 0,
              duration: 0,
              paused: true,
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
            title: getBestPageTitle(),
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
          scanVideos();
          const target = findPrimaryVideo();
          if (!target) {
            if (window.top === undefined || window === window.top) {
              sendResponse({ ok: false } satisfies ContextVideoCaptureResponse);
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
          if (!target.paused) {
            target.pause();
          }
          lastPoppedVideo = target;
          window.__floatplayLastPoppedVideo = target;
          const captured: ContextVideoCaptureResponse = {
            ok: true,
            ...(directSrc ? { videoSrc: directSrc } : {}),
            ...(currentTimeSec !== undefined ? { currentTimeSec } : {}),
            ...(durationSec !== undefined ? { durationSec } : {}),
            isLive,
            pageTitle: getBestPageTitle(),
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

        case 'floatplay:launchUri': {
          // Only the top frame should handle deep-link launches so sandboxed subframes cannot
          // intercept `sendMessage` and silently drop `floatplay://`.
          if (window.top !== undefined && window !== window.top) {
            return false;
          }
          if (typeof message.uri === 'string' && message.uri.startsWith('floatplay://')) {
            let cspBlocked = false;
            const onCspViolation = (ev: Event) => {
              const blockedUri = (ev as { blockedURI?: unknown }).blockedURI;
              if (typeof blockedUri === 'string' && blockedUri.startsWith('floatplay:')) {
                cspBlocked = true;
              }
            };
            document.addEventListener?.('securitypolicyviolation', onCspViolation, true);
            const iframe = document.createElement('iframe');
            iframe.style.display = 'none';
            iframe.setAttribute('aria-hidden', 'true');
            iframe.src = message.uri;
            (document.body ?? document.documentElement).appendChild(iframe);
            // Keep iframe mounted for 15s (matching wakeTimeoutMs) so browser protocol
            // confirmation dialogs are not torn down before the user clicks Open.
            setTimeout(() => {
              document.removeEventListener?.('securitypolicyviolation', onCspViolation, true);
              iframe.remove();
            }, 15_000);
            sendResponse({ ok: !cspBlocked });
            return false;
          }
          sendResponse({ ok: false });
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
