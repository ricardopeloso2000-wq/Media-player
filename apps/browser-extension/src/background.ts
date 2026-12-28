import {
  FLOATPLAY_RPC_HTTP_URL,
  FLOATPLAY_RPC_WS_URL,
  isValidHttpThumbnailUrl,
  type OpenMediaPayload,
  type PlaybackState,
} from '@floatplay/protocol';
import {
  FloatPlayClient,
  FloatPlayError,
  type FloatPlayEventListener,
  type OpenMediaOptions,
} from '@floatplay/web-sdk';
import {
  checkHostPermissionSafe,
  getAllPermissionsSafe,
  readStorageKeySafe,
  requestHostPermissionDetailed,
  sendNativeMessageSafe,
  type PermissionsApiLike,
  type PermissionsSnapshot,
  type StorageReadableArea,
} from './lib/browserApi.ts';
import type {
  ActiveTabVideoState,
  AddToQueueResult,
  ContextVideoCaptureResponse,
  ControlAction,
  ExtensionRuntimeMessage,
  PendingPermissionAction,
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
import {
  buildStremioOpenMediaPayload,
  deriveStremioMetahubThumbnail,
  isStremioWebUrl,
  parseStremioWebHash,
} from './lib/stremio.ts';
import {
  extractThumbnailForUrl,
  sanitizeTabTitleFallback,
} from './lib/videoUtils.ts';
import {
  evaluateRpcMediaAgainstSession,
  syncYouTubePlayerInPage,
  type YouTubePageSyncResult,
} from './lib/youtubeSync.ts';

interface PendingRequestInfo {
  tabId: number;
  url: string;
  headers: Record<string, string>;
  resourceType: string;
  createdAt: number;
}

export interface ActivePopOutSession {
  tabId?: number;
  frameId?: number;
  mediaUrl: string;
  pageUrl?: string;
  youtubeVideoId?: string;
  isLive?: boolean;
  lastKnownTimePosSec?: number;
  lastSyncedTimePosSec?: number;
  lastSyncedAtMs?: number;
  lastFlushedTimePosSec?: number;
  updatedAtMs: number;
}

export interface BackgroundRpcClient {
  isConnected(): boolean;
  isAvailable(timeoutMs?: number): Promise<boolean>;
  connect(options?: { timeoutMs?: number }): Promise<void>;
  disconnect?: () => void;
  probeHealth?: FloatPlayClient['probeHealth'];
  probeHealthInfo?: FloatPlayClient['probeHealthInfo'];
  prefetch?: FloatPlayClient['prefetch'];
  open(payload: OpenMediaPayload, options?: OpenMediaOptions): Promise<void>;
  addToQueue?: FloatPlayClient['addToQueue'];
  getState(): Promise<PlaybackState>;
  getCachedState(): PlaybackState | null;
  setModifiers: FloatPlayClient['setModifiers'];
  resetModifiers: FloatPlayClient['resetModifiers'];
  setWindowMode: FloatPlayClient['setWindowMode'];
  setOpacity: FloatPlayClient['setOpacity'];
  togglePause: FloatPlayClient['togglePause'];
  seek: FloatPlayClient['seek'];
  close: FloatPlayClient['close'];
  on<
    K extends
      | 'authRequired'
      | 'authResult'
      | 'closed'
      | 'timePos'
      | 'paused'
      | 'state'
      | 'ready'
      | 'disconnected',
  >(
    event: K,
    cb: FloatPlayEventListener<K>,
  ): () => void;
}

export interface StorageAreaSubset {
  get: (
    keys: string | string[],
    callback?: (items: Record<string, unknown>) => void,
  ) => unknown;
  set: (items: Record<string, unknown>, callback?: () => void) => unknown;
  remove?: (keys: string | string[], callback?: () => void) => unknown;
}

export interface ScriptingExecuteInjectionLike {
  target: { tabId: number; frameIds?: number[]; allFrames?: boolean };
  world?: 'MAIN' | 'ISOLATED';
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  func?: (...args: any[]) => unknown;
  args?: unknown[];
  files?: string[];
}

export interface ChromeApiSubset {
  runtime: Pick<typeof chrome.runtime, 'onMessage'> & {
    onStartup?: typeof chrome.runtime.onStartup;
    onInstalled?: typeof chrome.runtime.onInstalled;
    onConnect?: typeof chrome.runtime.onConnect;
    getURL?: typeof chrome.runtime.getURL;
    sendNativeMessage?: (
      application: string,
      message: unknown,
      callback?: (response: unknown) => void,
    ) => unknown;
    lastError?: { message?: string };
  };
  tabs: {
    query: typeof chrome.tabs.query;
    get: typeof chrome.tabs.get;
    sendMessage: (
      tabId: number,
      message: unknown,
      options?: { frameId?: number },
    ) => Promise<unknown>;
    create: typeof chrome.tabs.create;
    update?: typeof chrome.tabs.update;
    remove: typeof chrome.tabs.remove;
    onRemoved: typeof chrome.tabs.onRemoved;
    onUpdated: typeof chrome.tabs.onUpdated;
    onActivated?: typeof chrome.tabs.onActivated;
  };
  webRequest: Pick<
    typeof chrome.webRequest,
    'onBeforeSendHeaders' | 'onHeadersReceived' | 'onCompleted' | 'onErrorOccurred'
  >;
  scripting?: {
    executeScript: (
      injection: ScriptingExecuteInjectionLike,
    ) => Promise<Array<{ result?: unknown }>>;
  };
  windows?: {
    WINDOW_ID_NONE?: number;
    onFocusChanged?: {
      addListener: (callback: (windowId: number) => void) => void;
    };
  };
  commands?: Pick<typeof chrome.commands, 'onCommand'>;
  contextMenus?: Pick<typeof chrome.contextMenus, 'create' | 'removeAll' | 'onClicked'>;
  permissions?: PermissionsApiLike;
  storage?: {
    session?: StorageAreaSubset;
    local?: StorageAreaSubset;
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
  reconnectDelaysMs?: number[];
  maxReconnectWindowMs?: number;
  now?: () => number;
}

export const FLOATPLAY_NATIVE_HOST_NAME = 'com.floatplay.host';

const MAX_PENDING_HEADERS = 500;
const STALE_PENDING_MS = 60_000;
const DEFAULT_WARM_COOLDOWN_MS = 1_500;
const DEFAULT_WARM_PROBE_TIMEOUT_MS = 500;
const DEFAULT_PREFETCH_COOLDOWN_MS = 90_000;
const MAX_PREFETCHED_VIDEOS = 50;
const ACTIVE_SESSION_STORAGE_KEY = 'floatplay:activeSession';
const ACTIVE_SESSION_MAX_AGE_MS = 24 * 60 * 60 * 1000;
const SESSION_PERSIST_THROTTLE_MS = 5_000;
const SESSION_PERSIST_MIN_DELTA_SEC = 5;
const FLUSH_MIN_DELTA_SEC = 2;
const DEFAULT_RECONNECT_DELAYS_MS = [500, 1_000, 2_000, 3_000, 5_000];
const DEFAULT_MAX_RECONNECT_WINDOW_MS = 120_000;

export const STREMIO_CONTEXT_MENU_ID = 'floatplay-stremio-popout';
export const STREMIO_CONTEXT_MENU_TITLE = 'Pop out to FloatPlay';
export const POPOUT_CONTEXT_MENU_ID = STREMIO_CONTEXT_MENU_ID;
export const POPOUT_CONTEXT_MENU_TITLE = STREMIO_CONTEXT_MENU_TITLE;
export const POPOUT_CONTEXT_MENU_DOCUMENT_URL_PATTERNS = [
  'http://*/*',
  'https://*/*',
] as const;
export const STREMIO_CONTEXT_MENU_DOCUMENT_URL_PATTERNS = [
  '*://web.stremio.com/*',
  '*://app.stremio.com/*',
  '*://strem.io/*',
  '*://*.strem.io/*',
] as const;

export const QUEUE_CONTEXT_MENU_ID = 'floatplay-add-to-queue';
export const QUEUE_CONTEXT_MENU_TITLE = 'Add to FloatPlay Queue';
export const QUEUE_CONTEXT_MENU_DOCUMENT_URL_PATTERNS = [
  'http://*/*',
  'https://*/*',
] as const;

const PENDING_PERMISSION_ACTION_MAX_TTL_MS = 60_000;

function getTabOriginPattern(url?: string | null): string | undefined {
  if (!url || !/^https?:\/\//i.test(url)) {
    return undefined;
  }
  try {
    return `${new URL(url).origin}/*`;
  } catch {
    return undefined;
  }
}

function originMatchesPattern(originPattern: string, grantedPattern: string): boolean {
  if (grantedPattern === '<all_urls>' || grantedPattern === '*://*/*') {
    return true;
  }
  if (grantedPattern === originPattern) {
    return true;
  }
  if (grantedPattern === 'http://*/*' && originPattern.startsWith('http://')) {
    return true;
  }
  if (grantedPattern === 'https://*/*' && originPattern.startsWith('https://')) {
    return true;
  }
  return false;
}

function resolveExtensionOrigin(chromeApi?: ChromeApiSubset): string {
  try {
    if (chromeApi?.runtime?.getURL) {
      const parsed = new URL(chromeApi.runtime.getURL(''));
      if (parsed.origin && parsed.origin !== 'null') {
        return parsed.origin;
      }
      if (parsed.protocol && parsed.host) {
        return `${parsed.protocol}//${parsed.host}`;
      }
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
  const reconnectDelaysMs = options.reconnectDelaysMs ?? DEFAULT_RECONNECT_DELAYS_MS;
  const maxReconnectWindowMs = options.maxReconnectWindowMs ?? DEFAULT_MAX_RECONNECT_WINDOW_MS;
  const now = options.now ?? (() => Date.now());

  const ringBuffer = new TabStreamRingBuffer(25);
  const pendingRequests = new Map<string, PendingRequestInfo>();
  const stremioCache = new Map<number, CachedStremioTabState>();
  const tabLastOrigin = new Map<number, string>();
  const prefetchedVideos = new Map<string, number>();

  let activeSession: ActivePopOutSession | null = null;
  let confirmedOverlaySession: ActivePopOutSession | null = null;
  let pendingPopOutSeq = 0;
  let pendingPopOut: {
    id: number;
    session: ActivePopOutSession;
    prevSession: ActivePopOutSession | null;
    openSettled: boolean;
    resultPromise?: Promise<PopOutResult>;
  } | null = null;
  let recentReplacedSession: {
    session: ActivePopOutSession;
    replacedAtMs: number;
  } | null = null;
  let currentRpcMediaUrl: string | undefined;
  let authRequiredOrigin: string | undefined;
  let warmPromise: Promise<boolean> | null = null;
  let warmRpcConnectionRef: ((opts?: { force?: boolean }) => Promise<boolean>) | null = null;
  let lastWarmFailureAt = -Infinity;
  let wsConnectFailureCount = 0;
  let nextWsConnectAllowedAt = -Infinity;
  let extensionEnabled = true;
  let hasExplicitEnabledUpdate = false;
  let hasExplicitSessionUpdate = false;
  let sessionHydrationDone = false;
  let lastSessionPersistAtMs = -Infinity;
  let lastPersistedTimePosSec: number | undefined;
  let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  let reconnectStartedAtMs: number | null = null;
  let reconnectAttempt = 0;
  let sessionWorkQueue: Promise<void> = Promise.resolve();
  let contextMenuSyncSeq = 0;
  let contextMenuSyncInFlight = false;
  let contextMenuSyncChain: Promise<void> = Promise.resolve();
  const inflightTabInjections = new Map<number, Promise<boolean>>();
  let hasAllUrlsPermission = false;
  let permissionCacheLoaded = false;
  const grantedOriginPatterns = new Set<string>();
  const knownMissingOrigins = new Set<string>();
  let pendingPermissionAction: PendingPermissionAction | null = null;

  const isOriginCoveredByGranted = (originPattern: string): boolean => {
    if (hasAllUrlsPermission) {
      return true;
    }
    for (const pattern of grantedOriginPatterns) {
      if (originMatchesPattern(originPattern, pattern)) {
        return true;
      }
    }
    return false;
  };

  const isOriginKnownMissing = (originPattern: string): boolean => {
    if (knownMissingOrigins.has(originPattern)) {
      return true;
    }
    return permissionCacheLoaded && !isOriginCoveredByGranted(originPattern);
  };

  const updatePermissionCache = (
    perms: PermissionsSnapshot | null | undefined,
    mode: 'replace' | 'add' | 'remove',
  ): void => {
    const origins = Array.isArray(perms?.origins) ? perms.origins : [];
    if (mode === 'replace') {
      permissionCacheLoaded = perms !== null && perms !== undefined;
      grantedOriginPatterns.clear();
      hasAllUrlsPermission = false;
      for (const origin of origins) {
        if (origin === '<all_urls>' || origin === '*://*/*') {
          hasAllUrlsPermission = true;
          knownMissingOrigins.clear();
        } else if (typeof origin === 'string' && origin.length > 0) {
          grantedOriginPatterns.add(origin);
          knownMissingOrigins.delete(origin);
        }
      }
      return;
    }
    if (mode === 'add') {
      for (const origin of origins) {
        if (origin === '<all_urls>' || origin === '*://*/*') {
          hasAllUrlsPermission = true;
          knownMissingOrigins.clear();
        } else if (typeof origin === 'string' && origin.length > 0) {
          grantedOriginPatterns.add(origin);
          for (const missing of Array.from(knownMissingOrigins)) {
            if (originMatchesPattern(missing, origin)) {
              knownMissingOrigins.delete(missing);
            }
          }
        }
      }
      return;
    }
    for (const origin of origins) {
      if (origin === '<all_urls>' || origin === '*://*/*') {
        hasAllUrlsPermission = false;
        grantedOriginPatterns.clear();
      } else if (typeof origin === 'string' && origin.length > 0) {
        grantedOriginPatterns.delete(origin);
        knownMissingOrigins.add(origin);
      }
    }
  };

  const syncPermissionCache = async (): Promise<void> => {
    const snapshot = await getAllPermissionsSafe(chromeApi);
    if (snapshot) {
      updatePermissionCache(snapshot, 'replace');
    }
  };

  const armPendingPermissionAction = (pending: PendingPermissionAction): void => {
    if (
      !pending ||
      typeof pending.nonce !== 'string' ||
      pending.nonce.length === 0 ||
      typeof pending.tabId !== 'number' ||
      pending.tabId < 0 ||
      typeof pending.originPattern !== 'string' ||
      pending.originPattern.length === 0 ||
      (pending.action !== 'popOut' && pending.action !== 'addToQueue')
    ) {
      return;
    }
    const maxExpiresAt = now() + PENDING_PERMISSION_ACTION_MAX_TTL_MS;
    pendingPermissionAction = {
      ...pending,
      expiresAt: Number.isFinite(pending.expiresAt)
        ? Math.min(pending.expiresAt, maxExpiresAt)
        : maxExpiresAt,
    };
  };

  const clearPendingPermissionAction = (nonce: string): boolean => {
    if (pendingPermissionAction && pendingPermissionAction.nonce === nonce) {
      pendingPermissionAction = null;
      return true;
    }
    return false;
  };

  const consumePendingPermissionAction = (
    perms: PermissionsSnapshot | undefined,
  ): PendingPermissionAction | null => {
    const current = pendingPermissionAction;
    if (!current) {
      return null;
    }
    if (current.expiresAt <= now()) {
      pendingPermissionAction = null;
      return null;
    }
    const addedOrigins = Array.isArray(perms?.origins) ? perms.origins : [];
    const matches =
      addedOrigins.length === 0
        ? isOriginCoveredByGranted(current.originPattern)
        : addedOrigins.some((origin) => originMatchesPattern(current.originPattern, origin));
    if (!matches) {
      return null;
    }
    pendingPermissionAction = null;
    return current;
  };

  const buildStremioFallbackFromUrl = (
    tabId: number,
    pageUrl?: string,
  ): CachedStremioTabState | undefined => {
    const existing = stremioCache.get(tabId);
    if (existing) {
      return existing;
    }
    if (!pageUrl || !isStremioWebUrl(pageUrl)) {
      return undefined;
    }
    const hashState = parseStremioWebHash(pageUrl);
    if (!hashState.isStremioWeb) {
      return undefined;
    }
    const payload = buildStremioOpenMediaPayload({ hashState });
    return {
      stremio: hashState,
      payload,
      updatedAt: now(),
    };
  };

  const runSingleContextMenuSync = (): Promise<void> => {
    const menus = chromeApi.contextMenus;
    if (!menus) {
      return Promise.resolve();
    }
    const seq = ++contextMenuSyncSeq;
    contextMenuSyncInFlight = true;
    let resolveDone!: () => void;
    const donePromise = new Promise<void>((resolve) => {
      resolveDone = resolve;
    });
    let created = false;
    const createMenuItem = (): void => {
      if (created || seq !== contextMenuSyncSeq) {
        contextMenuSyncInFlight = false;
        resolveDone();
        return;
      }
      created = true;
      try {
        const menuEntries: chrome.contextMenus.CreateProperties[] = [
          {
            id: POPOUT_CONTEXT_MENU_ID,
            title: POPOUT_CONTEXT_MENU_TITLE,
            contexts: ['video', 'page', 'link'],
            documentUrlPatterns: [...POPOUT_CONTEXT_MENU_DOCUMENT_URL_PATTERNS],
          },
          {
            id: QUEUE_CONTEXT_MENU_ID,
            title: QUEUE_CONTEXT_MENU_TITLE,
            contexts: ['video', 'link', 'page'],
            documentUrlPatterns: [...QUEUE_CONTEXT_MENU_DOCUMENT_URL_PATTERNS],
          },
        ];
        for (const menuProps of menuEntries) {
          if (isFirefoxRuntime()) {
            menus.create(menuProps);
          } else {
            menus.create(menuProps, () => {
              void (chromeApi.runtime as { lastError?: unknown }).lastError;
            });
          }
        }
      } catch {
        // Ignore context menu registration errors in restricted contexts.
      } finally {
        contextMenuSyncInFlight = false;
        resolveDone();
      }
    };

    try {
      if (typeof menus.removeAll === 'function') {
        if (isFirefoxRuntime()) {
          const maybePromise = (menus.removeAll as () => unknown)();
          if (
            maybePromise &&
            typeof (maybePromise as Promise<unknown>).then === 'function'
          ) {
            void (maybePromise as Promise<unknown>).then(createMenuItem, createMenuItem);
          } else {
            createMenuItem();
          }
        } else {
          const maybePromise = menus.removeAll(() => {
            createMenuItem();
          }) as unknown;
          if (
            maybePromise &&
            typeof (maybePromise as Promise<unknown>).then === 'function'
          ) {
            void (maybePromise as Promise<unknown>).then(createMenuItem, createMenuItem);
          }
        }
      } else {
        createMenuItem();
      }
    } catch {
      createMenuItem();
    }
    return donePromise;
  };

  const syncContextMenus = (): void => {
    if (!chromeApi.contextMenus) {
      return;
    }
    if (!contextMenuSyncInFlight) {
      contextMenuSyncChain = runSingleContextMenuSync();
    } else {
      contextMenuSyncChain = contextMenuSyncChain.then(
        () => runSingleContextMenuSync(),
        () => runSingleContextMenuSync(),
      );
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

  const hydrateExtensionEnabled = async (): Promise<void> => {
    const items = await readStorageKeySafe(
      chromeApi.storage?.local as StorageReadableArea | undefined,
      'extensionEnabled',
    );
    if (items && typeof items.extensionEnabled === 'boolean') {
      applyHydratedExtensionEnabled(items.extensionEnabled);
    }
  };

  const getSessionStorageArea = (): StorageAreaSubset | null =>
    chromeApi.storage?.session ?? chromeApi.storage?.local ?? null;

  const readStorageKey = (
    area: StorageAreaSubset,
    key: string,
  ): Promise<Record<string, unknown> | undefined> =>
    readStorageKeySafe(area as StorageReadableArea, key);

  const writeStorageKey = async (
    area: StorageAreaSubset,
    items: Record<string, unknown>,
  ): Promise<void> => {
    try {
      const maybePromise = area.set(items);
      if (maybePromise && typeof (maybePromise as Promise<unknown>).then === 'function') {
        await maybePromise;
      }
    } catch {
      // Ignore storage write errors in restricted contexts.
    }
  };

  const removeStorageKey = async (area: StorageAreaSubset, key: string): Promise<void> => {
    try {
      if (typeof area.remove === 'function') {
        const maybePromise = area.remove(key);
        if (maybePromise && typeof (maybePromise as Promise<unknown>).then === 'function') {
          await maybePromise;
        }
      } else {
        await writeStorageKey(area, { [key]: null });
      }
    } catch {
      // Ignore storage remove errors in restricted contexts.
    }
  };

  const isValidStoredSession = (raw: unknown): raw is ActivePopOutSession => {
    if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
      return false;
    }
    const rec = raw as Record<string, unknown>;
    return (
      typeof rec.mediaUrl === 'string' &&
      rec.mediaUrl.length > 0 &&
      typeof rec.updatedAtMs === 'number' &&
      Number.isFinite(rec.updatedAtMs)
    );
  };

  const saveActiveSession = async (
    session: ActivePopOutSession,
    immediate = false,
  ): Promise<void> => {
    const ts = now();
    if (!immediate) {
      const elapsed = ts - lastSessionPersistAtMs;
      const posDelta =
        session.lastKnownTimePosSec !== undefined
          ? Math.abs(session.lastKnownTimePosSec - (lastPersistedTimePosSec ?? -1))
          : 0;
      if (elapsed < SESSION_PERSIST_THROTTLE_MS && posDelta < SESSION_PERSIST_MIN_DELTA_SEC) {
        return;
      }
    }
    lastSessionPersistAtMs = ts;
    lastPersistedTimePosSec = session.lastKnownTimePosSec;
    const area = getSessionStorageArea();
    if (area) {
      await writeStorageKey(area, { [ACTIVE_SESSION_STORAGE_KEY]: { ...session } });
    }
  };

  const clearReconnectTimer = (): void => {
    if (reconnectTimer !== null) {
      clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
    reconnectStartedAtMs = null;
    reconnectAttempt = 0;
  };

  const clearActiveSession = async (): Promise<void> => {
    hasExplicitSessionUpdate = true;
    activeSession = null;
    confirmedOverlaySession = null;
    currentRpcMediaUrl = undefined;
    pendingPopOut = null;
    recentReplacedSession = null;
    lastPersistedTimePosSec = undefined;
    lastSessionPersistAtMs = -Infinity;
    clearReconnectTimer();
    const area = getSessionStorageArea();
    if (area) {
      await removeStorageKey(area, ACTIVE_SESSION_STORAGE_KEY);
    }
  };

  const setActiveSession = (session: ActivePopOutSession, immediate = true): void => {
    hasExplicitSessionUpdate = true;
    activeSession = session;
    void saveActiveSession(session, immediate);
  };

  const loadActiveSession = async (): Promise<ActivePopOutSession | null> => {
    const area = getSessionStorageArea();
    if (!area) {
      return null;
    }
    const items = await readStorageKey(area, ACTIVE_SESSION_STORAGE_KEY);
    const candidate = items?.[ACTIVE_SESSION_STORAGE_KEY];
    if (!isValidStoredSession(candidate)) {
      if (candidate !== undefined && candidate !== null) {
        await removeStorageKey(area, ACTIVE_SESSION_STORAGE_KEY);
      }
      return null;
    }
    if (now() - candidate.updatedAtMs > ACTIVE_SESSION_MAX_AGE_MS) {
      await removeStorageKey(area, ACTIVE_SESSION_STORAGE_KEY);
      return null;
    }
    return { ...candidate };
  };

  let sessionHydrationPromise: Promise<void> | null = null;
  const ensureSessionHydrated = (): Promise<void> => {
    if (sessionHydrationDone) {
      return Promise.resolve();
    }
    if (!sessionHydrationPromise) {
      sessionHydrationPromise = (async () => {
        const restored = await loadActiveSession();
        if (!hasExplicitSessionUpdate && restored) {
          activeSession = restored;
          lastPersistedTimePosSec = restored.lastKnownTimePosSec;
          lastSessionPersistAtMs = restored.updatedAtMs;
        }
        sessionHydrationDone = true;
      })();
    }
    return sessionHydrationPromise;
  };

  const initialHydrationPromise = Promise.all([
    hydrateExtensionEnabled(),
    ensureSessionHydrated(),
    syncPermissionCache(),
  ]).then(() => {
    if (activeSession && !activeSession.isLive && !rpcClient.isConnected()) {
      const warmFn = warmRpcConnectionRef;
      if (warmFn) {
        void warmFn({ force: true }).then(async (ok) => {
          if (ok && rpcClient.isConnected()) {
            const st = rpcClient.getCachedState() ?? (await getStateBounded(500));
            if (st) {
              await enqueueSessionWork(() => handleRpcStateEvent(st));
            }
          } else if (activeSession && !activeSession.isLive && !rpcClient.isConnected()) {
            scheduleSessionReconnect();
          }
        });
      } else {
        scheduleSessionReconnect();
      }
    }
  });

  const isFirefoxRuntime = (): boolean => {
    try {
      return Boolean(chromeApi.runtime?.getURL?.('').startsWith('moz-extension://'));
    } catch {
      return false;
    }
  };

  const wakeDesktopViaNativeHost = async (): Promise<void> => {
    const res = await sendNativeMessageSafe<{
      ok?: boolean;
      error?: string;
      alreadyRunning?: boolean;
      launched?: boolean;
    }>(chromeApi, FLOATPLAY_NATIVE_HOST_NAME, { type: 'wake' });
    if (!res.ok) {
      throw new FloatPlayError(
        'NATIVE_HOST_UNAVAILABLE',
        `FloatPlay is not running and its browser launcher is not registered yet (${res.error}). Open FloatPlay once to enable instant launching.`,
      );
    }
    if (res.response && res.response.ok === false) {
      throw new FloatPlayError(
        'NATIVE_HOST_ERROR',
        res.response.error || 'FloatPlay native launcher failed to start FloatPlay.',
      );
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
      wakeTimeoutMs: 20_000,
      launchUri: async () => {
        await wakeDesktopViaNativeHost();
      },
    });

  const enqueueSessionWork = (fn: () => Promise<void> | void): Promise<void> => {
    const next = sessionWorkQueue.then(fn, fn);
    sessionWorkQueue = next.catch(() => undefined);
    return next;
  };

  const sendFallbackSyncMessage = (
    tabId: number,
    timePosSec: number,
    url: string,
    frameId?: number,
  ): Promise<unknown> => {
    const syncMsg: TabInboundMessage = {
      type: 'floatplay:syncTime',
      timePosSec,
      url,
    };
    const sendPromise =
      frameId !== undefined
        ? chromeApi.tabs.sendMessage(tabId, syncMsg, { frameId })
        : chromeApi.tabs.sendMessage(tabId, syncMsg);
    return sendPromise.catch(() => {
      // Originating tab may have been closed or restricted.
    });
  };

  const resolveYouTubeTarget = async (
    session: ActivePopOutSession,
  ): Promise<{ tabId: number; frameId?: number } | null> => {
    const videoId = session.youtubeVideoId;
    if (!videoId) {
      return null;
    }

    if (session.tabId !== undefined) {
      const existingTab = await chromeApi.tabs.get(session.tabId).catch(() => null);
      if (existingTab && !existingTab.discarded) {
        if (session.frameId !== undefined && session.frameId > 0) {
          return { tabId: session.tabId, frameId: session.frameId };
        }
        if (existingTab.url && extractYouTubeVideoId(existingTab.url) === videoId) {
          return {
            tabId: session.tabId,
            ...(session.frameId !== undefined ? { frameId: session.frameId } : {}),
          };
        }
      }
    }

    let tabs: chrome.tabs.Tab[] = [];
    try {
      tabs = await chromeApi.tabs.query({ url: ['*://*.youtube.com/*', '*://youtu.be/*'] });
    } catch {
      try {
        tabs = await chromeApi.tabs.query({});
      } catch {
        tabs = [];
      }
    }

    const candidates = tabs
      .filter(
        (t): t is chrome.tabs.Tab & { id: number; url: string } =>
          !t.discarded &&
          typeof t.id === 'number' &&
          typeof t.url === 'string' &&
          extractYouTubeVideoId(t.url) === videoId,
      )
      .sort((a, b) => {
        if (Boolean(b.active) !== Boolean(a.active)) {
          return b.active ? 1 : -1;
        }
        const aAccessed = (a as { lastAccessed?: number }).lastAccessed ?? 0;
        const bAccessed = (b as { lastAccessed?: number }).lastAccessed ?? 0;
        if (bAccessed !== aAccessed) {
          return bAccessed - aAccessed;
        }
        return b.id - a.id;
      });

    const chosen = candidates[0];
    if (!chosen) {
      return null;
    }
    session.tabId = chosen.id;
    session.frameId = undefined;
    void saveActiveSession(session, true);
    return { tabId: chosen.id };
  };

  const syncSessionToTab = async (
    session: ActivePopOutSession,
    timePosSec: number,
    flushWatchtime: boolean,
  ): Promise<boolean> => {
    if (session.isLive || !Number.isFinite(timePosSec) || timePosSec < 0) {
      return false;
    }

    const syncUrl = session.pageUrl ?? session.mediaUrl;
    if (!session.youtubeVideoId) {
      if (session.tabId === undefined) {
        return false;
      }
      await sendFallbackSyncMessage(session.tabId, timePosSec, syncUrl, session.frameId);
      return true;
    }

    const target = await resolveYouTubeTarget(session);
    if (!target) {
      return false;
    }

    if (chromeApi.scripting?.executeScript) {
      try {
        const results = await chromeApi.scripting.executeScript({
          target: {
            tabId: target.tabId,
            ...(target.frameId !== undefined ? { frameIds: [target.frameId] } : {}),
          },
          world: 'MAIN',
          func: syncYouTubePlayerInPage,
          args: [session.youtubeVideoId, timePosSec, flushWatchtime],
        });
        const syncRes = results?.[0]?.result as YouTubePageSyncResult | undefined;
        if (syncRes?.ok) {
          return true;
        }
        if (
          syncRes?.reason === 'video-mismatch' ||
          syncRes?.reason === 'ad-showing' ||
          syncRes?.reason === 'already-playing'
        ) {
          return false;
        }
      } catch {
        // Fall back to isolated-world content script message below.
      }
    }

    await sendFallbackSyncMessage(target.tabId, timePosSec, syncUrl, target.frameId);
    return true;
  };

  const sendPipOverlayToSession = async (
    session: ActivePopOutSession,
    active: boolean,
    opts?: { timePosSec?: number; resumeInTab?: boolean; opening?: boolean },
  ): Promise<void> => {
    let target: { tabId: number; frameId?: number } | null = null;
    if (session.youtubeVideoId) {
      target = await resolveYouTubeTarget(session);
      if (!target && !active && session.tabId !== undefined) {
        target = {
          tabId: session.tabId,
          ...(session.frameId !== undefined ? { frameId: session.frameId } : {}),
        };
      }
    } else if (session.tabId !== undefined) {
      target = {
        tabId: session.tabId,
        ...(session.frameId !== undefined ? { frameId: session.frameId } : {}),
      };
    }
    if (!target) {
      return;
    }

    const msg: TabInboundMessage = {
      type: 'floatplay:pipOverlay',
      active,
      url: session.pageUrl ?? session.mediaUrl,
      ...(opts?.timePosSec !== undefined && Number.isFinite(opts.timePosSec)
        ? { timePosSec: opts.timePosSec }
        : {}),
      ...(opts?.resumeInTab ? { resumeInTab: true } : {}),
      ...(opts?.opening ? { opening: true } : {}),
    };
    try {
      await Promise.resolve(
        target.frameId !== undefined
          ? chromeApi.tabs.sendMessage(target.tabId, msg, { frameId: target.frameId })
          : chromeApi.tabs.sendMessage(target.tabId, msg),
      );
    } catch {
      if (!active && target.frameId !== undefined) {
        try {
          await Promise.resolve(chromeApi.tabs.sendMessage(target.tabId, msg));
        } catch {
          // Tab may already be closed or have no content script receiver.
        }
      }
    }
  };

  const syncReplacedSessionIfNeeded = async (
    replaced: ActivePopOutSession,
    candidateTimeSec?: number,
  ): Promise<void> => {
    const timeToFlush =
      candidateTimeSec !== undefined && Number.isFinite(candidateTimeSec) && candidateTimeSec > 0
        ? candidateTimeSec
        : replaced.lastKnownTimePosSec;
    await sendPipOverlayToSession(replaced, false, { timePosSec: timeToFlush });
    if (!replaced.isLive && timeToFlush !== undefined && timeToFlush > 0) {
      const needsFlush =
        replaced.lastFlushedTimePosSec === undefined ||
        Math.abs(timeToFlush - replaced.lastFlushedTimePosSec) >= FLUSH_MIN_DELTA_SEC;
      if (needsFlush) {
        const synced = await syncSessionToTab(replaced, timeToFlush, true);
        if (synced) {
          replaced.lastSyncedTimePosSec = timeToFlush;
          replaced.lastFlushedTimePosSec = timeToFlush;
        }
      }
    }
  };

  function scheduleSessionReconnect(): void {
    if (!activeSession || activeSession.isLive || rpcClient.isConnected()) {
      clearReconnectTimer();
      return;
    }
    if (reconnectTimer !== null) {
      return;
    }
    const startedAt = reconnectStartedAtMs ?? now();
    reconnectStartedAtMs = startedAt;
    if (now() - startedAt >= maxReconnectWindowMs) {
      clearReconnectTimer();
      return;
    }

    const idx = Math.min(reconnectAttempt, Math.max(0, reconnectDelaysMs.length - 1));
    const delayMs = reconnectDelaysMs[idx] ?? 15_000;
    reconnectAttempt += 1;
    reconnectTimer = setTimeout(() => {
      reconnectTimer = null;
      void enqueueSessionWork(async () => {
        await ensureSessionHydrated();
        if (!activeSession || activeSession.isLive || rpcClient.isConnected()) {
          clearReconnectTimer();
          return;
        }
        if (reconnectStartedAtMs !== null && now() - reconnectStartedAtMs >= maxReconnectWindowMs) {
          clearReconnectTimer();
          return;
        }
        const ok = await warmRpcConnection({ force: true });
        if (ok && rpcClient.isConnected()) {
          clearReconnectTimer();
          const st = rpcClient.getCachedState() ?? (await getStateBounded(500));
          if (st) {
            await handleRpcStateEvent(st);
          }
          return;
        }
        scheduleSessionReconnect();
      });
    }, delayMs);
    if (typeof reconnectTimer === 'object' && reconnectTimer !== null && 'unref' in reconnectTimer) {
      (reconnectTimer as { unref?: () => void }).unref?.();
    }
  }

  const handleRpcStateEvent = async (
    st: PlaybackState,
    arrivedDuringPending = false,
  ): Promise<void> => {
    const session = activeSession;
    if (!session) {
      currentRpcMediaUrl = st.idle ? undefined : st.media?.url;
      return;
    }
    const isPopOutInFlight =
      arrivedDuringPending ||
      Boolean(pendingPopOut && pendingPopOut.session === session && !pendingPopOut.openSettled);

    if (st.idle === true) {
      if (isPopOutInFlight) {
        return;
      }
      currentRpcMediaUrl = undefined;
      await sendPipOverlayToSession(session, false, {
        timePosSec: session.lastKnownTimePosSec,
      });
      if (
        !session.isLive &&
        session.lastKnownTimePosSec !== undefined &&
        session.lastKnownTimePosSec > 0
      ) {
        const needsFlush =
          session.lastFlushedTimePosSec === undefined ||
          Math.abs(session.lastKnownTimePosSec - session.lastFlushedTimePosSec) >= FLUSH_MIN_DELTA_SEC;
        await syncSessionToTab(session, session.lastKnownTimePosSec, needsFlush);
      }
      await clearActiveSession();
      return;
    }

    if (st.media) {
      const match = evaluateRpcMediaAgainstSession(session, st.media.url);
      const isSwitchingInFlight = Boolean(isPopOutInFlight && pendingPopOut?.prevSession);
      // While switching or opening a session, stale prior-media or proxy states must not clear or
      // mutate the target session until openMedia settles or state confirms the new media.
      if (
        isPopOutInFlight &&
        (match === 'mismatch' || (match === 'unknown' && (isSwitchingInFlight || st.loading)))
      ) {
        return;
      }
      currentRpcMediaUrl = st.media.url;
      if (match === 'match' && pendingPopOut?.session === session) {
        pendingPopOut.prevSession = null;
        pendingPopOut = null;
      }
      if (st.media.isLive) {
        session.isLive = true;
        session.updatedAtMs = now();
        clearReconnectTimer();
        await saveActiveSession(session, true);
        if (!st.loading && confirmedOverlaySession !== session) {
          confirmedOverlaySession = session;
          void sendPipOverlayToSession(session, true);
        }
        return;
      }

      if (match === 'mismatch') {
        await sendPipOverlayToSession(session, false, {
          timePosSec: session.lastKnownTimePosSec,
        });
        if (
          !session.isLive &&
          session.lastKnownTimePosSec !== undefined &&
          session.lastKnownTimePosSec > 0
        ) {
          const needsFlush =
            session.lastFlushedTimePosSec === undefined ||
            Math.abs(session.lastKnownTimePosSec - session.lastFlushedTimePosSec) >=
              FLUSH_MIN_DELTA_SEC;
          await syncSessionToTab(session, session.lastKnownTimePosSec, needsFlush);
        }
        await clearActiveSession();
        return;
      }

      if (!session.isLive && Number.isFinite(st.timePosSec) && st.timePosSec > 0) {
        session.lastKnownTimePosSec = st.timePosSec;
        session.updatedAtMs = now();
        await saveActiveSession(session);
      }
      if (
        !st.loading &&
        (match === 'match' || !isPopOutInFlight || (match === 'unknown' && !isSwitchingInFlight)) &&
        (confirmedOverlaySession !== session || (match === 'match' && !session.isLive))
      ) {
        confirmedOverlaySession = session;
        void sendPipOverlayToSession(session, true);
      }
    } else if (!isPopOutInFlight) {
      currentRpcMediaUrl = undefined;
    }
  };

  rpcClient.on('ready', () => {
    clearReconnectTimer();
  });

  rpcClient.on('authRequired', (ev) => {
    authRequiredOrigin = ev.origin;
  });

  rpcClient.on('authResult', (ev) => {
    if (ev.approved) {
      authRequiredOrigin = undefined;
    }
  });

  const applyTimePosUpdate = (session: ActivePopOutSession, timePosSec: number): void => {
    if (session.isLive || !Number.isFinite(timePosSec) || timePosSec < 0) {
      return;
    }
    if (evaluateRpcMediaAgainstSession(session, currentRpcMediaUrl) === 'mismatch') {
      return;
    }
    session.lastKnownTimePosSec = timePosSec;
    session.updatedAtMs = now();
    if (confirmedOverlaySession !== session) {
      confirmedOverlaySession = session;
      void sendPipOverlayToSession(session, true);
    }
    void saveActiveSession(session, false);
  };

  rpcClient.on('timePos', (ev) => {
    const arrivedDuringSwitch = Boolean(
      pendingPopOut &&
        activeSession &&
        pendingPopOut.session === activeSession &&
        !pendingPopOut.openSettled &&
        pendingPopOut.prevSession,
    );
    if (arrivedDuringSwitch) {
      return;
    }
    if (sessionHydrationDone) {
      if (activeSession) {
        applyTimePosUpdate(activeSession, ev.timePosSec);
      }
      return;
    }
    void enqueueSessionWork(async () => {
      await ensureSessionHydrated();
      if (activeSession) {
        applyTimePosUpdate(activeSession, ev.timePosSec);
      }
    });
  });

  rpcClient.on('state', (ev) => {
    clearReconnectTimer();
    const arrivedDuringPending = Boolean(
      pendingPopOut &&
        activeSession &&
        pendingPopOut.session === activeSession &&
        !pendingPopOut.openSettled,
    );
    void enqueueSessionWork(async () => {
      await ensureSessionHydrated();
      await handleRpcStateEvent(ev.state, arrivedDuringPending);
    });
  });

  rpcClient.on('disconnected', () => {
    currentRpcMediaUrl = undefined;
    void enqueueSessionWork(async () => {
      await ensureSessionHydrated();
      const session = activeSession;
      if (!session) {
        return;
      }
      if (typeof rpcClient.probeHealthInfo === 'function') {
        const health = await rpcClient.probeHealthInfo(350);
        if (health.status === 'up' && health.idle === false) {
          scheduleSessionReconnect();
          return;
        }
      }
      await sendPipOverlayToSession(session, false, {
        timePosSec: session.lastKnownTimePosSec,
      });
      if (
        !session.isLive &&
        session.lastKnownTimePosSec !== undefined &&
        session.lastKnownTimePosSec > 0
      ) {
        const shouldFlush =
          session.lastFlushedTimePosSec === undefined ||
          Math.abs(session.lastKnownTimePosSec - session.lastFlushedTimePosSec) >=
            FLUSH_MIN_DELTA_SEC;
        if (shouldFlush) {
          const synced = await syncSessionToTab(session, session.lastKnownTimePosSec, true);
          const ts = now();
          session.lastSyncedAtMs = ts;
          session.updatedAtMs = ts;
          if (synced) {
            session.lastSyncedTimePosSec = session.lastKnownTimePosSec;
            session.lastFlushedTimePosSec = session.lastKnownTimePosSec;
          }
          await saveActiveSession(session, true);
        }
      }
      if (!session.isLive) {
        scheduleSessionReconnect();
      } else {
        await clearActiveSession();
      }
    });
  });

  rpcClient.on('closed', (ev) => {
    currentRpcMediaUrl = undefined;
    const closedDuringPendingSwitch = Boolean(
      pendingPopOut &&
        activeSession &&
        pendingPopOut.session === activeSession &&
        !pendingPopOut.openSettled &&
        pendingPopOut.prevSession,
    );
    // Fast synchronous path when session state is already hydrated and target is non-YouTube
    // so existing callers/tests observe `floatplay:syncTime` immediately without a microtask wait.
    if (
      sessionHydrationDone &&
      activeSession &&
      !activeSession.youtubeVideoId &&
      activeSession.tabId !== undefined
    ) {
      const session = activeSession;
      const evTime =
        Number.isFinite(ev.lastTimePosSec) && ev.lastTimePosSec > 0
          ? ev.lastTimePosSec
          : session.lastKnownTimePosSec;
      const match = ev.url ? evaluateRpcMediaAgainstSession(session, ev.url) : 'unknown';
      if (match === 'mismatch' || (match === 'unknown' && closedDuringPendingSwitch)) {
        const replaced = recentReplacedSession;
        if (
          replaced &&
          now() - replaced.replacedAtMs <= 30_000 &&
          (!ev.url || evaluateRpcMediaAgainstSession(replaced.session, ev.url) !== 'mismatch')
        ) {
          recentReplacedSession = null;
          void enqueueSessionWork(() => syncReplacedSessionIfNeeded(replaced.session, ev.lastTimePosSec));
        }
        return;
      }
      const canSync =
        !session.isLive &&
        evTime !== undefined &&
        evTime > 0;
      void sendPipOverlayToSession(session, false, { timePosSec: evTime });
      if (canSync) {
        void sendFallbackSyncMessage(
          session.tabId!,
          evTime,
          session.pageUrl ?? ev.url ?? session.mediaUrl,
          session.frameId,
        );
      }
      void clearActiveSession();
      return;
    }

    void enqueueSessionWork(async () => {
      await ensureSessionHydrated();
      const session = activeSession;
      if (!session) {
        return;
      }

      const match = ev.url ? evaluateRpcMediaAgainstSession(session, ev.url) : 'unknown';
      const stillOpeningSwitch =
        closedDuringPendingSwitch ||
        Boolean(
          pendingPopOut &&
            pendingPopOut.session === session &&
            !pendingPopOut.openSettled &&
            pendingPopOut.prevSession,
        );
      if (match === 'mismatch' || (match === 'unknown' && stillOpeningSwitch)) {
        const replaced = recentReplacedSession;
        if (
          replaced &&
          now() - replaced.replacedAtMs <= 30_000 &&
          (!ev.url || evaluateRpcMediaAgainstSession(replaced.session, ev.url) !== 'mismatch')
        ) {
          recentReplacedSession = null;
          await syncReplacedSessionIfNeeded(replaced.session, ev.lastTimePosSec);
        }
        return;
      }

      const evTime =
        Number.isFinite(ev.lastTimePosSec) && ev.lastTimePosSec > 0
          ? ev.lastTimePosSec
          : session.lastKnownTimePosSec;
      await sendPipOverlayToSession(session, false, { timePosSec: evTime });
      if (
        !session.isLive &&
        evTime !== undefined &&
        evTime > 0
      ) {
        const needsFlush =
          session.lastFlushedTimePosSec === undefined ||
          Math.abs(evTime - session.lastFlushedTimePosSec) >= FLUSH_MIN_DELTA_SEC;
        await syncSessionToTab(session, evTime, needsFlush);
      }
      await clearActiveSession();
    });
  });

  const getStateBounded = async (timeoutMs: number): Promise<PlaybackState | null> => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      return await Promise.race([
        rpcClient.getState().catch(() => null),
        new Promise<null>((resolve) => {
          timer = setTimeout(() => resolve(null), Math.max(1, timeoutMs));
        }),
      ]);
    } finally {
      if (timer !== undefined) {
        clearTimeout(timer);
      }
    }
  };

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
        let available: boolean;
        if (typeof rpcClient.probeHealth === 'function') {
          const probe = await rpcClient.probeHealth(warmProbeTimeoutMs);
          available = probe === 'up' || probe === 'unsupported';
        } else {
          available = await rpcClient.isAvailable(warmProbeTimeoutMs);
        }
        if (!available) {
          lastWarmFailureAt = now();
          return false;
        }
        if (!opts?.force && now() < nextWsConnectAllowedAt) {
          return false;
        }
        if (!rpcClient.isConnected()) {
          try {
            await rpcClient.connect();
          } catch {
            wsConnectFailureCount += 1;
            nextWsConnectAllowedAt = now() + Math.min(30_000, 5_000 * wsConnectFailureCount);
            lastWarmFailureAt = now();
            return false;
          }
        }
        if (rpcClient.isConnected()) {
          wsConnectFailureCount = 0;
          nextWsConnectAllowedAt = -Infinity;
          lastWarmFailureAt = -Infinity;
          return true;
        }
        wsConnectFailureCount += 1;
        nextWsConnectAllowedAt = now() + Math.min(30_000, 5_000 * wsConnectFailureCount);
        lastWarmFailureAt = now();
        return false;
      } catch {
        lastWarmFailureAt = now();
        return false;
      } finally {
        warmPromise = null;
      }
    })();

    return warmPromise;
  };
  warmRpcConnectionRef = warmRpcConnection;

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

  const isInjectableHttpUrl = (url?: string | null): url is string =>
    typeof url === 'string' && /^https?:\/\//i.test(url);

  const pingTabScript = async (
    tabId: number,
    type: 'floatplay:ping' | 'floatplay:stremioPing',
  ): Promise<boolean> => {
    try {
      const res = await chromeApi.tabs.sendMessage(tabId, {
        type,
      } satisfies TabInboundMessage);
      return Boolean(res && typeof res === 'object' && (res as { ok?: unknown }).ok === true);
    } catch {
      return false;
    }
  };

  const ensureContentScriptsOnTab = (
    tabId: number,
    url?: string | null,
    opts?: { force?: boolean },
  ): Promise<boolean> => {
    const executeScript = chromeApi.scripting?.executeScript;
    if (
      !extensionEnabled ||
      tabId < 0 ||
      !isInjectableHttpUrl(url) ||
      typeof executeScript !== 'function'
    ) {
      return Promise.resolve(false);
    }
    const existing = inflightTabInjections.get(tabId);
    if (existing) {
      return existing;
    }

    const task = (async (): Promise<boolean> => {
      let injectedAny = false;
      try {
        const shouldInjectDetector =
          Boolean(opts?.force) || !(await pingTabScript(tabId, 'floatplay:ping'));
        if (shouldInjectDetector) {
          try {
            await executeScript({
              target: { tabId, allFrames: true },
              files: ['content/videoDetector.js'],
            });
            injectedAny = true;
          } catch {
            // Restricted pages (e.g. AMO, Chrome Web Store) deny script injection.
          }
        }

        if (isStremioWebUrl(url)) {
          const shouldInjectStremio =
            Boolean(opts?.force) || !(await pingTabScript(tabId, 'floatplay:stremioPing'));
          if (shouldInjectStremio) {
            try {
              await executeScript({
                target: { tabId },
                files: ['content/stremioWebAdapter.js'],
              });
              injectedAny = true;
            } catch {
              // Ignore injection failures on restricted pages or closed tabs.
            }
          }
        }
      } finally {
        inflightTabInjections.delete(tabId);
      }
      return injectedAny;
    })();

    inflightTabInjections.set(tabId, task);
    return task;
  };

  const injectContentScriptsIntoOpenTabs = async (opts?: { force?: boolean }): Promise<number> => {
    if (!extensionEnabled || typeof chromeApi.scripting?.executeScript !== 'function') {
      return 0;
    }
    try {
      const tabs = await chromeApi.tabs.query({});
      const eligible = tabs.filter(
        (t): t is chrome.tabs.Tab & { id: number; url: string } =>
          typeof t.id === 'number' && !t.discarded && isInjectableHttpUrl(t.url),
      );
      const results = await Promise.allSettled(
        eligible.map((t) => ensureContentScriptsOnTab(t.id, t.url, opts)),
      );
      return results.filter((r) => r.status === 'fulfilled' && r.value).length;
    } catch {
      return 0;
    }
  };

  const ensureActiveTabScripts = async (): Promise<boolean> => {
    try {
      const tab = await getActiveTab();
      if (tab?.id === undefined || tab.discarded || !isInjectableHttpUrl(tab.url)) {
        return false;
      }
      return await ensureContentScriptsOnTab(tab.id, tab.url);
    } catch {
      return false;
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
      void injectContentScriptsIntoOpenTabs();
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
        const fresh = await getStateBounded(600);
        if (fresh) {
          playbackState = fresh;
        }
      }
      return { available, playbackState };
    })();

    const tabInfoPromise = (async () => {
      const tab =
        explicitTabId !== undefined
          ? await chromeApi.tabs.get(explicitTabId).catch(() => null)
          : await getActiveTab();
      const tabId = tab?.id ?? null;
      const tabUrl = tab?.url ?? null;
      const tabOriginPattern = getTabOriginPattern(tabUrl);
      let hostPermissionMissing = false;
      if (tabOriginPattern) {
        const hasPerm = await checkHostPermissionSafe(chromeApi, [tabOriginPattern]);
        if (hasPerm === false) {
          hostPermissionMissing = true;
          knownMissingOrigins.add(tabOriginPattern);
          grantedOriginPatterns.delete(tabOriginPattern);
        } else if (hasPerm === true) {
          knownMissingOrigins.delete(tabOriginPattern);
          grantedOriginPatterns.add(tabOriginPattern);
        }
      }
      let videoState = tabId !== null ? await queryTabVideoState(tabId) : null;
      // Opening the popup grants temporary `activeTab` permission on the active tab, so we can
      // detect/inject immediately even while persistent host permission is still missing.
      if (
        extensionEnabled &&
        videoState === null &&
        tabId !== null &&
        isInjectableHttpUrl(tabUrl) &&
        typeof chromeApi.scripting?.executeScript === 'function'
      ) {
        const injected = await ensureContentScriptsOnTab(tabId, tabUrl);
        if (injected) {
          videoState = await queryTabVideoState(tabId);
        }
      }
      return { tab, tabId, videoState, hostPermissionMissing, tabOriginPattern };
    })();

    const [rpcInfo, tabInfo] = await Promise.all([rpcInfoPromise, tabInfoPromise]);
    const { tab, tabId, videoState, hostPermissionMissing, tabOriginPattern } = tabInfo;
    const tabUrl = tab?.url ?? null;
    const tabTitle = tab?.title ?? null;

    const streams = tabId !== null ? ringBuffer.getStreams(tabId) : [];
    const bestStream = tabId !== null ? ringBuffer.getBestStream(tabId) : null;
    const stremio =
      tabId !== null
        ? stremioCache.get(tabId) ?? (tabUrl ? buildStremioFallbackFromUrl(tabId, tabUrl) ?? null : null)
        : null;

    if (extensionEnabled && rpcInfo.available && tabUrl && isPrefetchableYouTubeUrl(tabUrl)) {
      void prefetchYouTubeUrl(tabUrl);
    }

    return {
      ok: true,
      extensionEnabled,
      ...(hostPermissionMissing ? { hostPermissionMissing: true } : {}),
      ...(tabOriginPattern ? { tabOriginPattern } : {}),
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
    senderFrameId?: number,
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
    const isSamePage = !msg.pageUrl || !tab?.url || urlsReferToSamePage(msg.pageUrl, tab.url);
    const effectiveStremioUrl = pageUrl ?? tab?.url;
    const isStremioSpaSameTab = Boolean(
      tab?.url &&
        isStremioWebUrl(tab.url) &&
        effectiveStremioUrl &&
        isStremioWebUrl(effectiveStremioUrl),
    );
    const canQueryActiveTab = isSamePage || isStremioSpaSameTab;

    let videoSrc = msg.videoSrc;
    let startTimeSec = msg.startTimeSec;
    let isLive = msg.isLive;
    let subtitles = msg.subtitles;
    let freshVideoTitle: string | undefined;
    let pausePromise: Promise<unknown> | null = null;

    // If triggered from Popup (or ensureScripts requested), query video state & (only on Stremio tabs)
    // Stremio metadata concurrently, injecting content scripts on-demand via activeTab if missing.
    if ((senderTab === undefined || msg.ensureScripts) && canQueryActiveTab) {
      const shouldQueryStremio = !effectiveStremioUrl || isStremioWebUrl(effectiveStremioUrl);
      let [videoState] = await Promise.all([
        queryTabVideoState(tabId),
        shouldQueryStremio ? queryStremioMedia(tabId, msg.startTimeSec) : Promise.resolve(null),
      ]);
      if (
        videoState === null &&
        extensionEnabled &&
        isInjectableHttpUrl(effectiveStremioUrl) &&
        typeof chromeApi.scripting?.executeScript === 'function'
      ) {
        const injected = await ensureContentScriptsOnTab(tabId, effectiveStremioUrl);
        if (injected) {
          [videoState] = await Promise.all([
            queryTabVideoState(tabId),
            shouldQueryStremio ? queryStremioMedia(tabId, msg.startTimeSec) : Promise.resolve(null),
          ]);
        }
      }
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
      freshVideoTitle = videoState?.title?.trim() || undefined;
    } else if (
      !msg.payload?.url &&
      canQueryActiveTab &&
      effectiveStremioUrl &&
      isStremioWebUrl(effectiveStremioUrl)
    ) {
      await queryStremioMedia(tabId, msg.startTimeSec);
    }

    const effectiveStremioState = canQueryActiveTab
      ? buildStremioFallbackFromUrl(tabId, effectiveStremioUrl)
      : undefined;
    const sanitizedTabTitle = canQueryActiveTab
      ? sanitizeTabTitleFallback(tab?.title, pageUrl)
      : undefined;
    const pageTitle = canQueryActiveTab
      ? (freshVideoTitle ?? msg.pageTitle?.trim() ?? effectiveStremioState?.stremio.title ?? sanitizedTabTitle)
      : (msg.pageTitle?.trim() || undefined);

    const resolved = resolvePopOutPayload({
      tabId: canQueryActiveTab ? tabId : -1,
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
      stremioState: effectiveStremioState,
    });

    if (!resolved) {
      await pausePromise;
      return {
        ok: false,
        error: 'No playable stream or HTTP(S) page URL found on this tab',
      };
    }

    await ensureSessionHydrated();
    const effectivePageUrl = pageUrl ?? tab?.url;
    const youtubeVideoId =
      extractYouTubeVideoId(resolved.payload.url) ??
      (effectivePageUrl ? extractYouTubeVideoId(effectivePageUrl) : null) ??
      undefined;

    const prevSession = activeSession;
    const sameYoutube =
      Boolean(prevSession?.youtubeVideoId) &&
      prevSession?.youtubeVideoId === youtubeVideoId;
    const sameUrl = prevSession?.mediaUrl === resolved.payload.url;
    if (
      pendingPopOut &&
      !pendingPopOut.openSettled &&
      pendingPopOut.resultPromise &&
      (sameYoutube || sameUrl)
    ) {
      await pausePromise;
      return pendingPopOut.resultPromise;
    }
    const isReplacingDifferentSession = Boolean(prevSession && !sameYoutube && !sameUrl);
    const prevSnapshot: ActivePopOutSession | null =
      isReplacingDifferentSession && prevSession ? { ...prevSession } : null;

    if (prevSnapshot) {
      recentReplacedSession = { session: prevSnapshot, replacedAtMs: now() };
      void enqueueSessionWork(() => syncReplacedSessionIfNeeded(prevSnapshot));
    } else {
      recentReplacedSession = null;
    }

    clearReconnectTimer();
    const nextSession: ActivePopOutSession = {
      tabId,
      ...(senderFrameId !== undefined ? { frameId: senderFrameId } : {}),
      mediaUrl: resolved.payload.url,
      ...(effectivePageUrl ? { pageUrl: effectivePageUrl } : {}),
      ...(youtubeVideoId ? { youtubeVideoId } : {}),
      isLive: Boolean(resolved.payload.isLive),
      ...(resolved.payload.startTimeSec !== undefined &&
      Number.isFinite(resolved.payload.startTimeSec) &&
      resolved.payload.startTimeSec >= 0
        ? { lastKnownTimePosSec: resolved.payload.startTimeSec }
        : {}),
      updatedAtMs: now(),
    };
    const popOutId = ++pendingPopOutSeq;
    const inFlightPopOut: {
      id: number;
      session: ActivePopOutSession;
      prevSession: ActivePopOutSession | null;
      openSettled: boolean;
      resultPromise?: Promise<PopOutResult>;
    } = {
      id: popOutId,
      session: nextSession,
      prevSession: prevSnapshot,
      openSettled: false,
    };
    pendingPopOut = inFlightPopOut;
    setActiveSession(nextSession, true);
    void sendPipOverlayToSession(nextSession, true, {
      timePosSec: nextSession.lastKnownTimePosSec,
      opening: true,
    });

    const resultPromise = (async (): Promise<PopOutResult> => {
      try {
        await warmTask;
        const openPromise = rpcClient.open(resolved.payload, {
          resolveWithYtdlp: resolved.resolveWithYtdlp,
          wakeFallback: 'wake',
        });
        if (pausePromise) {
          await Promise.all([openPromise, pausePromise]);
        } else {
          await openPromise;
        }
        confirmedOverlaySession = nextSession;
        void sendPipOverlayToSession(nextSession, true);
        if (!rpcClient.isConnected() && !nextSession.isLive) {
          scheduleSessionReconnect();
        }
        return {
          ok: true,
          launchedUrl: resolved.payload.url,
          resolveWithYtdlp: resolved.resolveWithYtdlp,
        };
      } catch (err) {
        await pausePromise;
        if (activeSession === nextSession) {
          await sendPipOverlayToSession(nextSession, false);
          await clearActiveSession();
        }
        const message = err instanceof Error ? err.message : 'Failed to open media in FloatPlay';
        return { ok: false, error: message };
      } finally {
        inFlightPopOut.openSettled = true;
        inFlightPopOut.prevSession = null;
        if (pendingPopOut?.id === popOutId) {
          pendingPopOut = null;
        }
      }
    })();
    inFlightPopOut.resultPromise = resultPromise;
    return resultPromise;
  };

  const urlsReferToSamePage = (first?: string, second?: string): boolean => {
    if (!first || !second) {
      return false;
    }
    try {
      return new URL(first).href === new URL(second).href;
    } catch {
      return first.trim() === second.trim();
    }
  };

  const handleAddToQueue = async (
    msg: Extract<ExtensionRuntimeMessage, { type: 'floatplay:addToQueue' }>,
    senderTab?: chrome.tabs.Tab,
  ): Promise<AddToQueueResult> => {
    const warmTask = rpcClient.isConnected()
      ? Promise.resolve(true)
      : warmPromise
        ? warmPromise
        : senderTab === undefined
          ? warmRpcConnection()
          : Promise.resolve(false);

    const tab = senderTab ?? (await getActiveTab());
    const tabId = tab?.id;
    if (tabId === undefined && !msg.payload?.url && !msg.pageUrl && !msg.videoSrc) {
      return { ok: false, error: 'No active browser tab found to queue' };
    }

    const pageUrl = msg.pageUrl ?? tab?.url;
    const isSamePage = !msg.pageUrl || !tab?.url || urlsReferToSamePage(msg.pageUrl, tab.url);

    let videoSrc = msg.videoSrc;
    let isLive = msg.isLive;
    let subtitles = msg.subtitles;
    let freshVideoTitle: string | undefined;
    let freshVideoThumb: string | undefined;
    let freshDurationSec: number | undefined;

    // Never pause the browser tab, alter activeSession, or borrow another page's title/state when queueing.
    if (
      (senderTab === undefined || msg.ensureScripts) &&
      tabId !== undefined &&
      !msg.payload?.url &&
      isSamePage
    ) {
      const shouldQueryStremio = !pageUrl || isStremioWebUrl(pageUrl);
      let [videoState] = await Promise.all([
        queryTabVideoState(tabId),
        shouldQueryStremio ? queryStremioMedia(tabId, msg.startTimeSec) : Promise.resolve(null),
      ]);
      if (
        videoState === null &&
        extensionEnabled &&
        isInjectableHttpUrl(pageUrl) &&
        typeof chromeApi.scripting?.executeScript === 'function'
      ) {
        const injected = await ensureContentScriptsOnTab(tabId, pageUrl);
        if (injected) {
          [videoState] = await Promise.all([
            queryTabVideoState(tabId),
            shouldQueryStremio ? queryStremioMedia(tabId, msg.startTimeSec) : Promise.resolve(null),
          ]);
        }
      }
      if (videoState?.hasVideo) {
        videoSrc = videoSrc ?? videoState.src;
        isLive = isLive ?? videoState.isLive;
        subtitles = subtitles ?? videoState.subtitles;
        if (
          !videoState.isLive &&
          typeof videoState.duration === 'number' &&
          Number.isFinite(videoState.duration) &&
          videoState.duration > 0
        ) {
          freshDurationSec = videoState.duration;
        }
      }
      freshVideoTitle = videoState?.title?.trim() || undefined;
      freshVideoThumb =
        videoState?.thumbnailUrl && isValidHttpThumbnailUrl(videoState.thumbnailUrl)
          ? videoState.thumbnailUrl
          : undefined;
    } else if (
      tabId !== undefined &&
      !msg.payload?.url &&
      isSamePage &&
      pageUrl &&
      isStremioWebUrl(pageUrl)
    ) {
      await queryStremioMedia(tabId, msg.startTimeSec);
    }

    const effectiveStremioState =
      isSamePage && tabId !== undefined
        ? buildStremioFallbackFromUrl(tabId, pageUrl)
        : undefined;
    const sanitizedTabTitle = isSamePage ? sanitizeTabTitleFallback(tab?.title, pageUrl) : undefined;
    const pageTitle = isSamePage
      ? (senderTab === undefined || msg.ensureScripts
          ? (freshVideoTitle ?? msg.pageTitle?.trim() ?? effectiveStremioState?.stremio.title ?? sanitizedTabTitle)
          : (msg.pageTitle?.trim() ?? sanitizedTabTitle))
      : (msg.pageTitle?.trim() || undefined);

    const resolved = resolvePopOutPayload({
      tabId: isSamePage && tabId !== undefined ? tabId : -1,
      pageUrl,
      pageTitle,
      videoSrc,
      startTimeSec: msg.startTimeSec,
      isLive,
      subtitles,
      preferredStreamUrl: msg.preferredStreamUrl,
      explicitPayload: msg.payload,
      resolveWithYtdlp: msg.resolveWithYtdlp,
      ringBuffer,
      stremioState: effectiveStremioState,
    });

    if (!resolved) {
      return {
        ok: false,
        error: 'No playable stream or HTTP(S) page URL found to add to queue',
      };
    }

    if (typeof rpcClient.addToQueue !== 'function') {
      return {
        ok: false,
        error: 'FloatPlay RPC client does not support queueing yet',
      };
    }

    const explicitThumb =
      typeof msg.thumbnailUrl === 'string' && isValidHttpThumbnailUrl(msg.thumbnailUrl)
        ? msg.thumbnailUrl
        : undefined;
    const thumbnailUrl =
      explicitThumb ??
      (isSamePage
        ? (freshVideoThumb ??
          (effectiveStremioState?.stremio.thumbnailUrl &&
          isValidHttpThumbnailUrl(effectiveStremioState.stremio.thumbnailUrl)
            ? effectiveStremioState.stremio.thumbnailUrl
            : undefined) ??
          extractThumbnailForUrl(pageUrl) ??
          extractThumbnailForUrl(resolved.payload.url))
        : (extractThumbnailForUrl(pageUrl) ?? extractThumbnailForUrl(resolved.payload.url)));

    const explicitDuration =
      typeof msg.durationSec === 'number' &&
      Number.isFinite(msg.durationSec) &&
      msg.durationSec > 0
        ? msg.durationSec
        : undefined;
    const durationSec =
      isSamePage && !resolved.payload.isLive
        ? (explicitDuration ?? freshDurationSec)
        : explicitDuration;

    try {
      await warmTask;
      const result = await rpcClient.addToQueue(resolved.payload, {
        resolveWithYtdlp: resolved.resolveWithYtdlp,
        ...(msg.playNext !== undefined ? { playNext: msg.playNext } : {}),
        ...(thumbnailUrl ? { thumbnailUrl } : {}),
        ...(durationSec !== undefined ? { durationSec } : {}),
        wakeFallback: 'queue',
      });
      return {
        ok: true,
        queuedUrl: resolved.payload.url,
        ...(result.queueLength !== undefined ? { queueLength: result.queueLength } : {}),
        resolveWithYtdlp: resolved.resolveWithYtdlp,
      };
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to add media to FloatPlay queue';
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

  const handleReturnToTab = async (
    senderTab?: chrome.tabs.Tab,
  ): Promise<{ ok: boolean }> => {
    await ensureSessionHydrated();
    const session = activeSession;
    const sessionSnapshot: ActivePopOutSession | null = session ? { ...session } : null;
    let freshestTime: number | undefined;
    let shouldCloseMedia = false;

    if (typeof rpcClient.probeHealthInfo !== 'function') {
      if (!rpcClient.isConnected()) {
        await warmRpcConnection({ force: true }).catch(() => false);
      }
      const connected = rpcClient.isConnected();
      if (connected) {
        shouldCloseMedia = true;
        const st = rpcClient.getCachedState() ?? (await getStateBounded(350));
        if (
          st &&
          !st.idle &&
          Number.isFinite(st.timePosSec) &&
          st.timePosSec > 0 &&
          (!sessionSnapshot || evaluateRpcMediaAgainstSession(sessionSnapshot, st.media?.url) !== 'mismatch')
        ) {
          freshestTime = st.timePosSec;
        }
      }
    } else if (rpcClient.isConnected()) {
      shouldCloseMedia = true;
      const st = rpcClient.getCachedState() ?? (await getStateBounded(350));
      if (
        st &&
        !st.idle &&
        Number.isFinite(st.timePosSec) &&
        st.timePosSec > 0 &&
        (!sessionSnapshot || evaluateRpcMediaAgainstSession(sessionSnapshot, st.media?.url) !== 'mismatch')
      ) {
        freshestTime = st.timePosSec;
      }
    } else {
      const health = await rpcClient.probeHealthInfo(300);
      if (health.status === 'up') {
        shouldCloseMedia = true;
        if (now() >= nextWsConnectAllowedAt) {
          await rpcClient.connect({ timeoutMs: 400 }).catch(() => undefined);
          if (rpcClient.isConnected()) {
            wsConnectFailureCount = 0;
            nextWsConnectAllowedAt = -Infinity;
          }
        }
        const st = rpcClient.getCachedState() ?? (await getStateBounded(350));
        if (
          st &&
          !st.idle &&
          Number.isFinite(st.timePosSec) &&
          st.timePosSec > 0 &&
          (!sessionSnapshot || evaluateRpcMediaAgainstSession(sessionSnapshot, st.media?.url) !== 'mismatch')
        ) {
          freshestTime = st.timePosSec;
        }
      }
    }

    if (session) {
      await clearActiveSession();
    }
    if (shouldCloseMedia) {
      await rpcClient.close().catch(() => undefined);
    }

    if (sessionSnapshot) {
      const targetTime = freshestTime ?? sessionSnapshot.lastKnownTimePosSec;
      if (!sessionSnapshot.isLive && targetTime !== undefined && targetTime > 0) {
        await syncSessionToTab(sessionSnapshot, targetTime, false);
      }
      await sendPipOverlayToSession(sessionSnapshot, false, {
        timePosSec: targetTime,
        resumeInTab: true,
      });
    } else if (senderTab?.id !== undefined) {
      try {
        await Promise.resolve(
          chromeApi.tabs.sendMessage(senderTab.id, {
            type: 'floatplay:pipOverlay',
            active: false,
            resumeInTab: true,
          } satisfies TabInboundMessage),
        );
      } catch {
        // Tab may already be closed or have no content script receiver.
      }
    }
    return { ok: true };
  };

  const clearOverlayAndSyncSession = async (): Promise<boolean> => {
    let cleared = false;
    await enqueueSessionWork(async () => {
      const session = activeSession;
      if (!session || pendingPopOut) {
        return;
      }
      await sendPipOverlayToSession(session, false, {
        timePosSec: session.lastKnownTimePosSec,
      });
      if (
        !session.isLive &&
        session.lastKnownTimePosSec !== undefined &&
        session.lastKnownTimePosSec > 0
      ) {
        const needsFlush =
          session.lastFlushedTimePosSec === undefined ||
          Math.abs(session.lastKnownTimePosSec - session.lastFlushedTimePosSec) >=
            FLUSH_MIN_DELTA_SEC;
        await syncSessionToTab(session, session.lastKnownTimePosSec, needsFlush);
      }
      await clearActiveSession();
      cleared = true;
    });
    return cleared;
  };

  const handlePipHeartbeat = async (
    tabId?: number,
  ): Promise<{ ok: true; active: boolean; opening?: boolean; timePosSec?: number }> => {
    await ensureSessionHydrated();
    const isOpening = (s: ActivePopOutSession | null): boolean =>
      Boolean(s && pendingPopOut && pendingPopOut.session === s && !pendingPopOut.openSettled);

    if (typeof rpcClient.probeHealthInfo === 'function') {
      if (!activeSession) {
        if (tabId !== undefined) {
          try {
            await Promise.resolve(
              chromeApi.tabs.sendMessage(tabId, {
                type: 'floatplay:pipOverlay',
                active: false,
              } satisfies TabInboundMessage),
            );
          } catch {
            // Tab may already be closed or have no content script receiver.
          }
        }
        return { ok: true, active: false };
      }

      const health = await rpcClient.probeHealthInfo(400);
      if (health.status !== 'up') {
        if (rpcClient.isConnected()) {
          rpcClient.disconnect?.();
        }
        if (!pendingPopOut && activeSession) {
          await clearOverlayAndSyncSession();
          return { ok: true, active: false };
        }
        if (!activeSession) {
          return { ok: true, active: false };
        }
        return {
          ok: true,
          active: true,
          opening: isOpening(activeSession),
          timePosSec: activeSession.lastKnownTimePosSec,
        };
      }

      // health.status === 'up'
      if (health.idle === true && !pendingPopOut && activeSession) {
        await clearOverlayAndSyncSession();
        return { ok: true, active: false };
      }

      if (!rpcClient.isConnected()) {
        const httpState = await getStateBounded(500);
        if (httpState) {
          await enqueueSessionWork(() => handleRpcStateEvent(httpState));
        }
        if (!activeSession) {
          return { ok: true, active: false };
        }
        activeSession.updatedAtMs = now();
        if (!pendingPopOut) {
          confirmedOverlaySession = activeSession;
        }
        void warmRpcConnection();
        return {
          ok: true,
          active: true,
          opening: isOpening(activeSession),
          timePosSec: activeSession.lastKnownTimePosSec,
        };
      }

      const cached = rpcClient.getCachedState();
      if (!pendingPopOut && cached?.idle === true) {
        await enqueueSessionWork(() => handleRpcStateEvent(cached));
      }
      if (!activeSession) {
        return { ok: true, active: false };
      }
      return {
        ok: true,
        active: true,
        opening: isOpening(activeSession),
        timePosSec: activeSession.lastKnownTimePosSec,
      };
    }

    if (!activeSession) {
      if (tabId !== undefined) {
        try {
          await Promise.resolve(
            chromeApi.tabs.sendMessage(tabId, {
              type: 'floatplay:pipOverlay',
              active: false,
            } satisfies TabInboundMessage),
          );
        } catch {
          // Tab may already be closed or have no content script receiver.
        }
      }
      return { ok: true, active: false };
    }
    if (rpcClient.isConnected()) {
      const cached = rpcClient.getCachedState();
      if (!pendingPopOut && cached?.idle === true) {
        await enqueueSessionWork(() => handleRpcStateEvent(cached));
      }
      if (!activeSession) {
        return { ok: true, active: false };
      }
      return {
        ok: true,
        active: true,
        opening: isOpening(activeSession),
        timePosSec: activeSession.lastKnownTimePosSec,
      };
    }
    const reconnected = await warmRpcConnection({ force: true });
    if (reconnected && rpcClient.isConnected()) {
      const st = rpcClient.getCachedState() ?? (await getStateBounded(500));
      if (st) {
        await enqueueSessionWork(() => handleRpcStateEvent(st));
      }
      if (!activeSession) {
        return { ok: true, active: false };
      }
      return {
        ok: true,
        active: true,
        opening: isOpening(activeSession),
        timePosSec: activeSession.lastKnownTimePosSec,
      };
    }
    if (!pendingPopOut && activeSession) {
      const wasConfirmed = confirmedOverlaySession === activeSession;
      const staleGraceMs = wasConfirmed ? 0 : 4_000;
      if (now() - activeSession.updatedAtMs >= staleGraceMs) {
        const cleared = await clearOverlayAndSyncSession();
        if (cleared) {
          return { ok: true, active: false };
        }
      }
    }
    if (!activeSession) {
      return { ok: true, active: false };
    }
    return {
      ok: true,
      active: true,
      opening: isOpening(activeSession),
      timePosSec: activeSession.lastKnownTimePosSec,
    };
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
        if (activeSession.youtubeVideoId) {
          activeSession.tabId = undefined;
          activeSession.frameId = undefined;
          activeSession.updatedAtMs = now();
          void saveActiveSession(activeSession, true);
        } else {
          void clearActiveSession();
        }
      }
    });

    chromeApi.tabs.onUpdated.addListener((tabId, changeInfo, tab) => {
      if (
        changeInfo.status === 'complete' &&
        extensionEnabled &&
        !tab?.discarded &&
        isInjectableHttpUrl(tab?.url)
      ) {
        void ensureContentScriptsOnTab(tabId, tab.url);
      }
      if (!changeInfo.url) {
        return;
      }
      if (changeInfo.url.startsWith('floatplay:')) {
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
        if (!tab?.discarded && isInjectableHttpUrl(url)) {
          void ensureContentScriptsOnTab(activeInfo.tabId, url);
        }
        if (/^https?:\/\//i.test(url)) {
          void warmRpcConnection();
        }
        if (isPrefetchableYouTubeUrl(url)) {
          void prefetchYouTubeUrl(url);
        }
      })();
    });

    chromeApi.windows?.onFocusChanged?.addListener((windowId) => {
      const noneId = chromeApi.windows?.WINDOW_ID_NONE ?? -1;
      if (extensionEnabled && windowId !== noneId && !rpcClient.isConnected()) {
        void warmRpcConnection({ force: true });
      }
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
            void handlePopOut(message, sender.tab, sender.frameId).then(sendResponse);
            return true;

          case 'floatplay:addToQueue':
            void handleAddToQueue(message, sender.tab).then(sendResponse);
            return true;

          case 'floatplay:armPendingPermissionAction':
            armPendingPermissionAction(message.pending);
            sendResponse({ ok: true });
            return false;

          case 'floatplay:clearPendingPermissionAction':
            sendResponse({ ok: true, cleared: clearPendingPermissionAction(message.nonce) });
            return false;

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

          case 'floatplay:returnToTab':
            void handleReturnToTab(sender.tab).then(sendResponse);
            return true;

          case 'floatplay:pipHeartbeat':
            void handlePipHeartbeat(sender.tab?.id).then(sendResponse);
            return true;

          case 'floatplay:prewarm': {
            if (!extensionEnabled) {
              sendResponse({ ok: false, disabled: true });
              return false;
            }
            const pageUrl = message.pageUrl ?? sender.tab?.url;
            void warmRpcConnection().then((available) => {
              if (available && pageUrl && isPrefetchableYouTubeUrl(pageUrl)) {
                void prefetchYouTubeUrl(pageUrl);
              }
              sendResponse({ ok: true, available });
            });
            return true;
          }

          default:
            return false;
        }
      },
    );

    chromeApi.runtime.onConnect?.addListener((port) => {
      if (port.name !== 'floatplay:pipSession') {
        return;
      }
      port.onMessage.addListener((raw: unknown) => {
        if (
          raw &&
          typeof raw === 'object' &&
          (raw as { type?: string }).type === 'floatplay:pipHeartbeat'
        ) {
          void handlePipHeartbeat(port.sender?.tab?.id).then((res) => {
            try {
              port.postMessage(res);
            } catch {
              // Port may already be disconnected.
            }
          });
        }
      });
    });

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
        } catch {
          if (isInjectableHttpUrl(tab.url)) {
            const injected = await ensureContentScriptsOnTab(tab.id, tab.url);
            if (injected) {
              videoState = await queryTabVideoState(tab.id);
            }
          }
        }
        if (videoState?.hasVideo) {
          void chromeApi.tabs
            .sendMessage(tab.id, { type: 'floatplay:pauseVideo' })
            .catch(() => undefined);
        }
        const pageTitle =
          videoState?.title?.trim() || sanitizeTabTitleFallback(tab.title, tab.url);
        await handlePopOut(
          {
            type: 'floatplay:popOut',
            pageUrl: tab.url,
            ...(pageTitle ? { pageTitle } : {}),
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

    const sendCaptureToTab = async (
      tabId: number,
      msg: TabInboundMessage,
      frameId?: number,
    ): Promise<ContextVideoCaptureResponse | null> => {
      if (typeof frameId === 'number' && frameId >= 0) {
        try {
          const res = await chromeApi.tabs.sendMessage(tabId, msg, { frameId });
          if (res && typeof res === 'object' && 'ok' in res) {
            return res as ContextVideoCaptureResponse;
          }
        } catch {
          // Fall back to tab-level sendMessage below.
        }
      }
      try {
        const res = await chromeApi.tabs.sendMessage(tabId, msg);
        if (res && typeof res === 'object' && 'ok' in res) {
          return res as ContextVideoCaptureResponse;
        }
      } catch {
        // Content script may be unavailable.
      }
      return null;
    };

    chromeApi.contextMenus?.onClicked.addListener((info, tab) => {
      const isPopOutMenu = info.menuItemId === POPOUT_CONTEXT_MENU_ID;
      const isQueueMenu = info.menuItemId === QUEUE_CONTEXT_MENU_ID;
      if (
        (!isPopOutMenu && !isQueueMenu) ||
        !extensionEnabled ||
        typeof tab?.id !== 'number' ||
        tab.id < 0 ||
        !tab.url ||
        !/^https?:\/\//i.test(tab.url)
      ) {
        return;
      }

      // CRITICAL (Firefox MV3): invoke permissions.request synchronously BEFORE any await when
      // this origin is already known to lack host permission!
      const originPattern = getTabOriginPattern(tab.url);
      const permPromise =
        originPattern && isOriginKnownMissing(originPattern)
          ? requestHostPermissionDetailed(chromeApi, [originPattern])
          : null;

      void (async () => {
        if (permPromise) {
          const permRes = await permPromise;
          if (!permRes.granted && !permRes.error) {
            // Explicit user denial -> respect it and stop.
            return;
          }
          // Granted OR API/manifest error (e.g. Chrome non-optional host_permissions) -> proceed via activeTab.
        }

        const tabId = tab.id!;
        const tabUrl = tab.url!;
        const frameId =
          typeof info.frameId === 'number' && info.frameId >= 0 ? info.frameId : undefined;

        const resolveStremioLinkPayload = async (
          linkUrl: string,
          startTimeSec?: number,
        ): Promise<{
          linkPayload?: OpenMediaPayload;
          linkStreamUrl?: string;
          linkThumbnailUrl?: string;
        }> => {
          if (linkUrl.includes('#/player/')) {
            await queryStremioMedia(tabId, startTimeSec);
            const parsedLink = parseStremioWebHash(linkUrl);
            const cachedStremio = stremioCache.get(tabId)?.stremio;
            const sameCatalogItem =
              !parsedLink.imdbId ||
              !cachedStremio?.imdbId ||
              parsedLink.imdbId.toLowerCase() === cachedStremio.imdbId.toLowerCase();
            const isMovieLink = parsedLink.mediaType === 'movie';
            const mergedSeason = isMovieLink
              ? undefined
              : parsedLink.season ?? (sameCatalogItem ? cachedStremio?.season : undefined);
            const mergedEpisode = isMovieLink
              ? undefined
              : parsedLink.episode ?? (sameCatalogItem ? cachedStremio?.episode : undefined);
            const mergedImdbId = parsedLink.imdbId ?? cachedStremio?.imdbId;
            const mergedHash = {
              ...parsedLink,
              imdbId: mergedImdbId,
              season: mergedSeason,
              episode: mergedEpisode,
              title:
                parsedLink.title ??
                (parsedLink.imdbId && sameCatalogItem ? cachedStremio?.title : undefined),
              thumbnailUrl:
                parsedLink.thumbnailUrl ??
                (sameCatalogItem ? cachedStremio?.thumbnailUrl : undefined) ??
                deriveStremioMetahubThumbnail(mergedImdbId, mergedSeason, mergedEpisode),
              subtitles:
                parsedLink.subtitles.length > 0
                  ? parsedLink.subtitles
                  : sameCatalogItem
                    ? cachedStremio?.subtitles ?? []
                    : [],
            };
            const linkPayload = buildStremioOpenMediaPayload({ hashState: mergedHash }) ?? undefined;
            return {
              linkPayload,
              linkStreamUrl: linkPayload?.url,
              linkThumbnailUrl: mergedHash.thumbnailUrl,
            };
          }
          if (/^https?:\/\//i.test(linkUrl) && !isStremioWebUrl(linkUrl)) {
            return {
              linkStreamUrl: linkUrl,
              linkThumbnailUrl: extractThumbnailForUrl(linkUrl),
            };
          }
          return {};
        };

        if (isQueueMenu) {
          const linkUrl =
            typeof info.linkUrl === 'string' && /^https?:\/\//i.test(info.linkUrl.trim())
              ? info.linkUrl.trim()
              : undefined;

          if (linkUrl) {
            const capturedLink = await sendCaptureToTab(
              tabId,
              {
                type: 'floatplay:captureContextVideo',
                preservePlayback: true,
                linkUrl,
              } satisfies TabInboundMessage,
              frameId,
            );
            const linkTitle = capturedLink?.linkTitle?.trim() || undefined;
            const capturedLinkThumb =
              capturedLink?.thumbnailUrl && isValidHttpThumbnailUrl(capturedLink.thumbnailUrl)
                ? capturedLink.thumbnailUrl
                : undefined;

            if (isStremioWebUrl(linkUrl)) {
              const { linkPayload, linkStreamUrl, linkThumbnailUrl } =
                await resolveStremioLinkPayload(linkUrl);
              if (!linkPayload && !linkStreamUrl) {
                return;
              }
              const effectiveThumb = capturedLinkThumb ?? linkThumbnailUrl;
              await handleAddToQueue(
                {
                  type: 'floatplay:addToQueue',
                  pageUrl: linkUrl,
                  ...(linkTitle ? { pageTitle: linkTitle } : {}),
                  ...(linkStreamUrl ? { videoSrc: linkStreamUrl } : {}),
                  ...(linkPayload ? { payload: linkPayload } : {}),
                  ...(effectiveThumb ? { thumbnailUrl: effectiveThumb } : {}),
                },
                tab,
              );
              return;
            }
            const directMedia = classifyStreamUrl(linkUrl, undefined, 'media') !== null;
            const effectiveThumb = capturedLinkThumb ?? extractThumbnailForUrl(linkUrl);
            await handleAddToQueue(
              {
                type: 'floatplay:addToQueue',
                pageUrl: linkUrl,
                ...(linkTitle ? { pageTitle: linkTitle } : {}),
                ...(effectiveThumb ? { thumbnailUrl: effectiveThumb } : {}),
                ...(directMedia ? { preferredStreamUrl: linkUrl } : {}),
                resolveWithYtdlp: !directMedia,
              },
              tab,
            );
            return;
          }

          let captured = await sendCaptureToTab(
            tabId,
            {
              type: 'floatplay:captureContextVideo',
              preservePlayback: true,
            } satisfies TabInboundMessage,
            frameId,
          );
          if (
            captured === null &&
            isInjectableHttpUrl(tabUrl) &&
            typeof chromeApi.scripting?.executeScript === 'function'
          ) {
            const injected = await ensureContentScriptsOnTab(tabId, tabUrl);
            if (injected) {
              captured = await sendCaptureToTab(
                tabId,
                {
                  type: 'floatplay:captureContextVideo',
                  preservePlayback: true,
                } satisfies TabInboundMessage,
                frameId,
              );
            }
          }

          const fallbackSrc =
            info.srcUrl && /^https?:\/\//i.test(info.srcUrl) ? info.srcUrl : undefined;
          const videoSrc = captured?.ok ? captured.videoSrc ?? fallbackSrc : fallbackSrc;
          const isLive = captured?.ok ? Boolean(captured.isLive) : false;
          const pageTitle =
            captured?.pageTitle?.trim() || sanitizeTabTitleFallback(tab.title, tabUrl);
          const thumbnailUrl =
            captured?.thumbnailUrl && isValidHttpThumbnailUrl(captured.thumbnailUrl)
              ? captured.thumbnailUrl
              : undefined;
          const durationSec =
            captured?.ok &&
            !isLive &&
            typeof captured.durationSec === 'number' &&
            Number.isFinite(captured.durationSec) &&
            captured.durationSec > 0
              ? captured.durationSec
              : undefined;
          await handleAddToQueue(
            {
              type: 'floatplay:addToQueue',
              pageUrl: tabUrl,
              ...(pageTitle ? { pageTitle } : {}),
              ...(videoSrc ? { videoSrc } : {}),
              ...(thumbnailUrl ? { thumbnailUrl } : {}),
              ...(durationSec !== undefined ? { durationSec } : {}),
              ...(isLive ? { isLive: true } : {}),
            },
            tab,
          );
          return;
        }

        // Universal "Pop out to FloatPlay" context menu (Stremio Web + YouTube + any HTTP(S) page).
        const isStremioTab = isStremioWebUrl(tabUrl);
        if (!isStremioTab && typeof info.linkUrl === 'string' && /^https?:\/\//i.test(info.linkUrl.trim())) {
          const linkUrl = info.linkUrl.trim();
          const directMedia = classifyStreamUrl(linkUrl, undefined, 'media') !== null;
          if (
            directMedia ||
            isYtdlpPreferredSite(linkUrl) ||
            isDrmStreamingSite(linkUrl)
          ) {
            const capturedLink = await sendCaptureToTab(
              tabId,
              {
                type: 'floatplay:captureContextVideo',
                preservePlayback: true,
                linkUrl,
              } satisfies TabInboundMessage,
              frameId,
            );
            const linkTitle = capturedLink?.linkTitle?.trim() || undefined;
            await handlePopOut(
              {
                type: 'floatplay:popOut',
                pageUrl: linkUrl,
                ...(linkTitle ? { pageTitle: linkTitle } : {}),
                ...(directMedia ? { preferredStreamUrl: linkUrl } : {}),
                resolveWithYtdlp: !directMedia && !isDrmStreamingSite(linkUrl),
              },
              tab,
            );
            return;
          }
        }

        let captured = await sendCaptureToTab(
          tabId,
          {
            type: 'floatplay:captureContextVideo',
          } satisfies TabInboundMessage,
          frameId,
        );
        if (
          captured === null &&
          isInjectableHttpUrl(tabUrl) &&
          typeof chromeApi.scripting?.executeScript === 'function'
        ) {
          const injected = await ensureContentScriptsOnTab(tabId, tabUrl);
          if (injected) {
            captured = await sendCaptureToTab(
              tabId,
              {
                type: 'floatplay:captureContextVideo',
              } satisfies TabInboundMessage,
              frameId,
            );
          }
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
          captured?.pageTitle?.trim() || sanitizeTabTitleFallback(tab.title, tabUrl);

        let linkPayload: OpenMediaPayload | undefined;
        let linkStreamUrl: string | undefined;
        if (isStremioTab && typeof info.linkUrl === 'string' && info.linkUrl.trim()) {
          const resolvedLink = await resolveStremioLinkPayload(info.linkUrl, startTimeSec);
          linkPayload = resolvedLink.linkPayload;
          linkStreamUrl = resolvedLink.linkStreamUrl;
        }

        const effectiveVideoSrc = linkStreamUrl ?? videoSrc;
        await handlePopOut(
          {
            type: 'floatplay:popOut',
            pageUrl: tabUrl,
            ...(pageTitle ? { pageTitle } : {}),
            ...(effectiveVideoSrc ? { videoSrc: effectiveVideoSrc } : {}),
            ...(linkPayload ? { payload: linkPayload } : {}),
            ...(startTimeSec !== undefined ? { startTimeSec } : {}),
            ...(isLive ? { isLive: true } : {}),
          },
          tab,
        );
      })();
    });

    chromeApi.permissions?.onAdded?.addListener((perms) => {
      updatePermissionCache(perms, 'add');
      if (!extensionEnabled) {
        return;
      }
      const pending = consumePendingPermissionAction(perms);
      void injectContentScriptsIntoOpenTabs({ force: true });
      if (pending) {
        void (async () => {
          const tab = await chromeApi.tabs.get(pending.tabId).catch(() => null);
          if (!tab) {
            return;
          }
          if (tab.id !== undefined && isInjectableHttpUrl(tab.url)) {
            await ensureContentScriptsOnTab(tab.id, tab.url);
          }
          if (pending.action === 'popOut') {
            await handlePopOut(
              {
                type: 'floatplay:popOut',
                ensureScripts: true,
                ...(pending.preferredStreamUrl
                  ? { preferredStreamUrl: pending.preferredStreamUrl }
                  : {}),
              },
              tab,
            );
          } else {
            await handleAddToQueue(
              {
                type: 'floatplay:addToQueue',
                ensureScripts: true,
                ...(pending.preferredStreamUrl
                  ? { preferredStreamUrl: pending.preferredStreamUrl }
                  : {}),
              },
              tab,
            );
          }
        })();
      }
    });

    chromeApi.permissions?.onRemoved?.addListener((perms) => {
      updatePermissionCache(perms, 'remove');
    });

    chromeApi.runtime.onStartup?.addListener(() => {
      syncContextMenus();
      void initialHydrationPromise.then(() => {
        updateActionBadge(extensionEnabled);
        if (extensionEnabled) {
          void warmRpcConnection();
          void injectContentScriptsIntoOpenTabs({ force: true });
        }
      });
    });
    chromeApi.runtime.onInstalled?.addListener(() => {
      syncContextMenus();
      void initialHydrationPromise.then(() => {
        updateActionBadge(extensionEnabled);
        if (extensionEnabled) {
          void warmRpcConnection();
          void injectContentScriptsIntoOpenTabs({ force: true });
        }
      });
    });
  };

  return {
    ringBuffer,
    stremioCache,
    isExtensionEnabled: () => extensionEnabled,
    setExtensionEnabled,
    getActiveSession: () => (activeSession ? { ...activeSession } : null),
    ready: initialHydrationPromise,
    warmRpcConnection,
    prefetchYouTubeUrl,
    ensureContentScriptsOnTab,
    injectContentScriptsIntoOpenTabs,
    ensureActiveTabScripts,
    handleGetTabInfo,
    handlePopOut,
    handleAddToQueue,
    handleControl,
    handleReturnToTab,
    handlePipHeartbeat,
    registerListeners,
  };
}

const extApi =
  (globalThis as { browser?: ChromeApiSubset }).browser ??
  (typeof chrome !== 'undefined' ? (chrome as unknown as ChromeApiSubset) : undefined);

if (
  extApi &&
  extApi.runtime?.onMessage &&
  extApi.webRequest?.onBeforeSendHeaders &&
  extApi.tabs?.onRemoved
) {
  const controller = createBackgroundController({ chromeApi: extApi });
  controller.registerListeners();
  void controller.ready.then(() => {
    if (controller.isExtensionEnabled()) {
      void controller.warmRpcConnection();
      void controller.ensureActiveTabScripts();
    }
  });
}
