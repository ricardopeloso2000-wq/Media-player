import {
  FLOATPLAY_RPC_HTTP_URL,
  FLOATPLAY_RPC_WS_URL,
} from '@floatplay/protocol';
import { FloatPlayClient } from '@floatplay/web-sdk';
import type {
  ActiveTabVideoState,
  ControlAction,
  ExtensionRuntimeMessage,
  PopOutResult,
  TabInboundMessage,
  TabInspectionResponse,
} from './lib/messages.ts';
import {
  resolvePopOutPayload,
  type CachedStremioTabState,
} from './lib/popoutResolver.ts';
import {
  TabStreamRingBuffer,
  classifyStreamUrl,
  extractPlaybackHeaders,
  isYtdlpPreferredSite,
} from './lib/sniffer.ts';

interface PendingRequestInfo {
  tabId: number;
  url: string;
  headers: Record<string, string>;
  resourceType: string;
  createdAt: number;
}

interface ActivePopOutSession {
  tabId: number;
  mediaUrl: string;
  pageUrl?: string;
}

const MAX_PENDING_HEADERS = 500;
const STALE_PENDING_MS = 60_000;

const ringBuffer = new TabStreamRingBuffer(25);
const pendingRequests = new Map<string, PendingRequestInfo>();
const stremioCache = new Map<number, CachedStremioTabState>();
const tabLastOrigin = new Map<number, string>();

let activeSession: ActivePopOutSession | null = null;
let authRequiredOrigin: string | undefined;
let lastWakeTargetTabId: number | undefined;

const extensionOrigin = (() => {
  try {
    if (typeof chrome !== 'undefined' && chrome.runtime?.getURL) {
      return new URL(chrome.runtime.getURL('')).origin;
    }
  } catch {
    // Fall back to static extension origin outside browser runtime.
  }
  return 'chrome-extension://floatplay';
})();

const rpcClient = new FloatPlayClient({
  httpUrl: FLOATPLAY_RPC_HTTP_URL,
  wsUrl: FLOATPLAY_RPC_WS_URL,
  clientName: 'floatplay-browser-extension',
  clientVersion: '0.1.0',
  origin: extensionOrigin,
  persistToken: false,
  requestTimeoutMs: 20_000,
  wakeTimeoutMs: 15_000,
  launchUri: async (uri: string) => {
    await launchFloatPlayUri(uri, lastWakeTargetTabId);
  },
});

rpcClient.on('authRequired', (ev) => {
  authRequiredOrigin = ev.origin;
});

rpcClient.on('authResult', (ev) => {
  if (ev.approved) {
    authRequiredOrigin = undefined;
  }
});

rpcClient.on('closed', (ev) => {
  if (!activeSession) {
    return;
  }
  const targetTabId = activeSession.tabId;
  const syncMsg: TabInboundMessage = {
    type: 'floatplay:syncTime',
    timePosSec: ev.lastTimePosSec,
    ...(ev.url ?? activeSession.mediaUrl ? { url: ev.url ?? activeSession.mediaUrl } : {}),
  };
  activeSession = null;
  void chrome.tabs.sendMessage(targetTabId, syncMsg).catch(() => {
    // Originating tab may have been closed or navigated away.
  });
});

async function launchFloatPlayUri(uri: string, preferredTabId?: number): Promise<void> {
  if (preferredTabId !== undefined && preferredTabId >= 0) {
    try {
      await chrome.tabs.sendMessage(preferredTabId, {
        type: 'floatplay:launchUri',
        uri,
      } satisfies TabInboundMessage);
      return;
    } catch {
      // Fall back to opening a transient background tab if content script is unavailable.
    }
  }

  const created = await chrome.tabs.create({ url: uri, active: false });
  if (created?.id !== undefined) {
    const tabId = created.id;
    setTimeout(() => {
      void chrome.tabs.remove(tabId).catch(() => {
        // Tab may already have been closed by the user or protocol handler.
      });
    }, 1500);
  }
}

function prunePendingRequests(now = Date.now()): void {
  if (pendingRequests.size <= MAX_PENDING_HEADERS) {
    return;
  }
  for (const [reqId, info] of pendingRequests.entries()) {
    if (now - info.createdAt > STALE_PENDING_MS || pendingRequests.size > MAX_PENDING_HEADERS) {
      pendingRequests.delete(reqId);
    } else {
      break;
    }
  }
}

function registerWebRequestListeners(): void {
  const beforeSendHandler = (
    details: chrome.webRequest.WebRequestHeadersDetails,
  ): chrome.webRequest.BlockingResponse | undefined => {
    if (details.tabId < 0) {
      return undefined;
    }

    const headers = extractPlaybackHeaders(details.requestHeaders);
    const classification = classifyStreamUrl(details.url, undefined, details.type);
    if (classification) {
      ringBuffer.record(details.tabId, classification, headers, details.timeStamp);
    } else if (details.type === 'xmlhttprequest' || details.type === 'media' || details.type === 'other') {
      prunePendingRequests();
      pendingRequests.set(details.requestId, {
        tabId: details.tabId,
        url: details.url,
        headers,
        resourceType: details.type,
        createdAt: Date.now(),
      });
    }
    return undefined;
  };

  const filter: chrome.webRequest.RequestFilter = { urls: ['<all_urls>'] };
  try {
    chrome.webRequest.onBeforeSendHeaders.addListener(beforeSendHandler, filter, [
      'requestHeaders',
      'extraHeaders',
    ]);
  } catch {
    chrome.webRequest.onBeforeSendHeaders.addListener(beforeSendHandler, filter, [
      'requestHeaders',
    ]);
  }

  chrome.webRequest.onHeadersReceived.addListener(
    (details) => {
      const pending = pendingRequests.get(details.requestId);
      pendingRequests.delete(details.requestId);
      if (!pending || details.tabId < 0) {
        return undefined;
      }

      const contentTypeHeader = details.responseHeaders?.find(
        (h) => h.name.toLowerCase() === 'content-type',
      )?.value;
      if (!contentTypeHeader) {
        return undefined;
      }

      const classification = classifyStreamUrl(
        details.url,
        contentTypeHeader,
        pending.resourceType,
      );
      if (classification) {
        ringBuffer.record(details.tabId, classification, pending.headers, details.timeStamp);
      }
      return undefined;
    },
    filter,
    ['responseHeaders'],
  );

  const cleanupRequest = (details: { requestId: string }): void => {
    pendingRequests.delete(details.requestId);
  };
  chrome.webRequest.onCompleted.addListener(cleanupRequest, filter);
  chrome.webRequest.onErrorOccurred.addListener(cleanupRequest, filter);
}

registerWebRequestListeners();

chrome.tabs.onRemoved.addListener((tabId) => {
  ringBuffer.clearTab(tabId);
  stremioCache.delete(tabId);
  tabLastOrigin.delete(tabId);
  if (activeSession?.tabId === tabId) {
    activeSession = null;
  }
});

chrome.tabs.onUpdated.addListener((tabId, changeInfo) => {
  if (!changeInfo.url) {
    return;
  }
  try {
    const nextUrl = new URL(changeInfo.url);
    const nextOrigin = `${nextUrl.origin}${nextUrl.pathname}`;
    const prevOrigin = tabLastOrigin.get(tabId);
    if (prevOrigin && prevOrigin !== nextOrigin) {
      ringBuffer.clearTab(tabId);
      stremioCache.delete(tabId);
    }
    tabLastOrigin.set(tabId, nextOrigin);
  } catch {
    // Ignore non-standard tab URLs like chrome://
  }
});

async function getActiveTab(): Promise<chrome.tabs.Tab | null> {
  const tabs = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
  return tabs[0] ?? null;
}

async function queryTabVideoState(tabId: number): Promise<ActiveTabVideoState | null> {
  try {
    const res = await chrome.tabs.sendMessage(tabId, {
      type: 'floatplay:getVideoState',
    } satisfies TabInboundMessage);
    if (res && typeof res === 'object' && 'hasVideo' in res) {
      return res as ActiveTabVideoState;
    }
  } catch {
    // Tab might not have a content script (e.g., chrome:// pages).
  }
  return null;
}

async function handleGetTabInfo(explicitTabId?: number): Promise<TabInspectionResponse> {
  const tab =
    explicitTabId !== undefined
      ? await chrome.tabs.get(explicitTabId).catch(() => null)
      : await getActiveTab();
  const tabId = tab?.id ?? null;
  const tabUrl = tab?.url ?? null;
  const tabTitle = tab?.title ?? null;

  const available = await rpcClient.isAvailable(900);
  if (available && !rpcClient.isConnected()) {
    await rpcClient.connect().catch(() => undefined);
  }

  let playbackState = rpcClient.getCachedState();
  if (available) {
    playbackState = await rpcClient.getState().catch(() => playbackState);
  }

  const streams = tabId !== null ? ringBuffer.getStreams(tabId) : [];
  const bestStream = tabId !== null ? ringBuffer.getBestStream(tabId) : null;
  const stremio = tabId !== null ? stremioCache.get(tabId) ?? null : null;
  const videoState = tabId !== null ? await queryTabVideoState(tabId) : null;

  return {
    ok: true,
    available,
    connected: rpcClient.isConnected(),
    ...(authRequiredOrigin ? { authRequiredOrigin } : {}),
    playbackState,
    tabId,
    tabUrl,
    tabTitle,
    ytdlpPreferred: tabUrl ? isYtdlpPreferredSite(tabUrl) : false,
    streams,
    bestStream,
    stremio: stremio ? { ...stremio.stremio, payload: stremio.payload } : null,
    videoState,
  };
}

async function handlePopOut(
  msg: Extract<ExtensionRuntimeMessage, { type: 'floatplay:popOut' }>,
  senderTab?: chrome.tabs.Tab,
): Promise<PopOutResult> {
  const tab = senderTab ?? (await getActiveTab());
  const tabId = tab?.id;
  if (tabId === undefined) {
    return { ok: false, error: 'No active browser tab found for pop-out' };
  }

  const pageUrl = msg.pageUrl ?? tab?.url;
  const pageTitle = msg.pageTitle ?? tab?.title;

  let videoSrc = msg.videoSrc;
  let startTimeSec = msg.startTimeSec;
  let subtitles = msg.subtitles;

  // If triggered from Popup, collect live timestamp & pause the active tab `<video>`.
  if (senderTab === undefined) {
    const videoState = await queryTabVideoState(tabId);
    if (videoState?.hasVideo) {
      videoSrc = videoSrc ?? videoState.src;
      startTimeSec = startTimeSec ?? videoState.currentTime;
      subtitles = subtitles ?? videoState.subtitles;
      await chrome.tabs
        .sendMessage(tabId, { type: 'floatplay:pauseVideo' } satisfies TabInboundMessage)
        .catch(() => undefined);
    }

    const freshStremio = await chrome.tabs
      .sendMessage(tabId, {
        type: 'floatplay:collectStremioMedia',
        startTimeSec,
      } satisfies TabInboundMessage)
      .catch(() => null);
    if (
      freshStremio &&
      typeof freshStremio === 'object' &&
      'stremio' in freshStremio
    ) {
      const typed = freshStremio as {
        stremio: CachedStremioTabState['stremio'];
        payload?: CachedStremioTabState['payload'];
      };
      stremioCache.set(tabId, {
        stremio: typed.stremio,
        payload: typed.payload,
        updatedAt: Date.now(),
      });
    }
  }

  const resolved = resolvePopOutPayload({
    tabId,
    pageUrl,
    pageTitle,
    videoSrc,
    startTimeSec,
    subtitles,
    preferredStreamUrl: msg.preferredStreamUrl,
    explicitPayload: msg.payload,
    resolveWithYtdlp: msg.resolveWithYtdlp,
    ringBuffer,
    stremioState: stremioCache.get(tabId),
  });

  if (!resolved) {
    return {
      ok: false,
      error: 'No playable stream or HTTP(S) page URL found on this tab',
    };
  }

  lastWakeTargetTabId = tabId;
  activeSession = {
    tabId,
    mediaUrl: resolved.payload.url,
    pageUrl,
  };

  try {
    await rpcClient.open(resolved.payload, {
      resolveWithYtdlp: resolved.resolveWithYtdlp,
      wakeFallback: 'play',
    });
    return {
      ok: true,
      launchedUrl: resolved.payload.url,
      resolveWithYtdlp: resolved.resolveWithYtdlp,
    };
  } catch (err) {
    const code = (err as { code?: string } | null)?.code;
    // If floatplay://play already launched the desktop app, don't fail just because
    // the background WebSocket timed out waiting on the browser protocol dialog.
    if (code === 'CONNECT_TIMEOUT' || code === 'WAKE_TIMEOUT') {
      return {
        ok: true,
        launchedUrl: resolved.payload.url,
        resolveWithYtdlp: resolved.resolveWithYtdlp,
      };
    }
    activeSession = null;
    const message = err instanceof Error ? err.message : 'Failed to open media in FloatPlay';
    return { ok: false, error: message };
  }
}

async function handleControl(action: ControlAction): Promise<{ ok: boolean; error?: string }> {
  try {
    if (!rpcClient.isConnected()) {
      await rpcClient.connect();
    }

    switch (action.kind) {
      case 'reconnect':
        return { ok: true };
      case 'setModifiers':
        await rpcClient.setModifiers(action.modifiers);
        return { ok: true };
      case 'resetModifiers':
        await rpcClient.resetModifiers();
        return { ok: true };
      case 'setWindowMode':
        await rpcClient.setWindowMode(action.mode);
        return { ok: true };
      case 'setOpacity':
        await rpcClient.setOpacity(action.opacity);
        return { ok: true };
      case 'togglePause':
        await rpcClient.togglePause();
        return { ok: true };
      case 'seek':
        await rpcClient.seek(action.timeSec, action.relative);
        return { ok: true };
      case 'closeMedia':
        await rpcClient.close();
        return { ok: true };
    }
  } catch (err) {
    return {
      ok: false,
      error: err instanceof Error ? err.message : 'FloatPlay control command failed',
    };
  }
}

chrome.runtime.onMessage.addListener(
  (
    message: ExtensionRuntimeMessage,
    sender: chrome.runtime.MessageSender,
    sendResponse: (response?: unknown) => void,
  ) => {
    if (!message || typeof message !== 'object' || !('type' in message)) {
      return false;
    }

    switch (message.type) {
      case 'floatplay:getTabInfo':
        void handleGetTabInfo(message.tabId).then(sendResponse);
        return true;

      case 'floatplay:popOut':
        void handlePopOut(message, sender.tab).then(sendResponse);
        return true;

      case 'floatplay:stremioState': {
        const tabId = sender.tab?.id;
        if (tabId !== undefined) {
          stremioCache.set(tabId, {
            stremio: message.stremio,
            payload: message.payload,
            updatedAt: Date.now(),
          });
        }
        sendResponse({ ok: true });
        return false;
      }

      case 'floatplay:control':
        void handleControl(message.action).then(sendResponse);
        return true;

      default:
        return false;
    }
  },
);

chrome.commands?.onCommand.addListener((command) => {
  if (command !== 'popout-floatplay') return;
  void (async () => {
    const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
    if (!tab?.id || !tab.url) return;
    let videoState: ActiveTabVideoState | null = null;
    try {
      videoState = (await chrome.tabs.sendMessage(tab.id, {
        type: 'floatplay:getVideoState',
      })) as ActiveTabVideoState;
      if (videoState?.hasVideo) {
        await chrome.tabs.sendMessage(tab.id, { type: 'floatplay:pauseVideo' });
      }
    } catch {
      // Content script may not be injected on restricted pages; fall back to tab URL/sniffed streams.
    }
    await handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: tab.url,
        pageTitle: videoState?.title ?? tab.title,
        ...(videoState?.src ? { videoSrc: videoState.src } : {}),
        ...(videoState && Number.isFinite(videoState.currentTime)
          ? { startTimeSec: videoState.currentTime }
          : {}),
        ...(videoState?.subtitles?.length ? { subtitles: videoState.subtitles } : {}),
      },
      tab,
    );
  })();
});
