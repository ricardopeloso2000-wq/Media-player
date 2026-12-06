import type { ExtensionRuntimeMessage, TabInboundMessage } from '../lib/messages.ts';
import {
  buildStremioOpenMediaPayload,
  extractStremioDomSnapshot,
  isStremioWebUrl,
  parseStremioWebHash,
} from '../lib/stremio.ts';

declare global {
  interface Window {
    __floatplayStremioAdapterInstalled?: boolean;
  }
}

function collectCurrentStremioState(explicitStartTimeSec?: number) {
  const hashState = parseStremioWebHash(window.location.href);
  const dom = extractStremioDomSnapshot(document, window.location.href);
  const video = document.querySelector('video');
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

  const reportToBackground = (): void => {
    if (!extensionEnabled) {
      return;
    }
    const { stremio, payload } = collectCurrentStremioState();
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
    void chrome.runtime.sendMessage(msg).catch(() => {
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
      lastSignature = '';
    } else {
      scheduleReport();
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

  window.addEventListener('hashchange', scheduleReport);
  window.addEventListener('popstate', scheduleReport);
  document.addEventListener('loadedmetadata', scheduleReport, true);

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
        sendResponse(collectCurrentStremioState(message.startTimeSec));
        return false;
      }
      return false;
    },
  );

  reportToBackground();
}

initStremioWebAdapter();
