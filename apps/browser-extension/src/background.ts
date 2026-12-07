import {
  FLOATPLAY_RPC_HTTP_URL,
  FLOATPLAY_RPC_WS_URL,
  type OpenMediaPayload,
  type PlaybackState,
} from '@floatplay/protocol';
import {
  FloatPlayClient,
  type FloatPlayEventListener,
  type OpenMediaOptions,
} from '@floatplay/web-sdk';
import type {
  ActiveTabVideoState,
  ContextVideoCaptureResponse,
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
  extractYouTubeVideoId,
  isDrmStreamingSite,
  isLiveStreamPageUrl,
  isPrefetchableYouTubeUrl,
  isYtdlpPreferredSite,
} from './lib/sniffer.ts';
import { isStremioWebUrl } from './lib/stremio.ts';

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
  isLive?: boolean;
}

export interface BackgroundRpcClient {
  isConnected(): boolean;
  isAvailable(timeoutMs?: number): Promise<boolean>;
  connect(): Promise<void>;
  prefetch?: FloatPlayClient['prefetch'];
  open(payload: OpenMediaPayload, options?: OpenMediaOptions): Promise<void>;
  getState(): Promise<PlaybackState>;
  getCachedState(): PlaybackState | null;
  setModifiers: FloatPlayClient['setModifiers'];
  resetModifiers: FloatPlayClient['resetModifiers'];
  setWindowMode: FloatPlayClient['setWindowMode'];
  setOpacity: FloatPlayClient['setOpacity'];
  togglePause: FloatPlayClient['togglePause'];
  seek: FloatPlayClient['seek'];
  close: FloatPlayClient['close'];
  on<K extends 'authRequired' | 'authResult' | 'closed'>(
    event: K,
    cb: FloatPlayEventListener<K>,
  ): () => void;
}

export interface ChromeApiSubset {
  runtime: Pick<typeof chrome.runtime, 'onMessage'> & {
    onStartup?: typeof chrome.runtime.onStartup;
    onInstalled?: typeof chrome.runtime.onInstalled;
    getURL?: typeof chrome.runtime.getURL;
  };
  tabs: Pick<
    typeof chrome.tabs,
    'query' | 'get' | 'sendMessage' | 'create' | 'remove' | 'onRemoved' | 'onUpdated'
  > & {
    onActivated?: typeof chrome.tabs.onActivated;
  };
  webRequest: Pick<
    typeof chrome.webRequest,
    'onBeforeSendHeaders' | 'onHeadersReceived' | 'onCompleted' | 'onErrorOccurred'
  >;
  commands?: Pick<typeof chrome.commands, 'onCommand'>;
  contextMenus?: Pick<typeof chrome.contextMenus, 'create' | 'removeAll' | 'onClicked'>;
  storage?: {
    local?: {
      get: (
        keys: string,
        callback?: (items: Record<string, unknown>) => void,
      ) => unknown;
      set: (items: Record<string, unknown>) => unknown;
    };
    onChanged?: {
      addListener: (
        callback: (
          changes: { [key: string]: { oldValue?: unknown; newValue?: unknown } },
          areaName: string,
        ) => void,
      ) => void;
    };
  };
  action?: {
    setBadgeText?: (details: { text: string; tabId?: number }) => unknown;
    setBadgeBackgroundColor?: (details: {
      color: string | [number, number, number, number];
      tabId?: number;
    }) => unknown;
  };
}

export interface BackgroundControllerOptions {
  chromeApi: ChromeApiSubset;
  rpcClient?: BackgroundRpcClient;
  warmCooldownMs?: number;
  warmProbeTimeoutMs?: number;
  prefetchCooldownMs?: number;
  now?: () => number;
}

const MAX_PENDING_HEADERS = 500;
const STALE_PENDING_MS = 60_000;
const DEFAULT_WARM_COOLDOWN_MS = 4000;
const DEFAULT_WARM_PROBE_TIMEOUT_MS = 150;
const DEFAULT_PREFETCH_COOLDOWN_MS = 90_000;
const MAX_PREFETCHED_VIDEOS = 50;

export const STREMIO_CONTEXT_MENU_ID = 'floatplay-stremio-popout';
export const STREMIO_CONTEXT_MENU_TITLE = 'Pop out to FloatPlay';
export const STREMIO_CONTEXT_MENU_DOCUMENT_URL_PATTERNS = [
  '*://web.stremio.com/*',
  '*://app.stremio.com/*',
  '*://strem.io/*',
  '*://*.strem.io/*',
] as const;

function resolveExtensionOrigin(chromeApi?: ChromeApiSubset): string {
  try {
    if (chromeApi?.runtime?.getURL) {
      return new URL(chromeApi.runtime.getURL('')).origin;
    }
  } catch {
    // Fall back to static extension origin outside browser runtime.
  }
  return 'chrome-extension://floatplay';
}

export function createBackgroundController(options: BackgroundControllerOptions) {
  const { chromeApi } = options;
  const warmCooldownMs = options.warmCooldownMs ?? DEFAULT_WARM_COOLDOWN_MS;
  const warmProbeTimeoutMs = options.warmProbeTimeoutMs ?? DEFAULT_WARM_PROBE_TIMEOUT_MS;
  const prefetchCooldownMs = options.prefetchCooldownMs ?? DEFAULT_PREFETCH_COOLDOWN_MS;
  const now = options.now ?? (() => Date.now());

  const ringBuffer = new TabStreamRingBuffer(25);
  const pendingRequests = new Map<string, PendingRequestInfo>();
  const stremioCache = new Map<number, CachedStremioTabState>();
  const tabLastOrigin = new Map<number, string>();
  const prefetchedVideos = new Map<string, number>();

  let activeSession: ActivePopOutSession | null = null;
  let authRequiredOrigin: string | undefined;
  let lastWakeTargetTabId: number | undefined;
  let warmPromise: Promise<boolean> | null = null;
  let lastWarmFailureAt = -Infinity;
  let extensionEnabled = true;
  let hasExplicitEnabledUpdate = false;
  let contextMenuSyncSeq = 0;

  const syncContextMenus = (): void => {
    const menus = chromeApi.contextMenus;
    if (!menus) {
      return;
    }
    const seq = ++contextMenuSyncSeq;
    let created = false;
    const createMenuItem = (): void => {
      if (created || seq !== contextMenuSyncSeq) {
        return;
      }
      created = true;
      try {
        menus.create(
          {
            id: STREMIO_CONTEXT_MENU_ID,
            title: STREMIO_CONTEXT_MENU_TITLE,
            contexts: ['video', 'page', 'link'],
            documentUrlPatterns: [...STREMIO_CONTEXT_MENU_DOCUMENT_URL_PATTERNS],
          },
          () => {
            void (chromeApi.runtime as { lastError?: unknown }).lastError;
          },
        );
      } catch {
        // Ignore context menu registration errors in restricted contexts.
      }
    };

    try {
      if (typeof menus.removeAll === 'function') {
        const maybePromise = menus.removeAll(() => {
          createMenuItem();
        }) as unknown;
        if (
          maybePromise &&
          typeof (maybePromise as Promise<unknown>).then === 'function'
        ) {
          void (maybePromise as Promise<unknown>).then(createMenuItem, createMenuItem);
        }
      } else {
        createMenuItem();
      }
    } catch {
      createMenuItem();
    }
  };

  const updateActionBadge = (enabled: boolean): void => {
    try {
      void Promise.resolve(
        chromeApi.action?.setBadgeText?.({ text: enabled ? '' : 'OFF' }),
      ).catch(() => undefined);
      if (!enabled) {
        void Promise.resolve(
          chromeApi.action?.setBadgeBackgroundColor?.({ color: '#e11d48' }),
        ).catch(() => undefined);
      }
    } catch {
      // Ignore action badge errors outside browser environments.
    }
  };

  const applyHydratedExtensionEnabled = (enabled: boolean): void => {
    if (hasExplicitEnabledUpdate) {
      return;
    }
    extensionEnabled = enabled;
    updateActionBadge(extensionEnabled);
  };

  const hydrateExtensionEnabled = (): Promise<void> => {
    const storageLocal = chromeApi.storage?.local;
    if (!storageLocal?.get) {
      return Promise.resolve();
    }

    return new Promise((resolve) => {
      let settled = false;
      const finish = (items?: Record<string, unknown>): void => {
        if (settled) {
          return;
        }
        settled = true;
        if (items && typeof items.extensionEnabled === 'boolean') {
          applyHydratedExtensionEnabled(items.extensionEnabled);
        }
        resolve();
      };

      try {
        const maybePromise = storageLocal.get('extensionEnabled', (items) => {
          finish(items);
        });
        if (
          maybePromise &&
          typeof (maybePromise as Promise<Record<string, unknown>>).then === 'function'
        ) {
          void (maybePromise as Promise<Record<string, unknown>>)
            .then((items) => finish(items))
            .catch(() => finish());
        } else if (maybePromise === undefined) {
          // Callback-only implementations call finish() synchronously or shortly after.
          setTimeout(() => finish(), 0);
        }
      } catch {
        finish();
      }
    });
  };

  const initialHydrationPromise = hydrateExtensionEnabled();

  const launchFloatPlayUri = async (uri: string, preferredTabId?: number): Promise<void> => {
    if (preferredTabId !== undefined && preferredTabId >= 0) {
      try {
        await chromeApi.tabs.sendMessage(preferredTabId, {
          type: 'floatplay:launchUri',
          uri,
        } satisfies TabInboundMessage);
        return;
      } catch {
        // Fall back to opening a transient background tab if content script is unavailable.
      }
    }

    const created = await chromeApi.tabs.create({ url: uri, active: false });
    if (created?.id !== undefined) {
      const tabId = created.id;
      setTimeout(() => {
        void chromeApi.tabs.remove(tabId).catch(() => {
          // Tab may already have been closed by the user or protocol handler.
        });
      }, 1500);
    }
  };

  const rpcClient: BackgroundRpcClient =
    options.rpcClient ??
    new FloatPlayClient({
      httpUrl: FLOATPLAY_RPC_HTTP_URL,
      wsUrl: FLOATPLAY_RPC_WS_URL,
      clientName: 'floatplay-browser-extension',
      clientVersion: '0.1.0',
      origin: resolveExtensionOrigin(chromeApi),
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
    const session = activeSession;
    activeSession = null;
    if (session.isLive) {
      return;
    }
    const syncMsg: TabInboundMessage = {
      type: 'floatplay:syncTime',
      timePosSec: ev.lastTimePosSec,
      ...(ev.url ?? session.mediaUrl ? { url: ev.url ?? session.mediaUrl } : {}),
    };
    void chromeApi.tabs.sendMessage(session.tabId, syncMsg).catch(() => {
      // Originating tab may have been closed or navigated away.
    });
  });

  /**
   * Lazily and safely pre-connects `rpcClient` to `127.0.0.1:21470` when FloatPlay is already
   * running so clicking Pop Out sends `openMedia` with zero handshake round-trips.
   * Coalesces concurrent calls and throttles failed probes via `warmCooldownMs`.
   */
  const warmRpcConnection = async (opts?: { force?: boolean }): Promise<boolean> => {
    if (!opts?.force && !extensionEnabled) {
      return false;
    }
    if (rpcClient.isConnected()) {
      return true;
    }
    if (warmPromise) {
      return warmPromise;
    }
    if (!opts?.force && now() - lastWarmFailureAt < warmCooldownMs) {
      return false;
    }

    warmPromise = (async () => {
      try {
        const available = await rpcClient.isAvailable(warmProbeTimeoutMs);
        if (!available) {
          lastWarmFailureAt = now();
          return false;
        }
        if (!rpcClient.isConnected()) {
          await rpcClient.connect();
        }
        return rpcClient.isConnected();
      } catch {
        lastWarmFailureAt = now();
        return false;
      } finally {
        warmPromise = null;
      }
    })();

    return warmPromise;
  };

  /**
   * Proactively asks a running FloatPlay `local-rpc` instance to resolve and cache a YouTube
   * video URL in the background. Deduplicated per video ID via `prefetchCooldownMs`, and never
   * wakes a closed desktop app.
   */
  const prefetchYouTubeUrl = async (rawUrl: string): Promise<boolean> => {
    if (!extensionEnabled || isLiveStreamPageUrl(rawUrl)) {
      return false;
    }
    const videoId = extractYouTubeVideoId(rawUrl);
    if (!videoId || !rpcClient.prefetch) {
      return false;
    }

    const ts = now();
    const prevAt = prefetchedVideos.get(videoId);
    if (prevAt !== undefined && ts - prevAt < prefetchCooldownMs) {
      return false;
    }

    const available = rpcClient.isConnected() ? true : await warmRpcConnection();
    if (!available) {
      return false;
    }

    prefetchedVideos.set(videoId, ts);
    if (prefetchedVideos.size > MAX_PREFETCHED_VIDEOS) {
      const oldestKey = prefetchedVideos.keys().next().value;
      if (oldestKey !== undefined) {
        prefetchedVideos.delete(oldestKey);
      }
    }

    try {
      const res = await rpcClient.prefetch(rawUrl);
      if (!res?.ok) {
        prefetchedVideos.delete(videoId);
        return false;
      }
      return true;
    } catch {
      prefetchedVideos.delete(videoId);
      return false;
    }
  };

  const prunePendingRequests = (ts = now()): void => {
    if (pendingRequests.size <= MAX_PENDING_HEADERS) {
      return;
    }
    for (const [reqId, info] of pendingRequests.entries()) {
      if (ts - info.createdAt > STALE_PENDING_MS || pendingRequests.size > MAX_PENDING_HEADERS) {
        pendingRequests.delete(reqId);
      } else {
        break;
      }
    }
  };

  const getActiveTab = async (): Promise<chrome.tabs.Tab | null> => {
    const tabs = await chromeApi.tabs.query({ active: true, lastFocusedWindow: true });
    return tabs[0] ?? null;
  };

  const queryTabVideoState = async (tabId: number): Promise<ActiveTabVideoState | null> => {
    try {
      const res = await chromeApi.tabs.sendMessage(tabId, {
        type: 'floatplay:getVideoState',
      } satisfies TabInboundMessage);
      if (res && typeof res === 'object' && 'hasVideo' in res) {
        return res as ActiveTabVideoState;
      }
    } catch {
      // Tab might not have a content script (e.g., chrome:// pages).
    }
    return null;
  };

  const queryStremioMedia = async (
    tabId: number,
    startTimeSec?: number,
  ): Promise<CachedStremioTabState | null> => {
    try {
      const freshStremio = await chromeApi.tabs.sendMessage(tabId, {
        type: 'floatplay:collectStremioMedia',
        startTimeSec,
      } satisfies TabInboundMessage);
      if (
        freshStremio &&
        typeof freshStremio === 'object' &&
        'stremio' in freshStremio
      ) {
        const typed = freshStremio as {
          stremio: CachedStremioTabState['stremio'];
          payload?: CachedStremioTabState['payload'];
        };
        const entry: CachedStremioTabState = {
          stremio: typed.stremio,
          payload: typed.payload,
          updatedAt: now(),
        };
        stremioCache.set(tabId, entry);
        return entry;
      }
    } catch {
      // Tab is not Stremio Web or content script is unavailable.
    }
    return null;
  };

  const setExtensionEnabled = async (
    enabled: boolean,
  ): Promise<{ ok: true; extensionEnabled: boolean }> => {
    hasExplicitEnabledUpdate = true;
    extensionEnabled = Boolean(enabled);
    updateActionBadge(extensionEnabled);

    try {
      await Promise.resolve(chromeApi.storage?.local?.set?.({ extensionEnabled }));
    } catch {
      // Ignore storage write errors in restricted contexts.
    }

    try {
      const tabs = await chromeApi.tabs.query({});
      await Promise.allSettled(
        tabs
          .filter((t): t is chrome.tabs.Tab & { id: number } => typeof t.id === 'number')
          .map((t) =>
            chromeApi.tabs.sendMessage(t.id, {
              type: 'floatplay:setExtensionEnabled',
              enabled: extensionEnabled,
            } satisfies TabInboundMessage),
          ),
      );
    } catch {
      // Ignore tab broadcast errors.
    }

    if (extensionEnabled) {
      void warmRpcConnection();
    }

    return { ok: true, extensionEnabled };
  };

  const handleGetTabInfo = async (explicitTabId?: number): Promise<TabInspectionResponse> => {
    await initialHydrationPromise;

    // Run RPC health/state hydration concurrently with active-tab lookup + content script query.
    const rpcInfoPromise = (async () => {
      const available = rpcClient.isConnected()
        ? true
        : await warmRpcConnection({ force: true });
      let playbackState = rpcClient.getCachedState();
      if (available) {
        playbackState = await rpcClient.getState().catch(() => playbackState);
      }
      return { available, playbackState };
    })();

    const tabInfoPromise = (async () => {
      const tab =
        explicitTabId !== undefined
          ? await chromeApi.tabs.get(explicitTabId).catch(() => null)
          : await getActiveTab();
      const tabId = tab?.id ?? null;
      const videoState = tabId !== null ? await queryTabVideoState(tabId) : null;
      return { tab, tabId, videoState };
    })();

    const [rpcInfo, tabInfo] = await Promise.all([rpcInfoPromise, tabInfoPromise]);
    const { tab, tabId, videoState } = tabInfo;
    const tabUrl = tab?.url ?? null;
    const tabTitle = tab?.title ?? null;

    const streams = tabId !== null ? ringBuffer.getStreams(tabId) : [];
    const bestStream = tabId !== null ? ringBuffer.getBestStream(tabId) : null;
    const stremio = tabId !== null ? stremioCache.get(tabId) ?? null : null;

    if (extensionEnabled && rpcInfo.available && tabUrl && isPrefetchableYouTubeUrl(tabUrl)) {
      void prefetchYouTubeUrl(tabUrl);
    }

    return {
      ok: true,
      extensionEnabled,
      available: rpcInfo.available,
      connected: rpcClient.isConnected(),
      ...(authRequiredOrigin ? { authRequiredOrigin } : {}),
      playbackState: rpcInfo.playbackState,
      tabId,
      tabUrl,
      tabTitle,
      ytdlpPreferred: tabUrl ? isYtdlpPreferredSite(tabUrl) : false,
      drmStreamingSite: tabUrl ? isDrmStreamingSite(tabUrl) : false,
      streams,
      bestStream,
      stremio: stremio ? { ...stremio.stremio, payload: stremio.payload } : null,
      videoState,
    };
  };

  const handlePopOut = async (
    msg: Extract<ExtensionRuntimeMessage, { type: 'floatplay:popOut' }>,
    senderTab?: chrome.tabs.Tab,
  ): Promise<PopOutResult> => {
    // Only join an already in-flight warm handshake or warm in parallel with popup tab queries;
    // avoid double-probing localhost if desktop is closed when triggered from content script.
    const warmTask = rpcClient.isConnected()
      ? Promise.resolve(true)
      : warmPromise
        ? warmPromise
        : senderTab === undefined
          ? warmRpcConnection()
          : Promise.resolve(false);

    const tab = senderTab ?? (await getActiveTab());
    const tabId = tab?.id;
    if (tabId === undefined) {
      return { ok: false, error: 'No active browser tab found for pop-out' };
    }

    const pageUrl = msg.pageUrl ?? tab?.url;
    const pageTitle = msg.pageTitle ?? tab?.title;

    let videoSrc = msg.videoSrc;
    let startTimeSec = msg.startTimeSec;
    let isLive = msg.isLive;
    let subtitles = msg.subtitles;
    let pausePromise: Promise<unknown> | null = null;

    // If triggered from Popup, query video state & (only on Stremio tabs) Stremio metadata concurrently.
    if (senderTab === undefined) {
      const shouldQueryStremio = !pageUrl || isStremioWebUrl(pageUrl);
      const [videoState] = await Promise.all([
        queryTabVideoState(tabId),
        shouldQueryStremio ? queryStremioMedia(tabId, msg.startTimeSec) : Promise.resolve(null),
      ]);
      if (videoState?.hasVideo) {
        videoSrc = videoSrc ?? videoState.src;
        isLive = isLive ?? videoState.isLive;
        if (!isLive) {
          startTimeSec = startTimeSec ?? videoState.currentTime;
        }
        subtitles = subtitles ?? videoState.subtitles;
        pausePromise = chromeApi.tabs
          .sendMessage(tabId, { type: 'floatplay:pauseVideo' } satisfies TabInboundMessage)
          .catch(() => undefined);
      }
    }

    const resolved = resolvePopOutPayload({
      tabId,
      pageUrl,
      pageTitle,
      videoSrc,
      startTimeSec,
      isLive,
      subtitles,
      preferredStreamUrl: msg.preferredStreamUrl,
      explicitPayload: msg.payload,
      resolveWithYtdlp: msg.resolveWithYtdlp,
      ringBuffer,
      stremioState: stremioCache.get(tabId),
    });

    if (!resolved) {
      await pausePromise;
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
      isLive: Boolean(resolved.payload.isLive),
    };

    try {
      await warmTask;
      const openPromise = rpcClient.open(resolved.payload, {
        resolveWithYtdlp: resolved.resolveWithYtdlp,
        wakeFallback: 'play',
      });
      if (pausePromise) {
        await Promise.all([openPromise, pausePromise]);
      } else {
        await openPromise;
      }
      return {
        ok: true,
        launchedUrl: resolved.payload.url,
        resolveWithYtdlp: resolved.resolveWithYtdlp,
      };
    } catch (err) {
      await pausePromise;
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
  };

  const handleControl = async (
    action: ControlAction,
  ): Promise<{ ok: boolean; error?: string }> => {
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
  };

  const registerListeners = (): void => {
    const beforeSendHandler = (
      details: chrome.webRequest.WebRequestHeadersDetails,
    ): chrome.webRequest.BlockingResponse | undefined => {
      if (!extensionEnabled || details.tabId < 0) {
        return undefined;
      }

      const headers = extractPlaybackHeaders(details.requestHeaders);
      const classification = classifyStreamUrl(details.url, undefined, details.type);
      if (classification) {
        ringBuffer.record(details.tabId, classification, headers, details.timeStamp);
        void warmRpcConnection();
      } else if (
        details.type === 'xmlhttprequest' ||
        details.type === 'media' ||
        details.type === 'other'
      ) {
        prunePendingRequests();
        pendingRequests.set(details.requestId, {
          tabId: details.tabId,
          url: details.url,
          headers,
          resourceType: details.type,
          createdAt: now(),
        });
      }
      return undefined;
    };

    const filter: chrome.webRequest.RequestFilter = { urls: ['<all_urls>'] };
    try {
      chromeApi.webRequest.onBeforeSendHeaders.addListener(beforeSendHandler, filter, [
        'requestHeaders',
        'extraHeaders',
      ]);
    } catch {
      chromeApi.webRequest.onBeforeSendHeaders.addListener(beforeSendHandler, filter, [
        'requestHeaders',
      ]);
    }

    chromeApi.webRequest.onHeadersReceived.addListener(
      (details) => {
        const pending = pendingRequests.get(details.requestId);
        pendingRequests.delete(details.requestId);
        if (!extensionEnabled || !pending || details.tabId < 0) {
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
          void warmRpcConnection();
        }
        return undefined;
      },
      filter,
      ['responseHeaders'],
    );

    const cleanupRequest = (details: { requestId: string }): void => {
      pendingRequests.delete(details.requestId);
    };
    chromeApi.webRequest.onCompleted.addListener(cleanupRequest, filter);
    chromeApi.webRequest.onErrorOccurred.addListener(cleanupRequest, filter);

    chromeApi.tabs.onRemoved.addListener((tabId) => {
      ringBuffer.clearTab(tabId);
      stremioCache.delete(tabId);
      tabLastOrigin.delete(tabId);
      if (activeSession?.tabId === tabId) {
        activeSession = null;
      }
    });

    chromeApi.tabs.onUpdated.addListener((tabId, changeInfo, tab) => {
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
        if (!extensionEnabled) {
          return;
        }
        if (isYtdlpPreferredSite(changeInfo.url) || isDrmStreamingSite(changeInfo.url)) {
          void warmRpcConnection();
        }
        if (tab?.active !== false && isPrefetchableYouTubeUrl(changeInfo.url)) {
          void prefetchYouTubeUrl(changeInfo.url);
        }
      } catch {
        // Ignore non-standard tab URLs like chrome://
      }
    });

    chromeApi.tabs.onActivated?.addListener((activeInfo) => {
      if (!extensionEnabled) {
        return;
      }
      void (async () => {
        const tab = await chromeApi.tabs.get(activeInfo.tabId).catch(() => null);
        const url = tab?.url;
        if (!url || !extensionEnabled) {
          return;
        }
        if (isYtdlpPreferredSite(url) || isDrmStreamingSite(url)) {
          void warmRpcConnection();
        }
        if (isPrefetchableYouTubeUrl(url)) {
          void prefetchYouTubeUrl(url);
        }
      })();
    });

    chromeApi.storage?.onChanged?.addListener((changes, areaName) => {
      if (areaName === 'local' && changes.extensionEnabled) {
        const nextVal = changes.extensionEnabled.newValue;
        hasExplicitEnabledUpdate = true;
        extensionEnabled = typeof nextVal === 'boolean' ? nextVal : true;
        updateActionBadge(extensionEnabled);
      }
    });

    chromeApi.runtime.onMessage.addListener(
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

          case 'floatplay:setExtensionEnabled':
            void setExtensionEnabled(Boolean(message.enabled)).then(sendResponse);
            return true;

          case 'floatplay:stremioState': {
            if (!extensionEnabled) {
              sendResponse({ ok: false, disabled: true });
              return false;
            }
            const tabId = sender.tab?.id;
            if (tabId !== undefined) {
              stremioCache.set(tabId, {
                stremio: message.stremio,
                payload: message.payload,
                updatedAt: now(),
              });
            }
            void warmRpcConnection();
            sendResponse({ ok: true });
            return false;
          }

          case 'floatplay:control':
            void handleControl(message.action).then(sendResponse);
            return true;

          case 'floatplay:prewarm': {
            if (!extensionEnabled) {
              sendResponse({ ok: false, disabled: true });
              return false;
            }
            const pageUrl = message.pageUrl ?? sender.tab?.url;
            void warmRpcConnection();
            if (pageUrl && isPrefetchableYouTubeUrl(pageUrl)) {
              void prefetchYouTubeUrl(pageUrl);
            }
            sendResponse({ ok: true });
            return false;
          }

          default:
            return false;
        }
      },
    );

    chromeApi.commands?.onCommand.addListener((command) => {
      if (command !== 'popout-floatplay' || !extensionEnabled) return;
      void (async () => {
        const [tab] = await chromeApi.tabs.query({ active: true, currentWindow: true });
        if (!tab?.id || !tab.url) return;
        let videoState: ActiveTabVideoState | null = null;
        try {
          videoState = (await chromeApi.tabs.sendMessage(tab.id, {
            type: 'floatplay:getVideoState',
          })) as ActiveTabVideoState;
          if (videoState?.hasVideo) {
            void chromeApi.tabs
              .sendMessage(tab.id, { type: 'floatplay:pauseVideo' })
              .catch(() => undefined);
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
            ...(!videoState?.isLive && videoState && Number.isFinite(videoState.currentTime)
              ? { startTimeSec: videoState.currentTime }
              : {}),
            ...(videoState?.isLive ? { isLive: true } : {}),
            ...(videoState?.subtitles?.length ? { subtitles: videoState.subtitles } : {}),
          },
          tab,
        );
      })();
    });

    syncContextMenus();

    chromeApi.contextMenus?.onClicked.addListener((info, tab) => {
      if (
        info.menuItemId !== STREMIO_CONTEXT_MENU_ID ||
        !extensionEnabled ||
        typeof tab?.id !== 'number' ||
        tab.id < 0 ||
        !tab.url ||
        !isStremioWebUrl(tab.url)
      ) {
        return;
      }

      void (async () => {
        const tabId = tab.id!;
        const tabUrl = tab.url!;
        let captured: ContextVideoCaptureResponse | null = null;
        try {
          const res = await chromeApi.tabs.sendMessage(tabId, {
            type: 'floatplay:captureContextVideo',
          } satisfies TabInboundMessage);
          if (res && typeof res === 'object' && 'ok' in res) {
            captured = res as ContextVideoCaptureResponse;
          }
        } catch {
          // Content script may be unavailable; fall back to cached Stremio state and sniffed headers.
        }

        const fallbackSrc =
          info.srcUrl && /^https?:\/\//i.test(info.srcUrl) ? info.srcUrl : undefined;
        const videoSrc = captured?.ok ? captured.videoSrc ?? fallbackSrc : fallbackSrc;
        const isLive = captured?.ok ? Boolean(captured.isLive) : false;
        const startTimeSec =
          captured?.ok &&
          !isLive &&
          typeof captured.currentTimeSec === 'number' &&
          Number.isFinite(captured.currentTimeSec) &&
          captured.currentTimeSec >= 0
            ? captured.currentTimeSec
            : undefined;
        const pageTitle =
          (captured?.ok && captured.pageTitle ? captured.pageTitle : undefined) ?? tab.title;

        if (!stremioCache.has(tabId) && !videoSrc) {
          await queryStremioMedia(tabId, startTimeSec);
        }

        await handlePopOut(
          {
            type: 'floatplay:popOut',
            pageUrl: tabUrl,
            ...(pageTitle ? { pageTitle } : {}),
            ...(videoSrc ? { videoSrc } : {}),
            ...(startTimeSec !== undefined ? { startTimeSec } : {}),
            ...(isLive ? { isLive: true } : {}),
          },
          tab,
        );
      })();
    });

    chromeApi.runtime.onStartup?.addListener(() => {
      syncContextMenus();
      void initialHydrationPromise.then(() => {
        updateActionBadge(extensionEnabled);
        if (extensionEnabled) {
          void warmRpcConnection();
        }
      });
    });
    chromeApi.runtime.onInstalled?.addListener(() => {
      syncContextMenus();
      void initialHydrationPromise.then(() => {
        updateActionBadge(extensionEnabled);
        if (extensionEnabled) {
          void warmRpcConnection();
        }
      });
    });
  };

  return {
    ringBuffer,
    stremioCache,
    isExtensionEnabled: () => extensionEnabled,
    setExtensionEnabled,
    ready: initialHydrationPromise,
    warmRpcConnection,
    prefetchYouTubeUrl,
    handleGetTabInfo,
    handlePopOut,
    handleControl,
    registerListeners,
  };
}

if (
  typeof chrome !== 'undefined' &&
  chrome.runtime?.onMessage &&
  chrome.webRequest?.onBeforeSendHeaders &&
  chrome.tabs?.onRemoved
) {
  const controller = createBackgroundController({ chromeApi: chrome });
  controller.registerListeners();
  void controller.ready.then(() => {
    if (controller.isExtensionEnabled()) {
      void controller.warmRpcConnection();
    }
  });
}
