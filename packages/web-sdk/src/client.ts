import {
  FLOATPLAY_RPC_HTTP_URL,
  FLOATPLAY_RPC_WS_URL,
  OPACITY_MAX,
  OPACITY_MIN,
  buildPlayUri,
  buildQueueUri,
  buildWakeUri,
  isPlaybackState,
  isSubtitleInput,
  isTrackType,
  isValidHttpThumbnailUrl,
  isWindowMode,
  validateOpenMediaPayload,
  validatePartialVideoModifiers,
  validateRpcEvent,
  type OpenMediaPayload,
  type PartialVideoModifiers,
  type PlaybackState,
  type RpcEvent,
  type RpcRequest,
  type SubtitleInput,
  type TrackType,
  type WindowMode,
} from '@floatplay/protocol';

const WS_READY_STATE_CONNECTING = 0;
const WS_READY_STATE_OPEN = 1;

const DEFAULT_CONNECT_TIMEOUT_MS = 3000;
const DEFAULT_REQUEST_TIMEOUT_MS = 8000;
const DEFAULT_AVAILABILITY_TIMEOUT_MS = 1500;
const DEFAULT_WAKE_TIMEOUT_MS = 8000;
const DEFAULT_WAKE_RETRY_INTERVAL_MS = 50;
/** Health-probe budget used before WebSocket connects in `open()` and the wake retry loop. */
const FAST_HEALTH_PROBE_TIMEOUT_MS = 300;

/** Stepped wake-retry schedule used when the caller does not pin `wakeRetryIntervalMs`. */
const WAKE_RETRY_SCHEDULE: ReadonlyArray<{ untilElapsedMs: number; delayMs: number }> = [
  { untilElapsedMs: 1000, delayMs: DEFAULT_WAKE_RETRY_INTERVAL_MS },
  { untilElapsedMs: 3000, delayMs: 100 },
];
const WAKE_RETRY_MAX_DELAY_MS = 200;

/**
 * Returns the delay before the next WebSocket reconnect attempt while waking FloatPlay:
 * `50 ms` for the first second, `100 ms` up to three seconds, then capped at `200 ms`.
 */
export function computeWakeRetryDelayMs(elapsedMs: number): number {
  for (const step of WAKE_RETRY_SCHEDULE) {
    if (elapsedMs < step.untilElapsedMs) {
      return step.delayMs;
    }
  }
  return WAKE_RETRY_MAX_DELAY_MS;
}

/**
 * Outcome of a localhost health probe:
 * - `up`: `/v1/health` answered with a 2xx status.
 * - `timeout`: nothing answered within the budget (e.g. Windows loopback SYN retries on a closed port).
 * - `error`: the request failed fast or returned non-2xx (connection refused, CORS/private-network
 *   block, server still starting). A WebSocket attempt is still worthwhile in this case.
 * - `unsupported`: no `fetch` implementation is available.
 */
export type HealthProbeResult = 'up' | 'timeout' | 'error' | 'unsupported';

/** Detailed outcome of a localhost `/v1/health` probe, including optional player `idle` state. */
export interface HealthProbeInfo {
  status: HealthProbeResult;
  idle?: boolean;
}
const DEFAULT_TOKEN_STORAGE_KEY = 'floatplay:rpc-token';

export interface FloatPlayDisconnectedEvent {
  type: 'disconnected';
  code?: number;
  reason?: string;
}

/** All typed events emitted by {@link FloatPlayClient}. */
export type FloatPlayEventName =
  | 'state'
  | 'closed'
  | 'timePos'
  | 'paused'
  | 'speed'
  | 'tracksChanged'
  | 'skipSegments'
  | 'queueChanged'
  | 'windowModeChanged'
  | 'authRequired'
  | 'authResult'
  | 'error'
  | 'ready'
  | 'disconnected';

/** Event payload map keyed by event name, matching `@floatplay/protocol` `RpcEvent` + `'disconnected'`. */
export type FloatPlayEventMap = {
  [K in Exclude<FloatPlayEventName, 'disconnected'>]: Extract<RpcEvent, { type: K }>;
} & {
  disconnected: FloatPlayDisconnectedEvent;
};

export type FloatPlayEventListener<K extends FloatPlayEventName> = (
  event: FloatPlayEventMap[K],
) => void;

export interface WebSocketMessageEventLike {
  data: unknown;
}

export interface WebSocketCloseEventLike {
  code?: number;
  reason?: string;
}

/** Minimal WebSocket structural interface supporting browser WebSocket and test mocks. */
export interface WebSocketLike {
  readonly readyState: number;
  send(data: string): void;
  close(code?: number, reason?: string): void;
  onopen: ((event: unknown) => void) | null;
  onclose: ((event: WebSocketCloseEventLike) => void) | null;
  onerror: ((event: unknown) => void) | null;
  onmessage: ((event: WebSocketMessageEventLike) => void) | null;
}

export type WebSocketConstructorLike = new (url: string) => WebSocketLike;
export type WebSocketFactory = (url: string) => WebSocketLike;
export type UriLauncher = (uri: string) => void | Promise<void>;

export interface FloatPlayClientOptions {
  /** Base HTTP URL for health and state endpoints. Defaults to `http://127.0.0.1:21470`. */
  httpUrl?: string;
  /** WebSocket endpoint URL. Defaults to `ws://127.0.0.1:21470/v1/ws`. */
  wsUrl?: string;
  /** Human-readable client identifier sent during `hello` handshake. */
  clientName?: string;
  /** Semantic client version sent during `hello` handshake. */
  clientVersion?: string;
  /** Caller origin string for third-party web origin approval. */
  origin?: string;
  /** Previously granted origin approval token. */
  token?: string;
  /** Whether approved tokens should be cached in `localStorage` when available. Defaults to `true`. */
  persistToken?: boolean;
  /** Storage key used when persisting origin tokens in `localStorage`. */
  tokenStorageKey?: string;
  /** Allow `file://` media URLs (disabled by default for web callers). */
  allowFileUrl?: boolean;
  /** Timeout for initial WebSocket handshake in milliseconds. */
  connectTimeoutMs?: number;
  /** Timeout for RPC request acknowledgements in milliseconds. */
  requestTimeoutMs?: number;
  /** Total time to wait for FloatPlay to start after triggering `floatplay://`. */
  wakeTimeoutMs?: number;
  /**
   * Fixed delay between WebSocket reconnect attempts while waking FloatPlay. When omitted, a fast
   * stepped schedule is used (`50 ms` for the first second, `100 ms` up to three seconds, `200 ms` cap).
   */
  wakeRetryIntervalMs?: number;
  /**
   * Custom `fetch` implementation (useful for Node/tests). Defaults to `globalThis.fetch`;
   * pass `null` to disable HTTP health probes and rely on WebSocket connects only.
   */
  fetch?: typeof globalThis.fetch | null;
  /** Custom `WebSocket` constructor (useful for Node/tests). */
  WebSocket?: WebSocketConstructorLike;
  /** Custom `WebSocket` factory function (takes precedence over `WebSocket`). */
  createWebSocket?: WebSocketFactory;
  /** Custom `floatplay://` deep-link launcher callback. */
  launchUri?: UriLauncher;
}

export interface ConnectOptions {
  /** Per-call timeout override for establishing the WebSocket RPC handshake (ms). */
  timeoutMs?: number;
}

export interface OpenMediaOptions {
  /** Whether `local-rpc` should resolve page URLs (e.g. YouTube) using `yt-dlp`. */
  resolveWithYtdlp?: boolean;
  /**
   * Deep-link wake strategy if the FloatPlay player is not running yet:
   * - `'play'` (default): launches `floatplay://play?...` and retries WS connection.
   * - `'wake'`: launches `floatplay://wake`, retries WS connection, then sends `openMedia`.
   * - `'none'`: disables `floatplay://` fallback and rejects if unreachable.
   */
  wakeFallback?: 'play' | 'wake' | 'none';
  /** Overrides default wake timeout for this call (ms). */
  wakeTimeoutMs?: number;
  /** Overrides the wake retry interval for this call with a fixed delay (ms). */
  wakeRetryIntervalMs?: number;
  /**
   * When `wakeFallback === 'play'`, controls whether WS `openMedia` is also dispatched
   * after reconnecting if the player does not already report playing this URL.
   */
  sendOpenAfterPlayUri?: boolean;
}

export interface AddToQueueOptions {
  /** Whether `local-rpc` should resolve page URLs (e.g. YouTube) using `yt-dlp` on playback. */
  resolveWithYtdlp?: boolean;
  /** When `true`, inserts the item immediately after the currently playing item. */
  playNext?: boolean;
  /** Optional `http(s)://` thumbnail URL stored on the queue item. */
  thumbnailUrl?: string;
  /** Optional positive duration in seconds stored on the queue item. */
  durationSec?: number;
  /**
   * Deep-link wake strategy if the FloatPlay player is not running yet:
   * - `'queue'` (default): launches `floatplay://queue?...` without interrupting playback.
   * - `'wake'`: launches `floatplay://wake`, retries WS connection, then sends `addToQueue`.
   * - `'none'`: disables `floatplay://` fallback and rejects if unreachable.
   */
  wakeFallback?: 'queue' | 'wake' | 'none';
  /** Overrides default wake timeout for this call (ms). */
  wakeTimeoutMs?: number;
  /** Overrides the wake retry interval for this call with a fixed delay (ms). */
  wakeRetryIntervalMs?: number;
}

export interface AddToQueueResult {
  ok: boolean;
  queueLength?: number;
}

export interface PrefetchOptions {
  /** Optional HTTP headers (e.g. Cookie, User-Agent, Referer) to forward to `local-rpc`. */
  headers?: Record<string, string>;
  /** Request timeout in milliseconds (defaults to `500`). */
  timeoutMs?: number;
}

export interface PrefetchResult {
  ok: boolean;
  cached?: boolean;
  direct?: boolean;
}

/** Typed RPC error thrown by {@link FloatPlayClient}. */
export class FloatPlayError extends Error {
  readonly code: string;
  readonly requestId?: string;

  constructor(code: string, message: string, requestId?: string) {
    super(message);
    this.name = 'FloatPlayError';
    this.code = code;
    if (requestId !== undefined) {
      this.requestId = requestId;
    }
  }
}

interface PendingRequest<T = unknown> {
  kind: 'ack' | 'state' | 'pong';
  resolve: (value: T) => void;
  reject: (err: Error) => void;
  timer: ReturnType<typeof setTimeout>;
}

/**
 * Client for communicating with the FloatPlay desktop player over localhost HTTP/WebSocket RPC
 * (`127.0.0.1:21470`) with automatic `floatplay://` URI wake-up fallback.
 */
export class FloatPlayClient {
  private readonly httpUrl: string;
  private readonly wsUrl: string;
  private readonly clientName: string;
  private readonly clientVersion: string;
  private readonly origin?: string;
  private readonly persistToken: boolean;
  private readonly tokenStorageKey: string;
  private readonly allowFileUrl: boolean;
  private readonly connectTimeoutMs: number;
  private readonly requestTimeoutMs: number;
  private readonly wakeTimeoutMs: number;
  private readonly wakeRetryIntervalMs?: number;
  private readonly fetchImpl?: typeof globalThis.fetch;
  private readonly wsFactory: WebSocketFactory;
  private readonly launchUriImpl?: UriLauncher;

  private token?: string;
  private ws: WebSocketLike | null = null;
  private handshakeReady = false;
  private connectPromise: Promise<void> | null = null;
  private requestCounter = 0;
  private cachedState: PlaybackState | null = null;
  private readonly pending = new Map<string, PendingRequest>();
  private readonly listeners = new Map<
    FloatPlayEventName,
    Set<(event: never) => void>
  >();

  constructor(options: FloatPlayClientOptions = {}) {
    this.httpUrl = (options.httpUrl ?? FLOATPLAY_RPC_HTTP_URL).replace(/\/+$/, '');
    this.wsUrl = options.wsUrl ?? FLOATPLAY_RPC_WS_URL;
    this.clientName = options.clientName ?? '@floatplay/web-sdk';
    this.clientVersion = options.clientVersion ?? '0.1.0';
    this.origin = options.origin ?? detectDefaultOrigin();
    this.persistToken = options.persistToken ?? true;
    this.tokenStorageKey = options.tokenStorageKey ?? DEFAULT_TOKEN_STORAGE_KEY;
    this.allowFileUrl = options.allowFileUrl ?? false;
    this.connectTimeoutMs = options.connectTimeoutMs ?? DEFAULT_CONNECT_TIMEOUT_MS;
    this.requestTimeoutMs = options.requestTimeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS;
    this.wakeTimeoutMs = options.wakeTimeoutMs ?? DEFAULT_WAKE_TIMEOUT_MS;
    this.wakeRetryIntervalMs = options.wakeRetryIntervalMs;
    if (options.fetch === null) {
      this.fetchImpl = undefined;
    } else {
      this.fetchImpl =
        options.fetch ??
        (typeof globalThis.fetch === 'function' ? globalThis.fetch.bind(globalThis) : undefined);
    }
    this.launchUriImpl = options.launchUri;

    if (options.createWebSocket) {
      this.wsFactory = options.createWebSocket;
    } else if (options.WebSocket) {
      const WsCtor = options.WebSocket;
      this.wsFactory = (url: string) => new WsCtor(url);
    } else {
      this.wsFactory = (url: string) => {
        if (typeof globalThis.WebSocket !== 'function') {
          throw new FloatPlayError(
            'WEBSOCKET_UNAVAILABLE',
            'No WebSocket implementation available in this runtime',
          );
        }
        return new globalThis.WebSocket(url) as unknown as WebSocketLike;
      };
    }

    this.token = options.token ?? (this.persistToken ? readStoredToken(this.tokenStorageKey) : undefined);
  }

  /** Returns `true` if a WebSocket session is open and `hello`/`ready` handshake completed. */
  isConnected(): boolean {
    return (
      this.ws !== null &&
      this.ws.readyState === WS_READY_STATE_OPEN &&
      this.handshakeReady
    );
  }

  /** Returns the most recently observed `PlaybackState` snapshot, or `null` if unknown. */
  getCachedState(): PlaybackState | null {
    return this.cachedState;
  }

  /** Returns the currently stored origin approval token, if any. */
  getToken(): string | undefined {
    return this.token;
  }

  /** Probes `GET http://127.0.0.1:21470/v1/health` to check whether FloatPlay is running. */
  async isAvailable(timeoutMs = DEFAULT_AVAILABILITY_TIMEOUT_MS): Promise<boolean> {
    return (await this.probeHealth(timeoutMs)) === 'up';
  }

  /**
   * Proactively asks a running FloatPlay `local-rpc` instance (`POST /v1/prefetch`) to
   * resolve and cache stream metadata for `url` in the background. Never wakes the desktop app
   * and returns `null` if FloatPlay is unreachable or the request fails.
   */
  async prefetch(url: string, options: PrefetchOptions = {}): Promise<PrefetchResult | null> {
    const fetchImpl = this.fetchImpl;
    if (!fetchImpl || !/^https?:\/\//i.test(url)) {
      return null;
    }

    const timeoutMs = options.timeoutMs ?? 500;
    const controller = typeof AbortController === 'function' ? new AbortController() : undefined;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const timeout = new Promise<null>((resolve) => {
      timer = setTimeout(() => {
        controller?.abort();
        resolve(null);
      }, Math.max(0, timeoutMs));
    });

    const request = (async (): Promise<PrefetchResult | null> => {
      try {
        const body: { url: string; headers?: Record<string, string> } = { url };
        if (options.headers && Object.keys(options.headers).length > 0) {
          body.headers = options.headers;
        }
        const response = await fetchImpl(`${this.httpUrl}/v1/prefetch`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(body),
          ...(controller ? { signal: controller.signal } : {}),
        });
        if (!response.ok) {
          return null;
        }
        const json = (await response.json().catch(() => null)) as Partial<PrefetchResult> | null;
        if (!json || typeof json !== 'object' || typeof json.ok !== 'boolean') {
          return { ok: true };
        }
        return {
          ok: json.ok,
          ...(typeof json.cached === 'boolean' ? { cached: json.cached } : {}),
          ...(typeof json.direct === 'boolean' ? { direct: json.direct } : {}),
        };
      } catch {
        return null;
      }
    })();

    try {
      return await Promise.race([request, timeout]);
    } finally {
      clearTimeout(timer);
    }
  }

  /**
   * Probes `/v1/health` and returns status plus optional `idle` state from the JSON response.
   * Always settles within `timeoutMs`, even when the `fetch` implementation ignores `AbortSignal`.
   */
  async probeHealthInfo(timeoutMs = DEFAULT_AVAILABILITY_TIMEOUT_MS): Promise<HealthProbeInfo> {
    const fetchImpl = this.fetchImpl;
    if (!fetchImpl) {
      return { status: 'unsupported' };
    }

    const controller = typeof AbortController === 'function' ? new AbortController() : undefined;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const timeout = new Promise<HealthProbeInfo>((resolve) => {
      timer = setTimeout(() => {
        controller?.abort();
        resolve({ status: 'timeout' });
      }, Math.max(0, timeoutMs));
    });

    const request = (async (): Promise<HealthProbeInfo> => {
      try {
        const response = await fetchImpl(`${this.httpUrl}/v1/health`, {
          method: 'GET',
          cache: 'no-store',
          ...(controller ? { signal: controller.signal } : {}),
        });
        if (!response.ok) {
          return { status: 'error' };
        }
        const json = (await response.json().catch(() => null)) as { idle?: unknown } | null;
        if (json && typeof json === 'object' && typeof json.idle === 'boolean') {
          return { status: 'up', idle: json.idle };
        }
        return { status: 'up' };
      } catch {
        return { status: controller?.signal.aborted ? 'timeout' : 'error' };
      }
    })();

    try {
      return await Promise.race([request, timeout]);
    } finally {
      clearTimeout(timer);
    }
  }

  /**
   * Probes `/v1/health` and classifies the outcome. Always settles within `timeoutMs`, even when
   * the `fetch` implementation ignores `AbortSignal`.
   */
  async probeHealth(timeoutMs = DEFAULT_AVAILABILITY_TIMEOUT_MS): Promise<HealthProbeResult> {
    return (await this.probeHealthInfo(timeoutMs)).status;
  }

  /** Opens a WebSocket RPC connection and completes the `hello` / `ready` handshake. */
  connect(options?: ConnectOptions): Promise<void> {
    if (this.isConnected()) {
      return Promise.resolve();
    }
    if (this.connectPromise) {
      return this.connectPromise;
    }

    const timeoutMs =
      options?.timeoutMs !== undefined &&
      Number.isFinite(options.timeoutMs) &&
      options.timeoutMs > 0
        ? options.timeoutMs
        : this.connectTimeoutMs;

    this.connectPromise = new Promise<void>((resolve, reject) => {
      let settled = false;
      let socket: WebSocketLike;

      try {
        socket = this.wsFactory(this.wsUrl);
      } catch (err) {
        this.connectPromise = null;
        reject(toFloatPlayError(err, 'CONNECTION_FAILED', 'Failed to construct WebSocket'));
        return;
      }

      this.ws = socket;
      this.handshakeReady = false;
      const helloRequestId = this.nextRequestId();

      const cleanupConnect = (): void => {
        clearTimeout(connectTimer);
        this.connectPromise = null;
      };

      const failConnect = (err: FloatPlayError): void => {
        if (settled) {
          return;
        }
        settled = true;
        cleanupConnect();
        if (this.ws === socket) {
          this.detachSocketHandlers(socket);
          try {
            if (
              socket.readyState === WS_READY_STATE_CONNECTING ||
              socket.readyState === WS_READY_STATE_OPEN
            ) {
              socket.close();
            }
          } catch {
            // Ignore close errors during failed connect cleanup.
          }
          this.ws = null;
          this.handshakeReady = false;
        }
        reject(err);
      };

      const succeedConnect = (): void => {
        if (settled) {
          return;
        }
        settled = true;
        this.handshakeReady = true;
        cleanupConnect();
        resolve();
      };

      const connectTimer = setTimeout(() => {
        failConnect(
          new FloatPlayError(
            'CONNECT_TIMEOUT',
            `Timed out connecting to FloatPlay RPC at ${this.wsUrl} after ${timeoutMs}ms`,
          ),
        );
      }, timeoutMs);

      socket.onopen = () => {
        const hello: RpcRequest = {
          type: 'hello',
          requestId: helloRequestId,
          clientName: this.clientName,
          clientVersion: this.clientVersion,
          ...(this.origin ? { origin: this.origin } : {}),
          ...(this.token ? { token: this.token } : {}),
        };
        try {
          socket.send(JSON.stringify(hello));
        } catch (err) {
          failConnect(toFloatPlayError(err, 'SEND_FAILED', 'Failed to send hello handshake'));
        }
      };

      socket.onmessage = (msgEvent) => {
        const parsedEvent = this.parseIncomingEvent(msgEvent.data);
        if (!parsedEvent) {
          return;
        }

        if (!settled) {
          if (parsedEvent.type === 'ready') {
            this.handleRpcEvent(parsedEvent);
            succeedConnect();
            return;
          }
          if (parsedEvent.type === 'ack' && parsedEvent.requestId === helloRequestId) {
            succeedConnect();
            return;
          }
          if (
            parsedEvent.type === 'error' &&
            (parsedEvent.requestId === undefined || parsedEvent.requestId === helloRequestId)
          ) {
            this.handleRpcEvent(parsedEvent);
            failConnect(
              new FloatPlayError(parsedEvent.code, parsedEvent.message, parsedEvent.requestId),
            );
            return;
          }
        }

        this.handleRpcEvent(parsedEvent);
      };

      socket.onerror = () => {
        if (!settled) {
          failConnect(
            new FloatPlayError(
              'CONNECTION_FAILED',
              `WebSocket connection error talking to ${this.wsUrl}`,
            ),
          );
        } else {
          this.emit('error', {
            type: 'error',
            code: 'WEBSOCKET_ERROR',
            message: 'WebSocket transport error',
          });
        }
      };

      socket.onclose = (closeEvent) => {
        if (!settled) {
          const reason = closeEvent?.reason ? `: ${closeEvent.reason}` : '';
          failConnect(
            new FloatPlayError(
              'CONNECTION_CLOSED',
              `WebSocket closed before handshake completed${reason}`,
            ),
          );
          return;
        }

        if (this.ws === socket) {
          this.detachSocketHandlers(socket);
          this.ws = null;
          this.handshakeReady = false;
          this.rejectAllPending(
            new FloatPlayError('DISCONNECTED', 'WebSocket connection to FloatPlay closed'),
          );
          this.emit('disconnected', {
            type: 'disconnected',
            ...(typeof closeEvent?.code === 'number' ? { code: closeEvent.code } : {}),
            ...(typeof closeEvent?.reason === 'string' && closeEvent.reason.length > 0
              ? { reason: closeEvent.reason }
              : {}),
          });
        }
      };
    });

    return this.connectPromise;
  }

  /** Closes any active WebSocket connection and rejects pending RPC requests. */
  disconnect(): void {
    this.connectPromise = null;
    this.handshakeReady = false;
    this.rejectAllPending(new FloatPlayError('DISCONNECTED', 'Client disconnected'));

    const socket = this.ws;
    this.ws = null;
    if (socket) {
      this.detachSocketHandlers(socket);
      try {
        if (
          socket.readyState === WS_READY_STATE_CONNECTING ||
          socket.readyState === WS_READY_STATE_OPEN
        ) {
          socket.close(1000, 'Client disconnect');
        }
      } catch {
        // Ignore errors when closing an already closing socket.
      }
    }
  }

  /**
   * Opens media in FloatPlay. Sends `openMedia` over WebSocket if reachable; otherwise
   * triggers `floatplay://play?...` (or `floatplay://wake`) and retries WebSocket connection.
   */
  async open(payload: OpenMediaPayload, options: OpenMediaOptions = {}): Promise<void> {
    const validation = validateOpenMediaPayload(payload, { allowFileUrl: this.allowFileUrl });
    if (!validation.ok) {
      throw new FloatPlayError('INVALID_PAYLOAD', validation.errors.join('; '));
    }

    const wakeFallback = options.wakeFallback ?? 'play';

    if (this.isConnected()) {
      await this.sendOpenMedia(payload, options.resolveWithYtdlp);
      return;
    }

    // If a background warm/connect handshake is already in flight, join it instead of
    // paying an extra /v1/health probe.
    if (this.connectPromise) {
      try {
        await this.connectPromise;
      } catch (connectErr) {
        if (wakeFallback === 'none') {
          throw connectErr;
        }
      }
      if (this.isConnected()) {
        await this.sendOpenMedia(payload, options.resolveWithYtdlp);
        return;
      }
    }

    if (wakeFallback === 'none') {
      await this.connect();
      await this.sendOpenMedia(payload, options.resolveWithYtdlp);
      return;
    }

    // Always probe HTTP /v1/health before opening a WebSocket when fetch is available so
    // closed-port probes never trigger Firefox's exponential WebSocket reconnect backoff.
    const probe: HealthProbeResult = this.fetchImpl
      ? await this.probeHealth(FAST_HEALTH_PROBE_TIMEOUT_MS)
      : 'unsupported';

    if (probe === 'up' || probe === 'unsupported') {
      let connected = false;
      try {
        await this.connect({
          timeoutMs: Math.min(this.connectTimeoutMs, 1500),
        });
        connected = this.isConnected();
      } catch {
        // Handled below: if /v1/health is up, fall back to HTTP POST /v1/open instead of waking twice.
      }
      if (connected) {
        await this.sendOpenMedia(payload, options.resolveWithYtdlp);
        return;
      }
      if (probe === 'up' && this.fetchImpl) {
        await this.sendOpenMediaHttp(payload, options.resolveWithYtdlp);
        return;
      }
    }

    const uri =
      wakeFallback === 'wake'
        ? buildWakeUri({
            ...(this.origin ? { origin: this.origin } : {}),
            client: this.clientName,
          })
        : buildPlayUri(payload);

    await this.triggerUriLaunch(uri);

    const wakeTimeoutMs = options.wakeTimeoutMs ?? this.wakeTimeoutMs;
    const retryIntervalMs = options.wakeRetryIntervalMs ?? this.wakeRetryIntervalMs;
    const connectMode = await this.connectWithRetry(wakeTimeoutMs, retryIntervalMs);

    if (connectMode === 'http-only') {
      await this.sendOpenMediaHttp(payload, options.resolveWithYtdlp);
      return;
    }

    if (wakeFallback === 'wake') {
      await this.sendOpenMedia(payload, options.resolveWithYtdlp);
      return;
    }

    if (options.sendOpenAfterPlayUri === false) {
      return;
    }

    if (options.resolveWithYtdlp) {
      await this.sendOpenMedia(payload, options.resolveWithYtdlp);
      return;
    }

    const shouldSendOverWs =
      !this.cachedState || this.cachedState.idle || this.cachedState.media?.url !== payload.url;
    if (shouldSendOverWs) {
      await this.sendOpenMedia(payload, options.resolveWithYtdlp);
    }
  }

  /**
   * Appends (or inserts as Play Next) media into FloatPlay's persistent Up-Next Queue
   * without interrupting active playback. Falls back to HTTP `POST /v1/queue` or
   * `floatplay://queue?...` when the desktop app is unreachable.
   */
  async addToQueue(
    payload: OpenMediaPayload,
    options: AddToQueueOptions = {},
  ): Promise<AddToQueueResult> {
    const validation = validateOpenMediaPayload(payload, { allowFileUrl: this.allowFileUrl });
    if (!validation.ok) {
      throw new FloatPlayError('INVALID_PAYLOAD', validation.errors.join('; '));
    }
    if (options.thumbnailUrl !== undefined && !isValidHttpThumbnailUrl(options.thumbnailUrl)) {
      throw new FloatPlayError(
        'INVALID_PAYLOAD',
        'thumbnailUrl must be an http:// or https:// URL <= 2048 characters without credentials, fragments, or control characters',
      );
    }
    if (
      options.durationSec !== undefined &&
      (!Number.isFinite(options.durationSec) || options.durationSec <= 0)
    ) {
      throw new FloatPlayError('INVALID_PAYLOAD', 'durationSec must be a finite number > 0');
    }

    const wakeFallback = options.wakeFallback ?? 'queue';

    if (this.isConnected()) {
      await this.sendAddToQueue(payload, options);
      return { ok: true };
    }

    if (this.connectPromise) {
      try {
        await this.connectPromise;
      } catch (connectErr) {
        if (wakeFallback === 'none') {
          throw connectErr;
        }
      }
      if (this.isConnected()) {
        await this.sendAddToQueue(payload, options);
        return { ok: true };
      }
    }

    if (wakeFallback === 'none') {
      await this.connect();
      await this.sendAddToQueue(payload, options);
      return { ok: true };
    }

    const probe: HealthProbeResult = this.fetchImpl
      ? await this.probeHealth(FAST_HEALTH_PROBE_TIMEOUT_MS)
      : 'unsupported';

    if (probe === 'up' || probe === 'unsupported') {
      if (this.fetchImpl && probe === 'up') {
        return this.sendAddToQueueHttp(payload, options);
      }
      let connected = false;
      try {
        await this.connect({
          timeoutMs: Math.min(this.connectTimeoutMs, 1500),
        });
        connected = this.isConnected();
      } catch {
        // Fall through to deep-link wake fallback when WS is unavailable.
      }
      if (connected) {
        await this.sendAddToQueue(payload, options);
        return { ok: true };
      }
    }

    const uri =
      wakeFallback === 'wake'
        ? buildWakeUri({
            ...(this.origin ? { origin: this.origin } : {}),
            client: this.clientName,
          })
        : buildQueueUri(payload, {
            ...(options.resolveWithYtdlp !== undefined
              ? { resolveWithYtdlp: options.resolveWithYtdlp }
              : {}),
            ...(options.playNext === true ? { playNext: true } : {}),
            ...(options.thumbnailUrl !== undefined ? { thumbnailUrl: options.thumbnailUrl } : {}),
            ...(options.durationSec !== undefined ? { durationSec: options.durationSec } : {}),
          });

    await this.triggerUriLaunch(uri);

    const wakeTimeoutMs = options.wakeTimeoutMs ?? this.wakeTimeoutMs;
    const retryIntervalMs = options.wakeRetryIntervalMs ?? this.wakeRetryIntervalMs;
    const connectMode = await this.connectWithRetry(wakeTimeoutMs, retryIntervalMs);

    if (wakeFallback === 'wake') {
      if (connectMode === 'http-only') {
        return this.sendAddToQueueHttp(payload, options);
      }
      await this.sendAddToQueue(payload, options);
    }
    return { ok: true };
  }

  /** Applies a deep-partial `VideoModifiers` patch to the active player. */
  async setModifiers(partial: PartialVideoModifiers): Promise<void> {
    const validation = validatePartialVideoModifiers(partial);
    if (!validation.ok) {
      throw new FloatPlayError('INVALID_MODIFIERS', validation.errors.join('; '));
    }
    await this.sendAckCommand({
      type: 'setModifiers',
      modifiers: partial,
    });
  }

  /** Resets all video and audio modifiers back to defaults. */
  async resetModifiers(): Promise<void> {
    await this.sendAckCommand({ type: 'resetModifiers' });
  }

  /** Seeks to an absolute timestamp (`relative = false`) or relative offset (`relative = true`). */
  async seek(timeSec: number, relative = false): Promise<void> {
    if (!Number.isFinite(timeSec)) {
      throw new FloatPlayError('INVALID_ARGUMENT', 'seek timeSec must be a finite number');
    }
    if (!relative && timeSec < 0) {
      throw new FloatPlayError(
        'INVALID_ARGUMENT',
        'seek timeSec must be >= 0 for absolute seeks',
      );
    }
    await this.sendAckCommand({
      type: 'seek',
      timeSec,
      relative,
    });
  }

  /** Explicitly pauses (`true`) or resumes (`false`) playback. */
  async setPaused(paused: boolean): Promise<void> {
    if (typeof paused !== 'boolean') {
      throw new FloatPlayError('INVALID_ARGUMENT', 'paused must be a boolean');
    }
    await this.sendAckCommand({
      type: 'setPaused',
      paused,
    });
  }

  /** Toggles play/pause state. */
  async togglePause(): Promise<void> {
    await this.sendAckCommand({ type: 'togglePause' });
  }

  /** Steps playback one frame forward or backward. */
  async frameStep(direction: 'forward' | 'backward'): Promise<void> {
    if (direction !== 'forward' && direction !== 'backward') {
      throw new FloatPlayError('INVALID_ARGUMENT', 'direction must be "forward" or "backward"');
    }
    await this.sendAckCommand({
      type: 'frameStep',
      direction,
    });
  }

  /** Switches desktop window mode (`overlay`, `standard`, `fullscreen`, `game_hook`). */
  async setWindowMode(mode: WindowMode): Promise<void> {
    if (!isWindowMode(mode)) {
      throw new FloatPlayError('INVALID_ARGUMENT', `Invalid window mode: ${String(mode)}`);
    }
    await this.sendAckCommand({
      type: 'setWindowMode',
      mode,
    });
  }

  /** Sets overlay window opacity (`0.15` to `1.0`). */
  async setOpacity(opacity: number): Promise<void> {
    if (!Number.isFinite(opacity) || opacity < OPACITY_MIN || opacity > OPACITY_MAX) {
      throw new FloatPlayError(
        'INVALID_ARGUMENT',
        `opacity must be between ${OPACITY_MIN} and ${OPACITY_MAX}`,
      );
    }
    await this.sendAckCommand({
      type: 'setOpacity',
      opacity,
    });
  }

  /** Selects a video, audio, or subtitle track by ID (`null` disables track). */
  async selectTrack(trackType: TrackType, trackId: number | null): Promise<void> {
    if (!isTrackType(trackType)) {
      throw new FloatPlayError('INVALID_ARGUMENT', `Invalid trackType: ${String(trackType)}`);
    }
    if (trackId !== null && (!Number.isInteger(trackId) || trackId < 0)) {
      throw new FloatPlayError(
        'INVALID_ARGUMENT',
        'trackId must be null or a non-negative integer',
      );
    }
    await this.sendAckCommand({
      type: 'selectTrack',
      trackType,
      trackId,
    });
  }

  /** Loads an external subtitle track into the active player session. */
  async addSubtitle(sub: SubtitleInput): Promise<void> {
    if (!isSubtitleInput(sub, { allowFileUrl: this.allowFileUrl })) {
      throw new FloatPlayError('INVALID_SUBTITLE', 'Invalid SubtitleInput payload');
    }
    await this.sendAckCommand({
      type: 'addSubtitle',
      subtitle: sub,
    });
  }

  /** Closes the currently active media in FloatPlay, optionally exiting the desktop app. */
  async close(options?: { exitApp?: boolean }): Promise<void> {
    if (this.isConnected()) {
      try {
        await this.sendAckCommand({
          type: 'closeMedia',
          ...(options?.exitApp ? { exitApp: true } : {}),
        });
        return;
      } catch (err) {
        if (!this.fetchImpl) {
          throw err;
        }
        await this.sendCloseMediaHttp(options?.exitApp);
        return;
      }
    }

    if (this.fetchImpl) {
      await this.sendCloseMediaHttp(options?.exitApp);
      return;
    }

    throw new FloatPlayError('NOT_CONNECTED', 'Not connected to FloatPlay WebSocket RPC');
  }

  /** Measures RPC round-trip via `ping` and returns server timestamp in milliseconds. */
  async ping(): Promise<number> {
    this.assertConnected();
    const requestId = this.nextRequestId();
    return this.sendWithPending<number>('pong', {
      type: 'ping',
      requestId,
    });
  }

  /** Fetches the current `PlaybackState` via WebSocket (or HTTP `/v1/state` fallback). */
  async getState(): Promise<PlaybackState> {
    if (this.isConnected()) {
      const requestId = this.nextRequestId();
      return this.sendWithPending<PlaybackState>('state', {
        type: 'getState',
        requestId,
      });
    }

    if (!this.fetchImpl) {
      throw new FloatPlayError('NOT_CONNECTED', 'Not connected to FloatPlay WebSocket RPC');
    }

    const controller = typeof AbortController === 'function' ? new AbortController() : undefined;
    const timer = setTimeout(() => {
      controller?.abort();
    }, this.requestTimeoutMs);

    try {
      const response = await this.fetchImpl(`${this.httpUrl}/v1/state`, {
        method: 'GET',
        cache: 'no-store',
        ...(controller ? { signal: controller.signal } : {}),
      });
      if (!response.ok) {
        throw new FloatPlayError(
          'HTTP_ERROR',
          `GET /v1/state failed with status ${response.status}`,
        );
      }
      const json: unknown = await response.json();
      const candidate =
        typeof json === 'object' && json !== null && 'state' in json
          ? (json as { state: unknown }).state
          : json;
      if (!isPlaybackState(candidate)) {
        throw new FloatPlayError('INVALID_RESPONSE', 'Server returned invalid PlaybackState');
      }
      this.cachedState = candidate;
      return candidate;
    } finally {
      clearTimeout(timer);
    }
  }

  /** Subscribes to a typed FloatPlay event and returns an unsubscribe function. */
  on<K extends FloatPlayEventName>(event: K, cb: FloatPlayEventListener<K>): () => void {
    let set = this.listeners.get(event);
    if (!set) {
      set = new Set();
      this.listeners.set(event, set);
    }
    set.add(cb as (event: never) => void);
    return () => {
      this.off(event, cb);
    };
  }

  /** Removes a previously registered listener for `event`. */
  off<K extends FloatPlayEventName>(event: K, cb: FloatPlayEventListener<K>): void {
    const set = this.listeners.get(event);
    if (!set) {
      return;
    }
    set.delete(cb as (event: never) => void);
    if (set.size === 0) {
      this.listeners.delete(event);
    }
  }

  /** Registers a one-shot listener that automatically unsubscribes after its first delivery. */
  once<K extends FloatPlayEventName>(event: K, cb: FloatPlayEventListener<K>): () => void {
    const wrapper: FloatPlayEventListener<K> = (payload) => {
      this.off(event, wrapper);
      cb(payload);
    };
    return this.on(event, wrapper);
  }

  private async sendOpenMedia(
    payload: OpenMediaPayload,
    resolveWithYtdlp?: boolean,
  ): Promise<void> {
    await this.sendAckCommand({
      type: 'openMedia',
      payload,
      ...(resolveWithYtdlp !== undefined ? { resolveWithYtdlp } : {}),
    });
  }

  private async sendAddToQueue(
    payload: OpenMediaPayload,
    options: AddToQueueOptions,
  ): Promise<void> {
    await this.sendAckCommand({
      type: 'addToQueue',
      payload,
      ...(options.resolveWithYtdlp !== undefined
        ? { resolveWithYtdlp: options.resolveWithYtdlp }
        : {}),
      ...(options.playNext !== undefined ? { playNext: options.playNext } : {}),
      ...(options.thumbnailUrl !== undefined ? { thumbnailUrl: options.thumbnailUrl } : {}),
      ...(options.durationSec !== undefined ? { durationSec: options.durationSec } : {}),
    });
  }

  private async sendAddToQueueHttp(
    payload: OpenMediaPayload,
    options: AddToQueueOptions,
  ): Promise<AddToQueueResult> {
    const fetchImpl = this.fetchImpl;
    if (!fetchImpl) {
      throw new FloatPlayError(
        'CONNECTION_FAILED',
        'Cannot fall back to HTTP POST /v1/queue without a fetch implementation',
      );
    }

    const controller = typeof AbortController === 'function' ? new AbortController() : undefined;
    const timer = setTimeout(() => {
      controller?.abort();
    }, this.requestTimeoutMs);

    try {
      const response = await fetchImpl(`${this.httpUrl}/v1/queue`, {
        method: 'POST',
        cache: 'no-store',
        headers: {
          'Content-Type': 'application/json',
          ...(this.token ? { 'X-FloatPlay-Token': this.token } : {}),
        },
        body: JSON.stringify({
          payload,
          ...(options.resolveWithYtdlp !== undefined
            ? { resolveWithYtdlp: options.resolveWithYtdlp }
            : {}),
          ...(options.playNext !== undefined ? { playNext: options.playNext } : {}),
          ...(options.thumbnailUrl !== undefined ? { thumbnailUrl: options.thumbnailUrl } : {}),
          ...(options.durationSec !== undefined ? { durationSec: options.durationSec } : {}),
        }),
        ...(controller ? { signal: controller.signal } : {}),
      });

      const json = (await response.json().catch(() => null)) as {
        ok?: boolean;
        token?: unknown;
        queueLength?: unknown;
        code?: string;
        message?: string;
      } | null;

      if (!response.ok) {
        throw new FloatPlayError(
          json?.code || 'HTTP_ERROR',
          json?.message || `POST /v1/queue failed with status ${response.status}`,
        );
      }

      if (typeof json?.token === 'string' && json.token.trim().length > 0) {
        this.token = json.token;
        if (this.persistToken) {
          writeStoredToken(this.tokenStorageKey, json.token);
        }
      }

      return {
        ok: true,
        ...(typeof json?.queueLength === 'number' && Number.isFinite(json.queueLength)
          ? { queueLength: json.queueLength }
          : {}),
      };
    } finally {
      clearTimeout(timer);
    }
  }

  private async sendOpenMediaHttp(
    payload: OpenMediaPayload,
    resolveWithYtdlp?: boolean,
  ): Promise<void> {
    const fetchImpl = this.fetchImpl;
    if (!fetchImpl) {
      throw new FloatPlayError(
        'CONNECTION_FAILED',
        'Cannot fall back to HTTP POST /v1/open without a fetch implementation',
      );
    }

    const controller = typeof AbortController === 'function' ? new AbortController() : undefined;
    const timer = setTimeout(() => {
      controller?.abort();
    }, this.requestTimeoutMs);

    try {
      const response = await fetchImpl(`${this.httpUrl}/v1/open`, {
        method: 'POST',
        cache: 'no-store',
        headers: {
          'Content-Type': 'application/json',
          ...(this.token ? { 'X-FloatPlay-Token': this.token } : {}),
        },
        body: JSON.stringify({
          payload,
          ...(resolveWithYtdlp !== undefined ? { resolveWithYtdlp } : {}),
        }),
        ...(controller ? { signal: controller.signal } : {}),
      });

      const json = (await response.json().catch(() => null)) as {
        ok?: boolean;
        token?: unknown;
        code?: string;
        message?: string;
      } | null;

      if (!response.ok) {
        throw new FloatPlayError(
          json?.code || 'HTTP_ERROR',
          json?.message || `POST /v1/open failed with status ${response.status}`,
        );
      }

      if (typeof json?.token === 'string' && json.token.trim().length > 0) {
        this.token = json.token;
        if (this.persistToken) {
          writeStoredToken(this.tokenStorageKey, json.token);
        }
      }
    } finally {
      clearTimeout(timer);
    }
  }

  private async sendCloseMediaHttp(exitApp?: boolean): Promise<void> {
    const fetchImpl = this.fetchImpl;
    if (!fetchImpl) {
      throw new FloatPlayError('NOT_CONNECTED', 'Not connected to FloatPlay WebSocket RPC');
    }

    const controller = typeof AbortController === 'function' ? new AbortController() : undefined;
    const timer = setTimeout(() => {
      controller?.abort();
    }, this.requestTimeoutMs);

    try {
      const response = await fetchImpl(`${this.httpUrl}/v1/close`, {
        method: 'POST',
        cache: 'no-store',
        headers: {
          'Content-Type': 'application/json',
          ...(this.token ? { 'X-FloatPlay-Token': this.token } : {}),
        },
        body: JSON.stringify(exitApp ? { exitApp: true } : {}),
        ...(controller ? { signal: controller.signal } : {}),
      });

      const json = (await response.json().catch(() => null)) as {
        ok?: boolean;
        code?: string;
        message?: string;
      } | null;

      if (!response.ok) {
        throw new FloatPlayError(
          json?.code || 'HTTP_ERROR',
          json?.message || `POST /v1/close failed with status ${response.status}`,
        );
      }
    } finally {
      clearTimeout(timer);
    }
  }

  /**
   * Reconnects after a launch until the handshake succeeds or `timeoutMs` elapses.
   * Uses a fixed delay when `fixedRetryIntervalMs` is provided, otherwise the fast stepped
   * schedule from {@link computeWakeRetryDelayMs}. When `fetch` is available, only opens a
   * WebSocket once `/v1/health` responds `200 OK` so closed ports never trigger Firefox's
   * exponential WebSocket reconnect backoff; returns `'http-only'` if health is up while
   * WebSocket fails so callers can deliver `POST /v1/open`.
   */
  private async connectWithRetry(
    timeoutMs: number,
    fixedRetryIntervalMs?: number,
  ): Promise<'ws' | 'http-only'> {
    const startedAt = Date.now();
    const deadline = startedAt + timeoutMs;
    let lastError: unknown;

    while (true) {
      if (this.isConnected()) {
        return 'ws';
      }

      if (!this.fetchImpl) {
        const remainingForConnect = Math.max(1, deadline - Date.now());
        try {
          await this.connect({
            timeoutMs: Math.max(
              200,
              Math.min(this.connectTimeoutMs, 1500, remainingForConnect),
            ),
          });
          return 'ws';
        } catch (err) {
          lastError = err;
        }
      } else {
        const remainingForProbe = deadline - Date.now();
        const probe = await this.probeHealth(
          Math.max(1, Math.min(FAST_HEALTH_PROBE_TIMEOUT_MS, remainingForProbe)),
        );

        if (probe === 'up') {
          const remainingForConnect = Math.max(1, deadline - Date.now());
          try {
            await this.connect({
              timeoutMs: Math.max(
                200,
                Math.min(this.connectTimeoutMs, 1500, remainingForConnect),
              ),
            });
            return 'ws';
          } catch (err) {
            lastError = err;
            if ((await this.probeHealth(FAST_HEALTH_PROBE_TIMEOUT_MS)) === 'up') {
              return 'http-only';
            }
          }
        }
      }

      const now = Date.now();
      const remaining = deadline - now;
      if (remaining <= 0) {
        throw toFloatPlayError(
          lastError,
          'WAKE_TIMEOUT',
          `FloatPlay did not become reachable over WebSocket within ${timeoutMs}ms`,
        );
      }
      const stepDelay = fixedRetryIntervalMs ?? computeWakeRetryDelayMs(now - startedAt);
      await delay(Math.min(Math.max(0, stepDelay), remaining));
    }
  }

  private async triggerUriLaunch(uri: string): Promise<void> {
    if (this.launchUriImpl) {
      await this.launchUriImpl(uri);
      return;
    }

    if (typeof document !== 'undefined' && document.body) {
      const iframe = document.createElement('iframe');
      iframe.style.display = 'none';
      iframe.setAttribute('aria-hidden', 'true');
      iframe.src = uri;
      document.body.appendChild(iframe);
      setTimeout(() => {
        iframe.remove();
      }, 1000);
      return;
    }

    if (typeof window !== 'undefined' && window.location) {
      window.location.assign(uri);
      return;
    }

    throw new FloatPlayError(
      'NO_URI_LAUNCHER',
      'No launchUri handler or browser DOM available to trigger floatplay:// URI',
    );
  }

  private sendAckCommand(
    requestWithoutId:
      | Omit<Extract<RpcRequest, { type: 'openMedia' }>, 'requestId'>
      | Omit<Extract<RpcRequest, { type: 'setModifiers' }>, 'requestId'>
      | Omit<Extract<RpcRequest, { type: 'resetModifiers' }>, 'requestId'>
      | Omit<Extract<RpcRequest, { type: 'seek' }>, 'requestId'>
      | Omit<Extract<RpcRequest, { type: 'setPaused' }>, 'requestId'>
      | Omit<Extract<RpcRequest, { type: 'togglePause' }>, 'requestId'>
      | Omit<Extract<RpcRequest, { type: 'frameStep' }>, 'requestId'>
      | Omit<Extract<RpcRequest, { type: 'setWindowMode' }>, 'requestId'>
      | Omit<Extract<RpcRequest, { type: 'setOpacity' }>, 'requestId'>
      | Omit<Extract<RpcRequest, { type: 'selectTrack' }>, 'requestId'>
      | Omit<Extract<RpcRequest, { type: 'addSubtitle' }>, 'requestId'>
      | Omit<Extract<RpcRequest, { type: 'addToQueue' }>, 'requestId'>
      | Omit<Extract<RpcRequest, { type: 'closeMedia' }>, 'requestId'>,
  ): Promise<void> {
    this.assertConnected();
    const requestId = this.nextRequestId();
    const request = { ...requestWithoutId, requestId } as RpcRequest;
    return this.sendWithPending<void>('ack', request);
  }

  private sendWithPending<T>(kind: PendingRequest['kind'], request: RpcRequest): Promise<T> {
    this.assertConnected();
    const socket = this.ws!;
    const requestId = request.requestId ?? this.nextRequestId();
    const withId = request.requestId ? request : ({ ...request, requestId } as RpcRequest);

    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(requestId);
        reject(
          new FloatPlayError(
            'REQUEST_TIMEOUT',
            `RPC request "${withId.type}" (${requestId}) timed out after ${this.requestTimeoutMs}ms`,
            requestId,
          ),
        );
      }, this.requestTimeoutMs);

      this.pending.set(requestId, {
        kind,
        resolve: resolve as (value: unknown) => void,
        reject,
        timer,
      });

      try {
        socket.send(JSON.stringify(withId));
      } catch (err) {
        clearTimeout(timer);
        this.pending.delete(requestId);
        reject(toFloatPlayError(err, 'SEND_FAILED', `Failed to send "${withId.type}"`, requestId));
      }
    });
  }

  private parseIncomingEvent(raw: unknown): RpcEvent | null {
    if (typeof raw !== 'string') {
      return null;
    }

    let parsed: unknown;
    try {
      parsed = JSON.parse(raw);
    } catch {
      this.emit('error', {
        type: 'error',
        code: 'INVALID_JSON',
        message: 'Received malformed JSON frame from FloatPlay RPC',
      });
      return null;
    }

    const validated = validateRpcEvent(parsed);
    if (!validated.ok) {
      this.emit('error', {
        type: 'error',
        code: 'INVALID_EVENT',
        message: validated.errors.join('; '),
      });
      return null;
    }

    return validated.value;
  }

  private handleRpcEvent(event: RpcEvent): void {
    switch (event.type) {
      case 'ack': {
        const pending = this.pending.get(event.requestId);
        if (pending && pending.kind === 'ack') {
          clearTimeout(pending.timer);
          this.pending.delete(event.requestId);
          pending.resolve(undefined);
        }
        return;
      }

      case 'pong': {
        if (event.requestId) {
          const pending = this.pending.get(event.requestId);
          if (pending && pending.kind === 'pong') {
            clearTimeout(pending.timer);
            this.pending.delete(event.requestId);
            pending.resolve(event.timestampMs);
          }
        } else {
          for (const [reqId, pending] of this.pending.entries()) {
            if (pending.kind === 'pong') {
              clearTimeout(pending.timer);
              this.pending.delete(reqId);
              pending.resolve(event.timestampMs);
              break;
            }
          }
        }
        return;
      }

      case 'error': {
        if (event.requestId) {
          const pending = this.pending.get(event.requestId);
          if (pending) {
            clearTimeout(pending.timer);
            this.pending.delete(event.requestId);
            pending.reject(new FloatPlayError(event.code, event.message, event.requestId));
          }
        }
        this.emit('error', event);
        return;
      }

      case 'state': {
        this.cachedState = event.state;
        for (const [reqId, pending] of this.pending.entries()) {
          if (pending.kind === 'state') {
            clearTimeout(pending.timer);
            this.pending.delete(reqId);
            pending.resolve(event.state);
          }
        }
        this.emit('state', event);
        return;
      }

      case 'authResult': {
        if (event.approved && event.token) {
          this.token = event.token;
          if (this.persistToken) {
            writeStoredToken(this.tokenStorageKey, event.token);
          }
        }
        this.emit('authResult', event);
        return;
      }

      case 'timePos': {
        if (this.cachedState) {
          this.cachedState = {
            ...this.cachedState,
            timePosSec: event.timePosSec,
            ...(event.durationSec !== undefined ? { durationSec: event.durationSec } : {}),
          };
        }
        this.emit('timePos', event);
        return;
      }

      case 'paused': {
        if (this.cachedState) {
          this.cachedState = {
            ...this.cachedState,
            paused: event.paused,
          };
        }
        this.emit('paused', event);
        return;
      }

      case 'speed': {
        if (this.cachedState) {
          this.cachedState = {
            ...this.cachedState,
            modifiers: {
              ...this.cachedState.modifiers,
              speed: event.speed,
            },
            effectiveSpeed: event.effectiveSpeed,
            ...(event.silenceActive !== undefined
              ? { silenceActive: event.silenceActive }
              : {}),
            ...(event.holdBoostActive !== undefined
              ? { holdBoostActive: event.holdBoostActive }
              : {}),
          };
        }
        this.emit('speed', event);
        return;
      }

      case 'tracksChanged': {
        if (this.cachedState) {
          this.cachedState = {
            ...this.cachedState,
            tracks: event.tracks,
          };
        }
        this.emit('tracksChanged', event);
        return;
      }

      case 'skipSegments': {
        if (this.cachedState) {
          this.cachedState = {
            ...this.cachedState,
            skipSegments: event.segments,
          };
        }
        this.emit('skipSegments', event);
        return;
      }

      case 'queueChanged':
        this.emit('queueChanged', event);
        return;

      case 'windowModeChanged': {
        if (this.cachedState) {
          this.cachedState = {
            ...this.cachedState,
            windowMode: event.mode,
          };
        }
        this.emit('windowModeChanged', event);
        return;
      }

      case 'closed': {
        if (this.cachedState) {
          this.cachedState = {
            ...this.cachedState,
            idle: true,
            timePosSec: event.lastTimePosSec,
          };
        }
        this.emit('closed', event);
        return;
      }

      case 'ready':
        this.emit('ready', event);
        return;

      case 'authRequired':
        this.emit('authRequired', event);
        return;
    }
  }

  private emit<K extends FloatPlayEventName>(event: K, payload: FloatPlayEventMap[K]): void {
    const set = this.listeners.get(event);
    if (!set || set.size === 0) {
      return;
    }
    for (const listener of [...set]) {
      try {
        (listener as FloatPlayEventListener<K>)(payload);
      } catch {
        // Isolate subscriber exceptions so remaining listeners and the RPC loop continue cleanly.
      }
    }
  }

  private assertConnected(): void {
    if (!this.isConnected()) {
      throw new FloatPlayError('NOT_CONNECTED', 'Not connected to FloatPlay WebSocket RPC');
    }
  }

  private nextRequestId(): string {
    this.requestCounter += 1;
    return `fp-${this.requestCounter}-${Date.now().toString(36)}`;
  }

  private detachSocketHandlers(socket: WebSocketLike): void {
    socket.onopen = null;
    socket.onclose = null;
    socket.onerror = null;
    socket.onmessage = null;
  }

  private rejectAllPending(error: FloatPlayError): void {
    for (const [id, pending] of this.pending.entries()) {
      clearTimeout(pending.timer);
      this.pending.delete(id);
      pending.reject(error);
    }
  }
}

function detectDefaultOrigin(): string | undefined {
  if (typeof globalThis.location?.origin === 'string') {
    const origin = globalThis.location.origin;
    if (origin && origin !== 'null') {
      return origin;
    }
  }
  return undefined;
}

function readStoredToken(key: string): string | undefined {
  if (typeof globalThis.window === 'undefined') {
    return undefined;
  }
  try {
    const storage = globalThis.window.localStorage;
    const value = storage?.getItem(key);
    return value && value.trim().length > 0 ? value : undefined;
  } catch {
    return undefined;
  }
}

function writeStoredToken(key: string, token: string): void {
  if (typeof globalThis.window === 'undefined') {
    return;
  }
  try {
    globalThis.window.localStorage?.setItem(key, token);
  } catch {
    // Ignore storage quota or sandbox access errors.
  }
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function toFloatPlayError(
  err: unknown,
  fallbackCode: string,
  fallbackMessage: string,
  requestId?: string,
): FloatPlayError {
  if (err instanceof FloatPlayError) {
    return err;
  }
  if (err instanceof Error) {
    return new FloatPlayError(fallbackCode, err.message || fallbackMessage, requestId);
  }
  return new FloatPlayError(fallbackCode, fallbackMessage, requestId);
}
