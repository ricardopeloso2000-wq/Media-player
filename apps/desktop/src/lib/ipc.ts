import {
  FLOATPLAY_RPC_HTTP_URL,
  FLOATPLAY_RPC_WS_URL,
  OPACITY_MAX,
  OPACITY_MIN,
  SPEED_MAX,
  SPEED_MIN,
  clampVideoModifiers,
  createDefaultVideoModifiers,
  createInitialPlaybackState,
  mergeVideoModifiers,
  validateRpcEvent,
} from '@floatplay/protocol';
import type {
  AbLoopState,
  Bookmark,
  BufferPreset,
  ContextProfile,
  GameProcessInfo,
  OpenMediaPayload,
  PartialVideoModifiers,
  PlatformCapabilities,
  PlaybackState,
  RpcEvent,
  RpcRequest,
  SkipSegment,
  SkipSegmentCategory,
  SubtitleInput,
  TrackType,
  WindowMode,
} from '@floatplay/protocol';
import {
  DEFAULT_HOLD_BOOST_MULTIPLIER,
  computeCursorFocalZoomPan,
} from './gestures.ts';
import type { InspectorTabId } from './inspector.ts';
import {
  DEFAULT_KEYBINDS,
  mergeKeybinds,
  type KeybindActionId,
} from './keybinds.ts';
import { UNDO_TOAST_DURATION_MS } from './hudState.ts';

export type WindowLabel = 'main' | 'inspector';
export type BridgeMode = 'tauri' | 'ws' | 'demo';

export interface SkipPreferences {
  sponsorBlockEnabled: boolean;
  aniSkipEnabled: boolean;
  chapterAutoSkipEnabled: boolean;
  autoSkipEnabled: boolean;
  autoSkipCategories: SkipSegmentCategory[];
}

export interface UserPreferencesDto {
  alwaysOnTop: boolean;
  holdBoostMultiplier: number;
  skipPrefs: SkipPreferences;
  bufferPreset: BufferPreset;
}

export interface RpcAuthPrompt {
  origin: string;
  message: string;
}

export interface SkipUndoToast {
  segment: SkipSegment;
  fromSec: number;
  toSec: number;
  expiresAtMs: number;
}

export interface OpenSubtitlesCandidate {
  id: string;
  title: string;
  lang: string;
  label: string;
  url: string;
  downloads: number;
  hashMatched: boolean;
}

export interface TraktDeviceCodeInfo {
  deviceCode: string;
  userCode: string;
  verificationUrl: string;
  expiresInSec: number;
  intervalSec: number;
}

export interface TraktAuthState {
  connected: boolean;
  username?: string;
  pendingCode?: TraktDeviceCodeInfo | null;
  statusMessage?: string;
}

export interface StremioAuthState {
  connected: boolean;
  email?: string | null;
  syncProgressEnabled: boolean;
  statusMessage?: string | null;
  customAddons?: string[];
}

export interface StremioEpisodeItem {
  id: string;
  season: number;
  episode: number;
  title: string;
  thumbnail?: string | null;
  released?: string | null;
  localFileIndex?: number | null;
  isCurrent: boolean;
  watched: boolean;
}

export interface StremioSeriesContext {
  imdbId: string;
  seriesTitle: string;
  activeInfoHash?: string | null;
  activeFileIndex?: number | null;
  activeSeason?: number | null;
  activeEpisode?: number | null;
  seasons: number[];
  episodes: StremioEpisodeItem[];
  addonStreamsAvailable: boolean;
  activeBingeGroup?: string | null;
}

export interface StremioAddonStream {
  addonName: string;
  name?: string | null;
  title?: string | null;
  description?: string | null;
  url?: string | null;
  infoHash?: string | null;
  fileIdx?: number | null;
  bingeGroup?: string | null;
  sources?: string[];
  proxyHeaders?: Record<string, string> | null;
}

export interface DesktopBridgeSnapshot {
  mode: BridgeMode;
  wsConnected: boolean;
  state: PlaybackState;
  bookmarks: Bookmark[];
  games: GameProcessInfo[];
  alwaysOnTop: boolean;
  inspectorOpen: boolean;
  inspectorTab: InspectorTabId;
  holdBoostMultiplier: number;
  skipPrefs: SkipPreferences;
  bufferPreset: BufferPreset;
  authPrompt: RpcAuthPrompt | null;
  undoSkipToast: SkipUndoToast | null;
  openSubtitlesResults: OpenSubtitlesCandidate[];
  openSubtitlesLoading: boolean;
  trakt: TraktAuthState;
  stremioAuth: StremioAuthState;
  stremioContext: StremioSeriesContext | null;
  contextProfiles: ContextProfile[];
  keybinds: Record<KeybindActionId, string>;
  platformCapabilities: PlatformCapabilities;
}

export function createDefaultPlatformCapabilities(): PlatformCapabilities {
  return {
    os: 'windows',
    displayServer: 'win32',
    supportsExcludeFromCapture: true,
    supportsScreenShareMode: true,
    supportsGameHook: true,
    webviewDrmSupport: 'full',
    primaryModifierLabel: 'Ctrl',
  };
}

export interface TauriApiAdapter {
  invoke: <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
  listen: <T>(
    event: string,
    handler: (event: { payload: T }) => void,
  ) => Promise<() => void>;
}

export interface BridgeOptions {
  enableWebSocket?: boolean;
  enableBroadcastSync?: boolean;
  seedDemoMedia?: boolean;
  wsUrl?: string;
  tauriApi?: TauriApiAdapter;
}

interface TauriLikeWindow {
  __TAURI_INTERNALS__?: unknown;
  __TAURI__?: unknown;
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function roundTo(value: number, decimals: number): number {
  const factor = 10 ** decimals;
  return Math.round(value * factor) / factor;
}

export function isTauriRuntime(): boolean {
  if (typeof window === 'undefined') {
    return false;
  }
  const win = window as unknown as TauriLikeWindow;
  return Boolean(win.__TAURI_INTERNALS__ || win.__TAURI__);
}

export function detectInitialWindowLabel(): WindowLabel {
  if (typeof window === 'undefined') {
    return 'main';
  }
  const params = new URLSearchParams(window.location.search);
  if (params.get('window') === 'inspector') {
    return 'inspector';
  }
  if (window.location.hash.includes('inspector')) {
    return 'inspector';
  }
  return 'main';
}

export async function resolveWindowLabel(): Promise<WindowLabel> {
  const queryLabel = detectInitialWindowLabel();
  if (queryLabel === 'inspector') {
    return 'inspector';
  }
  if (isTauriRuntime()) {
    try {
      const { getCurrentWindow } = await import('@tauri-apps/api/window');
      const current = getCurrentWindow();
      if (current.label === 'inspector') {
        return 'inspector';
      }
    } catch {
      // Fall back to URL label when Tauri window handle is unavailable.
    }
  }
  return 'main';
}

export function createDemoGames(): GameProcessInfo[] {
  return [
    {
      pid: 14820,
      exeName: 'Cyberpunk2077.exe',
      windowTitle: 'Cyberpunk 2077 (DX12)',
      graphicsApi: 'dx12',
      isFullscreen: true,
      blockedByAntiCheat: false,
      attached: false,
    },
    {
      pid: 22910,
      exeName: 'Hades2.exe',
      windowTitle: 'Hades II',
      graphicsApi: 'dx11',
      isFullscreen: true,
      blockedByAntiCheat: false,
      attached: false,
    },
    {
      pid: 31044,
      exeName: 'ELDENRING.exe',
      windowTitle: 'ELDEN RING',
      graphicsApi: 'dx12',
      isFullscreen: true,
      blockedByAntiCheat: true,
      antiCheatReason: 'EasyAntiCheat service active',
      attached: false,
    },
    {
      pid: 40512,
      exeName: 'VALORANT-Win64-Shipping.exe',
      windowTitle: 'VALORANT',
      graphicsApi: 'dx11',
      isFullscreen: true,
      blockedByAntiCheat: true,
      antiCheatReason: 'Vanguard (vgk.sys) kernel driver active',
      attached: false,
    },
  ];
}

export function createDemoPlaybackState(): PlaybackState {
  const base = createInitialPlaybackState();
  return {
    ...base,
    idle: false,
    media: {
      url: 'http://127.0.0.1:11470/demo-stream/0',
      title: 'Cyberpunk: Edgerunners · S01E01 — Let You Down',
      imdbId: 'tt12590266',
      season: 1,
      episode: 1,
      sourceOrigin: 'stremio-m3u',
    },
    timePosSec: 184,
    durationSec: 1480,
    bufferedSec: 260,
    paused: false,
    buffering: false,
    eofReached: false,
    windowMode: 'overlay',
    opacity: 0.96,
    modifiers: createDefaultVideoModifiers(),
    effectiveSpeed: 1.0,
    silenceActive: false,
    holdBoostActive: false,
    tracks: [
      { id: 1, type: 'video', title: 'HEVC 10-bit HDR', codec: 'hevc', width: 1920, height: 1080, selected: true },
      { id: 2, type: 'audio', title: 'Japanese 5.1 FLAC', lang: 'jpn', codec: 'flac', channels: 6, selected: true, default: true },
      { id: 3, type: 'audio', title: 'English 2.0 AAC', lang: 'eng', codec: 'aac', channels: 2, selected: false },
      { id: 4, type: 'sub', title: 'English [ASS Signs & Songs]', lang: 'eng', codec: 'ass', selected: true, default: true },
      { id: 5, type: 'sub', title: 'English [OpenSubtitles]', lang: 'eng', codec: 'srt', external: true, selected: false },
      { id: 6, type: 'sub', title: 'Spanish (LatAm)', lang: 'spa', codec: 'srt', external: true, selected: false },
    ],
    chapters: [
      { index: 0, title: 'Prologue', startSec: 0, endSec: 95 },
      { index: 1, title: 'Opening Theme', startSec: 95, endSec: 185 },
      { index: 2, title: 'Act I: Night City', startSec: 185, endSec: 780 },
      { index: 3, title: 'Act II: Chrome', startSec: 780, endSec: 1360 },
      { index: 4, title: 'Ending Credits', startSec: 1360, endSec: 1480 },
    ],
    skipSegments: [
      {
        id: 'aniskip-op-1',
        startSec: 95,
        endSec: 185,
        category: 'op',
        source: 'aniskip',
        label: 'Opening (AniSkip)',
        autoSkip: true,
        actionType: 'skip',
      },
      {
        id: 'sb-sponsor-1',
        startSec: 520,
        endSec: 575,
        category: 'sponsor',
        source: 'sponsorblock',
        label: 'Sponsor Segment',
        autoSkip: true,
        actionType: 'skip',
      },
      {
        id: 'aniskip-ed-1',
        startSec: 1360,
        endSec: 1455,
        category: 'ed',
        source: 'aniskip',
        label: 'Ending (AniSkip)',
        autoSkip: false,
        actionType: 'skip',
      },
    ],
    abLoop: { aSec: null, bSec: null, enabled: false },
    attachedGame: null,
    error: null,
  };
}

export function createDemoBookmarks(): Bookmark[] {
  return [
    {
      id: 'bm-demo-1',
      mediaKey: 'tt12590266:1:1',
      timeSec: 215,
      label: 'Opening sequence drop',
      createdAt: '2026-11-30T19:00:00Z',
    },
    {
      id: 'bm-demo-2',
      mediaKey: 'tt12590266:1:1',
      timeSec: 842,
      label: 'Key dialogue',
      createdAt: '2026-11-30T19:10:00Z',
    },
  ];
}

export function findNextStremioEpisode(
  ctx: StremioSeriesContext | null | undefined,
): StremioEpisodeItem | null {
  if (!ctx || ctx.episodes.length === 0) {
    return null;
  }
  const includeSpecials = ctx.activeSeason === 0;
  const ordered = ctx.episodes
    .filter((ep) => includeSpecials || ep.season > 0)
    .slice()
    .sort((a, b) => (a.season !== b.season ? a.season - b.season : a.episode - b.episode));

  if (ordered.length === 0) {
    return null;
  }

  let currentIndex = ordered.findIndex(
    (ep) =>
      ep.isCurrent ||
      (ctx.activeSeason != null &&
        ctx.activeEpisode != null &&
        ep.season === ctx.activeSeason &&
        ep.episode === ctx.activeEpisode),
  );
  if (currentIndex < 0) {
    return null;
  }
  return currentIndex + 1 < ordered.length ? ordered[currentIndex + 1]! : null;
}

export function pickBestStremioAddonStream(
  streams: StremioAddonStream[],
  preferredBingeGroup?: string | null,
): StremioAddonStream | null {
  if (streams.length === 0) {
    return null;
  }
  if (preferredBingeGroup) {
    const exactGroup = streams.find(
      (s) => s.bingeGroup && s.bingeGroup === preferredBingeGroup,
    );
    if (exactGroup) {
      return exactGroup;
    }
  }
  const directHttp = streams.find((s) => Boolean(s.url && s.url.trim()));
  if (directHttp) {
    return directHttp;
  }
  return streams.find((s) => Boolean(s.infoHash && s.infoHash.trim())) ?? streams[0] ?? null;
}

export function createDemoStremioContext(): StremioSeriesContext {
  return {
    imdbId: 'tt12590266',
    seriesTitle: 'Cyberpunk: Edgerunners',
    activeInfoHash: 'demo-info-hash-edgerunners',
    activeFileIndex: 0,
    activeSeason: 1,
    activeEpisode: 1,
    seasons: [1],
    addonStreamsAvailable: true,
    episodes: [
      {
        id: 'tt12590266:1:1',
        season: 1,
        episode: 1,
        title: 'Let You Down',
        thumbnail: null,
        released: '2022-09-13',
        localFileIndex: 0,
        isCurrent: true,
        watched: false,
      },
      {
        id: 'tt12590266:1:2',
        season: 1,
        episode: 2,
        title: 'Like A Boy',
        thumbnail: null,
        released: '2022-09-13',
        localFileIndex: 1,
        isCurrent: false,
        watched: false,
      },
      {
        id: 'tt12590266:1:3',
        season: 1,
        episode: 3,
        title: 'Smooth Criminal',
        thumbnail: null,
        released: '2022-09-13',
        localFileIndex: 2,
        isCurrent: false,
        watched: false,
      },
      {
        id: 'tt12590266:1:4',
        season: 1,
        episode: 4,
        title: 'Lucky You',
        thumbnail: null,
        released: '2022-09-13',
        localFileIndex: null,
        isCurrent: false,
        watched: false,
      },
    ],
  };
}

export function computeEffectiveSpeed(state: PlaybackState, holdMultiplier: number): number {
  if (state.holdBoostActive) {
    return clamp(roundTo(state.modifiers.speed * holdMultiplier, 2), SPEED_MIN, SPEED_MAX);
  }
  if (state.silenceActive && state.modifiers.silenceSkip.enabled) {
    return clamp(roundTo(state.modifiers.silenceSkip.skipSpeed, 2), SPEED_MIN, 16);
  }
  return clamp(roundTo(state.modifiers.speed, 2), SPEED_MIN, SPEED_MAX);
}

export class FloatPlayDesktopBridge {
  private snapshot: DesktopBridgeSnapshot;
  private listeners = new Set<(snap: DesktopBridgeSnapshot) => void>();
  private ws: WebSocket | null = null;
  private wsReconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private demoTimer: ReturnType<typeof setInterval> | null = null;
  private broadcast: BroadcastChannel | null = null;
  private unlistenTauri: Array<() => void> = [];
  private disposed = false;
  private started = false;
  private gamesLoadedFromTauri = false;
  private gameRefreshInFlight: Promise<GameProcessInfo[]> | null = null;
  private preMuteVolume = 100;
  private skippedSegmentIds = new Set<string>();
  private readonly options: Omit<Required<BridgeOptions>, 'tauriApi'> & {
    tauriApi?: TauriApiAdapter;
  };

  constructor(options: BridgeOptions = {}) {
    const tauriActive = Boolean(options.tauriApi) || isTauriRuntime();
    this.options = {
      enableWebSocket: options.enableWebSocket ?? !tauriActive,
      enableBroadcastSync: options.enableBroadcastSync ?? (typeof BroadcastChannel !== 'undefined'),
      seedDemoMedia: options.seedDemoMedia ?? true,
      wsUrl: options.wsUrl ?? FLOATPLAY_RPC_WS_URL,
      tauriApi: options.tauriApi,
    };

    const initialState = this.options.seedDemoMedia
      ? createDemoPlaybackState()
      : createInitialPlaybackState();

    this.snapshot = {
      mode: tauriActive ? 'tauri' : 'demo',
      wsConnected: false,
      state: initialState,
      bookmarks: this.options.seedDemoMedia ? createDemoBookmarks() : [],
      games: tauriActive ? [] : createDemoGames(),
      alwaysOnTop: true,
      inspectorOpen: false,
      inspectorTab: 'speed',
      holdBoostMultiplier: DEFAULT_HOLD_BOOST_MULTIPLIER,
      skipPrefs: {
        sponsorBlockEnabled: true,
        aniSkipEnabled: true,
        chapterAutoSkipEnabled: false,
        autoSkipEnabled: false,
        autoSkipCategories: ['sponsor', 'op', 'intro'],
      },
      bufferPreset: 'balanced',
      authPrompt: null,
      undoSkipToast: null,
      openSubtitlesResults: [],
      openSubtitlesLoading: false,
      trakt: { connected: false, pendingCode: null },
      stremioAuth: {
        connected: false,
        email: null,
        syncProgressEnabled: true,
        statusMessage: null,
        customAddons: [],
      },
      stremioContext: this.options.seedDemoMedia && !tauriActive
        ? createDemoStremioContext()
        : null,
      contextProfiles: [],
      keybinds: { ...DEFAULT_KEYBINDS },
      platformCapabilities: createDefaultPlatformCapabilities(),
    };
  }

  private isTauriActive(): boolean {
    return Boolean(this.options.tauriApi) || isTauriRuntime();
  }

  getSnapshot(): DesktopBridgeSnapshot {
    return this.snapshot;
  }

  subscribe(listener: (snap: DesktopBridgeSnapshot) => void): () => void {
    this.listeners.add(listener);
    listener(this.snapshot);
    return () => {
      this.listeners.delete(listener);
    };
  }

  async start(): Promise<void> {
    if (this.started || this.disposed) {
      return;
    }
    this.started = true;

    if (this.options.enableBroadcastSync && typeof BroadcastChannel !== 'undefined') {
      try {
        this.broadcast = new BroadcastChannel('floatplay-desktop-sync');
        this.broadcast.onmessage = (event) => {
          const msg = event.data as { type?: string; snapshot?: DesktopBridgeSnapshot } | undefined;
          if (msg?.type === 'sync' && msg.snapshot) {
            this.snapshot = {
              ...this.snapshot,
              state: msg.snapshot.state,
              bookmarks: msg.snapshot.bookmarks,
              games: msg.snapshot.games,
              alwaysOnTop: msg.snapshot.alwaysOnTop,
              inspectorOpen: msg.snapshot.inspectorOpen,
              inspectorTab: msg.snapshot.inspectorTab,
              holdBoostMultiplier:
                msg.snapshot.holdBoostMultiplier ?? this.snapshot.holdBoostMultiplier,
              skipPrefs: msg.snapshot.skipPrefs
                ? {
                    ...this.snapshot.skipPrefs,
                    ...msg.snapshot.skipPrefs,
                    autoSkipEnabled: Boolean(msg.snapshot.skipPrefs.autoSkipEnabled),
                  }
                : this.snapshot.skipPrefs,
              bufferPreset: msg.snapshot.bufferPreset ?? this.snapshot.bufferPreset,
              trakt: msg.snapshot.trakt,
              stremioAuth: msg.snapshot.stremioAuth,
              stremioContext: msg.snapshot.stremioContext,
            };
            this.emit(false);
          }
        };
      } catch {
        this.broadcast = null;
      }
    }

    if (this.isTauriActive()) {
      await this.initTauri();
      return;
    }

    if (this.options.enableWebSocket && typeof WebSocket !== 'undefined') {
      this.connectWebSocket();
    }

    if (typeof window !== 'undefined') {
      this.startDemoTick();
    }
  }

  dispose(): void {
    this.disposed = true;
    if (this.wsReconnectTimer) {
      clearTimeout(this.wsReconnectTimer);
      this.wsReconnectTimer = null;
    }
    if (this.demoTimer) {
      clearInterval(this.demoTimer);
      this.demoTimer = null;
    }
    if (this.ws) {
      try {
        this.ws.close();
      } catch {
        // ignore close errors
      }
      this.ws = null;
    }
    if (this.broadcast) {
      this.broadcast.close();
      this.broadcast = null;
    }
    for (const unlisten of this.unlistenTauri) {
      try {
        unlisten();
      } catch {
        // ignore
      }
    }
    this.unlistenTauri = [];
  }

  private emit(broadcast = true): void {
    for (const listener of this.listeners) {
      listener(this.snapshot);
    }
    if (broadcast && this.broadcast && !this.isTauriActive()) {
      try {
        this.broadcast.postMessage({ type: 'sync', snapshot: this.snapshot });
      } catch {
        // ignore serialization errors
      }
    }
  }

  private updateSnapshot(
    updater: (prev: DesktopBridgeSnapshot) => DesktopBridgeSnapshot,
    broadcast = true,
  ): void {
    this.snapshot = updater(this.snapshot);
    this.emit(broadcast);
  }

  private async invokeTauri<T>(command: string, args?: Record<string, unknown>): Promise<T | null> {
    if (!this.isTauriActive()) {
      return null;
    }
    try {
      if (this.options.tauriApi) {
        return await this.options.tauriApi.invoke<T>(command, args);
      }
      const { invoke } = await import('@tauri-apps/api/core');
      return await invoke<T>(command, args);
    } catch {
      return null;
    }
  }

  private async invokeTauriStrict<T>(command: string, args?: Record<string, unknown>): Promise<T> {
    if (this.options.tauriApi) {
      return await this.options.tauriApi.invoke<T>(command, args);
    }
    const { invoke } = await import('@tauri-apps/api/core');
    return await invoke<T>(command, args);
  }

  private async initTauri(): Promise<void> {
    try {
      const listen = this.options.tauriApi
        ? this.options.tauriApi.listen
        : (await import('@tauri-apps/api/event')).listen;

      const [
        unlisteners,
        initial,
        userPrefs,
        bookmarks,
        savedKeybinds,
        platformCaps,
        stremioAuth,
        stremioContext,
      ] = await Promise.all([
        Promise.all([
          listen<PlaybackState>('floatplay://state', (ev) => {
            this.updateSnapshot((prev) => ({
              ...prev,
              mode: 'tauri',
              state: ev.payload,
            }), false);
          }),
          listen<{ timePosSec: number; durationSec?: number; bufferedSec?: number }>(
            'floatplay://time-pos',
            (ev) => {
              this.updateSnapshot((prev) => ({
                ...prev,
                state: {
                  ...prev.state,
                  timePosSec: ev.payload.timePosSec,
                  durationSec: ev.payload.durationSec ?? prev.state.durationSec,
                  bufferedSec:
                    ev.payload.bufferedSec !== undefined
                      ? ev.payload.bufferedSec
                      : prev.state.bufferedSec,
                },
              }), false);
            },
          ),
          listen<UserPreferencesDto>('floatplay://prefs-changed', (ev) => {
            this.updateSnapshot((prev) => {
              const nextHold = clamp(roundTo(ev.payload.holdBoostMultiplier, 2), 1.1, 8.0);
              const nextSkipPrefs: SkipPreferences = {
                ...prev.skipPrefs,
                ...ev.payload.skipPrefs,
                autoSkipEnabled: Boolean(ev.payload.skipPrefs?.autoSkipEnabled),
              };
              const nextState = { ...prev.state };
              if (nextState.holdBoostActive) {
                nextState.effectiveSpeed = computeEffectiveSpeed(nextState, nextHold);
              }
              return {
                ...prev,
                alwaysOnTop: ev.payload.alwaysOnTop,
                holdBoostMultiplier: nextHold,
                skipPrefs: nextSkipPrefs,
                bufferPreset: ev.payload.bufferPreset ?? prev.bufferPreset,
                state: nextState,
              };
            }, false);
          }),
          listen<RpcAuthPrompt>('floatplay://auth-required', (ev) => {
            this.updateSnapshot((prev) => ({
              ...prev,
              authPrompt: ev.payload,
            }), false);
          }),
          listen<SkipUndoToast>('floatplay://skip-toast', (ev) => {
            this.updateSnapshot((prev) => ({
              ...prev,
              undoSkipToast: ev.payload,
            }), false);
          }),
          listen<{ open: boolean; tab?: InspectorTabId }>(
            'floatplay://inspector-changed',
            (ev) => {
              this.updateSnapshot((prev) => ({
                ...prev,
                inspectorOpen: ev.payload.open,
                inspectorTab: ev.payload.tab ?? prev.inspectorTab,
              }), false);
              if (ev.payload.open && ev.payload.tab === 'sync') {
                void this.ensureGameProcessesLoaded();
              }
            },
          ),
          listen<Bookmark[]>('floatplay://bookmarks-changed', (ev) => {
            this.updateSnapshot((prev) => ({
              ...prev,
              bookmarks: ev.payload,
            }), false);
          }),
          listen<Record<string, string>>('floatplay://keybinds-changed', (ev) => {
            this.updateSnapshot((prev) => ({
              ...prev,
              keybinds: mergeKeybinds(ev.payload),
            }), false);
          }),
          listen<StremioSeriesContext | null>('floatplay://stremio-context', (ev) => {
            this.updateSnapshot((prev) => ({
              ...prev,
              stremioContext: ev.payload,
            }), false);
          }),
        ]),
        this.invokeTauri<PlaybackState>('get_playback_state'),
        this.invokeTauri<UserPreferencesDto>('get_user_preferences'),
        this.invokeTauri<Bookmark[]>('get_bookmarks'),
        this.invokeTauri<Record<string, string>>('get_keybinds'),
        this.invokeTauri<PlatformCapabilities>('get_platform_capabilities'),
        this.invokeTauri<StremioAuthState>('get_stremio_auth_state'),
        this.invokeTauri<StremioSeriesContext | null>('get_stremio_series_context'),
      ]);

      if (this.disposed) {
        for (const unlisten of unlisteners) {
          try {
            unlisten();
          } catch {
            // ignore
          }
        }
        return;
      }

      this.unlistenTauri.push(...unlisteners);

      if (
        initial ||
        userPrefs ||
        bookmarks ||
        savedKeybinds ||
        platformCaps ||
        stremioAuth ||
        stremioContext !== null
      ) {
        this.updateSnapshot(
          (prev) => {
            const nextState = initial ? { ...initial } : { ...prev.state };
            const nextHold =
              userPrefs?.holdBoostMultiplier !== undefined
                ? clamp(roundTo(userPrefs.holdBoostMultiplier, 2), 1.1, 8.0)
                : prev.holdBoostMultiplier;
            if (userPrefs?.holdBoostMultiplier !== undefined && nextState.holdBoostActive) {
              nextState.effectiveSpeed = computeEffectiveSpeed(nextState, nextHold);
            }
            const nextSkipPrefs: SkipPreferences = userPrefs?.skipPrefs
              ? {
                  ...prev.skipPrefs,
                  ...userPrefs.skipPrefs,
                  autoSkipEnabled: Boolean(userPrefs.skipPrefs.autoSkipEnabled),
                }
              : prev.skipPrefs;
            return {
              ...prev,
              mode: 'tauri',
              state: nextState,
              alwaysOnTop: userPrefs?.alwaysOnTop ?? prev.alwaysOnTop,
              holdBoostMultiplier: nextHold,
              skipPrefs: nextSkipPrefs,
              bufferPreset: userPrefs?.bufferPreset ?? prev.bufferPreset,
              bookmarks: bookmarks ?? prev.bookmarks,
              keybinds: savedKeybinds ? mergeKeybinds(savedKeybinds) : prev.keybinds,
              platformCapabilities: platformCaps ?? prev.platformCapabilities,
              stremioAuth: stremioAuth ?? prev.stremioAuth,
              stremioContext: stremioContext !== null ? stremioContext : prev.stremioContext,
            };
          },
          false,
        );
      }
    } catch {
      // If Tauri APIs fail, keep existing snapshot gracefully.
    }
  }

  private connectWebSocket(): void {
    if (this.disposed || typeof WebSocket === 'undefined') {
      return;
    }

    try {
      const ws = new WebSocket(this.options.wsUrl);
      this.ws = ws;

      ws.onopen = () => {
        if (this.disposed) return;
        this.updateSnapshot((prev) => ({
          ...prev,
          mode: 'ws',
          wsConnected: true,
        }), false);
        this.sendWs({
          type: 'hello',
          clientName: 'floatplay-desktop-ui',
          clientVersion: '0.1.0',
        });
        this.sendWs({ type: 'getState' });
      };

      ws.onmessage = (msgEvent) => {
        try {
          const parsed = JSON.parse(String(msgEvent.data)) as unknown;
          const validated = validateRpcEvent(parsed);
          if (validated.ok) {
            this.handleRpcEvent(validated.value);
          }
        } catch {
          // ignore malformed messages
        }
      };

      ws.onclose = () => {
        if (this.disposed) return;
        this.ws = null;
        this.updateSnapshot((prev) => ({
          ...prev,
          mode: isTauriRuntime() ? 'tauri' : 'demo',
          wsConnected: false,
        }), false);
        this.wsReconnectTimer = setTimeout(() => this.connectWebSocket(), 3500);
      };

      ws.onerror = () => {
        // onclose handles reconnect gracefully
      };
    } catch {
      this.ws = null;
    }
  }

  private sendWs(req: RpcRequest): boolean {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
      return false;
    }
    try {
      this.ws.send(JSON.stringify(req));
      return true;
    } catch {
      return false;
    }
  }

  private handleRpcEvent(event: RpcEvent): void {
    switch (event.type) {
      case 'state':
        this.updateSnapshot((prev) => ({ ...prev, state: event.state }), false);
        break;
      case 'timePos':
        this.updateSnapshot((prev) => ({
          ...prev,
          state: {
            ...prev.state,
            timePosSec: event.timePosSec,
            durationSec: event.durationSec ?? prev.state.durationSec,
            bufferedSec:
              event.bufferedSec !== undefined
                ? event.bufferedSec
                : prev.state.bufferedSec,
          },
        }), false);
        break;
      case 'paused':
        this.updateSnapshot((prev) => ({
          ...prev,
          state: { ...prev.state, paused: event.paused },
        }), false);
        break;
      case 'speed':
        this.updateSnapshot((prev) => ({
          ...prev,
          state: {
            ...prev.state,
            modifiers: { ...prev.state.modifiers, speed: event.speed },
            effectiveSpeed: event.effectiveSpeed,
            silenceActive: event.silenceActive ?? prev.state.silenceActive,
            holdBoostActive: event.holdBoostActive ?? prev.state.holdBoostActive,
          },
        }), false);
        break;
      case 'tracksChanged':
        this.updateSnapshot((prev) => ({
          ...prev,
          state: { ...prev.state, tracks: event.tracks },
        }), false);
        break;
      case 'skipSegments':
        this.updateSnapshot((prev) => ({
          ...prev,
          state: { ...prev.state, skipSegments: event.segments },
        }), false);
        break;
      case 'windowModeChanged':
        this.updateSnapshot((prev) => ({
          ...prev,
          state: { ...prev.state, windowMode: event.mode },
        }), false);
        break;
      case 'authRequired':
        this.updateSnapshot((prev) => ({
          ...prev,
          authPrompt: { origin: event.origin, message: event.message },
        }), false);
        break;
      case 'authResult':
        if (this.snapshot.authPrompt?.origin === event.origin) {
          this.updateSnapshot((prev) => ({ ...prev, authPrompt: null }), false);
        }
        break;
      case 'closed':
        this.updateSnapshot((prev) => ({
          ...prev,
          state: { ...prev.state, idle: true, paused: true, timePosSec: event.lastTimePosSec },
        }), false);
        break;
      default:
        break;
    }
  }

  private startDemoTick(): void {
    if (this.demoTimer) return;
    this.demoTimer = setInterval(() => {
      if (this.snapshot.mode !== 'demo') return;
      const nowMs = Date.now();
      const toastExpired =
        this.snapshot.undoSkipToast !== null &&
        nowMs >= this.snapshot.undoSkipToast.expiresAtMs;

      if (toastExpired) {
        this.updateSnapshot((prev) => ({ ...prev, undoSkipToast: null }), false);
      }

      const st = this.snapshot.state;
      if (st.loading) {
        this.updateSnapshot(
          (prev) => ({
            ...prev,
            state: {
              ...prev.state,
              loading: false,
              buffering: false,
              bufferingPercent: undefined,
            },
          }),
          false,
        );
        return;
      }
      if (st.idle || st.paused || st.durationSec <= 0) {
        return;
      }

      const stepSec = 0.25 * st.effectiveSpeed;
      let nextTime = st.timePosSec + stepSec;

      // Enforce A-B loop in demo playback
      if (
        st.abLoop.enabled &&
        st.abLoop.aSec !== null &&
        st.abLoop.bSec !== null &&
        st.abLoop.bSec > st.abLoop.aSec &&
        nextTime >= st.abLoop.bSec
      ) {
        nextTime = st.abLoop.aSec;
      } else if (nextTime >= st.durationSec) {
        nextTime = st.durationSec;
      }

      // Check auto-skip segments in demo mode (strictly opt-in via autoSkipEnabled)
      let skipToast: SkipUndoToast | null = null;
      if (this.snapshot.skipPrefs.autoSkipEnabled) {
        for (const seg of st.skipSegments) {
          if (this.skippedSegmentIds.has(seg.id)) continue;
          const sourceAllowed =
            (seg.source === 'sponsorblock' && this.snapshot.skipPrefs.sponsorBlockEnabled) ||
            (seg.source === 'aniskip' && this.snapshot.skipPrefs.aniSkipEnabled) ||
            (seg.source === 'chapter' && this.snapshot.skipPrefs.chapterAutoSkipEnabled);
          const categoryAllowed =
            seg.autoSkip === true ||
            (seg.autoSkip !== false &&
              this.snapshot.skipPrefs.autoSkipCategories.includes(seg.category));
          if (
            sourceAllowed &&
            categoryAllowed &&
            nextTime >= seg.startSec &&
            nextTime < seg.endSec - 0.5
          ) {
            this.skippedSegmentIds.add(seg.id);
            skipToast = {
              segment: seg,
              fromSec: nextTime,
              toSec: seg.endSec,
              expiresAtMs: nowMs + UNDO_TOAST_DURATION_MS,
            };
            nextTime = seg.endSec;
            break;
          }
        }
      }

      this.updateSnapshot(
        (prev) => ({
          ...prev,
          undoSkipToast: skipToast ?? prev.undoSkipToast,
          state: {
            ...prev.state,
            timePosSec: roundTo(nextTime, 2),
            bufferedSec: prev.state.isLive
              ? prev.state.bufferedSec
              : Math.min(
                  prev.state.durationSec,
                  Math.max(prev.state.bufferedSec ?? 0, nextTime + 60),
                ),
            eofReached: nextTime >= prev.state.durationSec,
            paused: nextTime >= prev.state.durationSec ? true : prev.state.paused,
          },
        }),
        false,
      );
    }, 250);
  }

  // -------------------------------------------------------------------------
  // Public Control Actions
  // -------------------------------------------------------------------------

  async openMedia(payload: OpenMediaPayload, resolveWithYtdlp = false): Promise<void> {
    this.skippedSegmentIds.clear();
    const tauriActive = this.isTauriActive();
    this.updateSnapshot((prev) => ({
      ...prev,
      undoSkipToast: null,
      state: {
        ...prev.state,
        idle: false,
        loading: true,
        buffering: true,
        bufferingPercent: undefined,
        bufferedSec: 0,
        isLive: Boolean(payload.isLive),
        media: payload,
        playbackBackend: payload.playbackBackend ?? 'mpv',
        timePosSec: payload.isLive ? 0 : (payload.startTimeSec ?? 0),
        durationSec:
          tauriActive || payload.isLive
            ? 0
            : prev.state.durationSec > 0
              ? prev.state.durationSec
              : 1200,
        paused: false,
        eofReached: false,
        error: null,
      },
    }));

    if (tauriActive) {
      const next = await this.invokeTauri<PlaybackState>('open_media', {
        payload,
        resolveWithYtdlp,
      });
      if (next) {
        this.updateSnapshot((prev) => ({ ...prev, state: next }));
      }
      return;
    }

    this.sendWs({ type: 'openMedia', payload, resolveWithYtdlp });
  }

  async closeMedia(): Promise<void> {
    if (this.isTauriActive()) {
      await this.invokeTauri('close_media');
    } else {
      this.sendWs({ type: 'closeMedia' });
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      undoSkipToast: null,
      state: {
        ...prev.state,
        idle: true,
        loading: false,
        buffering: false,
        bufferingPercent: undefined,
        isLive: false,
        bufferedSec: 0,
        paused: true,
        timePosSec: 0,
      },
    }));
  }

  async setPaused(paused: boolean): Promise<void> {
    if (isTauriRuntime()) {
      await this.invokeTauri('set_paused', { paused });
    } else {
      this.sendWs({ type: 'setPaused', paused });
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      state: { ...prev.state, paused },
    }));
  }

  async togglePause(): Promise<void> {
    const nextPaused = !this.snapshot.state.paused;
    if (isTauriRuntime()) {
      await this.invokeTauri('toggle_pause');
    } else {
      this.sendWs({ type: 'togglePause' });
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      state: { ...prev.state, paused: nextPaused },
    }));
  }

  async seek(timeSec: number, relative = false): Promise<void> {
    const dur = this.snapshot.state.durationSec;
    const rawTarget = relative ? this.snapshot.state.timePosSec + timeSec : timeSec;
    const clamped =
      dur > 0 ? clamp(rawTarget, 0, dur) : Math.max(0, rawTarget);

    if (isTauriRuntime()) {
      await this.invokeTauri('seek_media', { timeSec, relative });
    } else {
      this.sendWs({ type: 'seek', timeSec, relative });
    }

    this.updateSnapshot((prev) => ({
      ...prev,
      state: {
        ...prev.state,
        timePosSec: roundTo(clamped, 2),
        eofReached: false,
      },
    }));
  }

  async frameStep(direction: 'forward' | 'backward'): Promise<void> {
    if (isTauriRuntime()) {
      await this.invokeTauri('frame_step', { direction });
    } else {
      this.sendWs({ type: 'frameStep', direction });
    }
    const delta = direction === 'forward' ? 1 / 24 : -1 / 24;
    this.updateSnapshot((prev) => ({
      ...prev,
      state: {
        ...prev.state,
        paused: true,
        timePosSec: Math.max(0, roundTo(prev.state.timePosSec + delta, 3)),
      },
    }));
  }

  async setModifiers(patch: PartialVideoModifiers): Promise<void> {
    const merged = clampVideoModifiers(
      mergeVideoModifiers(this.snapshot.state.modifiers, patch),
    );
    if (isTauriRuntime()) {
      await this.invokeTauri('set_modifiers', { modifiers: patch });
    } else {
      this.sendWs({ type: 'setModifiers', modifiers: patch });
    }
    this.updateSnapshot((prev) => {
      const nextState: PlaybackState = {
        ...prev.state,
        modifiers: merged,
        silenceActive: merged.silenceSkip.enabled ? prev.state.silenceActive : false,
      };
      nextState.effectiveSpeed = computeEffectiveSpeed(
        nextState,
        prev.holdBoostMultiplier,
      );
      return { ...prev, state: nextState };
    });
  }

  async resetModifiers(): Promise<void> {
    const defaults = createDefaultVideoModifiers();
    if (isTauriRuntime()) {
      await this.invokeTauri('reset_modifiers');
    } else {
      this.sendWs({ type: 'resetModifiers' });
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      state: {
        ...prev.state,
        modifiers: defaults,
        silenceActive: false,
        holdBoostActive: false,
        effectiveSpeed: defaults.speed,
      },
    }));
  }

  async setZoomFocal(
    newZoom: number,
    normX: number,
    normY: number,
  ): Promise<{ zoom: number; panX: number; panY: number }> {
    const mods = this.snapshot.state.modifiers;
    const next = computeCursorFocalZoomPan(
      mods.zoom,
      mods.panX,
      mods.panY,
      newZoom,
      normX,
      normY,
    );
    await this.setModifiers(next);
    return next;
  }

  async setHoldBoost(
    active: boolean,
    multiplier = this.snapshot.holdBoostMultiplier,
  ): Promise<void> {
    const safeMultiplier = clamp(multiplier, 1.1, 8.0);
    if (isTauriRuntime()) {
      await this.invokeTauri('set_hold_boost', {
        active,
        multiplier: safeMultiplier,
      });
    } else if (active) {
      const targetSpeed = clamp(
        roundTo(this.snapshot.state.modifiers.speed * safeMultiplier, 2),
        SPEED_MIN,
        SPEED_MAX,
      );
      this.sendWs({ type: 'setModifiers', modifiers: { speed: targetSpeed } });
    } else {
      this.sendWs({
        type: 'setModifiers',
        modifiers: { speed: this.snapshot.state.modifiers.speed },
      });
    }

    this.updateSnapshot((prev) => {
      const nextState: PlaybackState = {
        ...prev.state,
        holdBoostActive: active,
      };
      nextState.effectiveSpeed = computeEffectiveSpeed(nextState, safeMultiplier);
      return {
        ...prev,
        holdBoostMultiplier: safeMultiplier,
        state: nextState,
      };
    });
  }

  async setHoldBoostMultiplier(multiplier: number): Promise<void> {
    const safeMultiplier = clamp(roundTo(multiplier, 2), 1.1, 8.0);
    this.updateSnapshot((prev) => {
      const nextState = { ...prev.state };
      nextState.effectiveSpeed = computeEffectiveSpeed(nextState, safeMultiplier);
      return {
        ...prev,
        holdBoostMultiplier: safeMultiplier,
        state: nextState,
      };
    });
    if (this.isTauriActive()) {
      await this.invokeTauri('set_hold_boost_multiplier', {
        multiplier: safeMultiplier,
      });
    }
  }

  async setBufferPreset(preset: BufferPreset): Promise<void> {
    this.updateSnapshot((prev) => ({ ...prev, bufferPreset: preset }));
    if (this.isTauriActive()) {
      await this.invokeTauri('set_buffer_preset', { preset });
    }
  }

  setSilenceSimulatedActive(active: boolean): void {
    this.updateSnapshot((prev) => {
      const nextState = {
        ...prev.state,
        silenceActive: active && prev.state.modifiers.silenceSkip.enabled,
      };
      nextState.effectiveSpeed = computeEffectiveSpeed(
        nextState,
        prev.holdBoostMultiplier,
      );
      return { ...prev, state: nextState };
    });
  }

  async autoBlackBarCrop(): Promise<void> {
    if (isTauriRuntime()) {
      const detected = await this.invokeTauri<PlaybackState>('auto_blackbar_crop');
      if (detected) {
        this.updateSnapshot((prev) => ({ ...prev, state: detected }));
        return;
      }
    }
    await this.setModifiers({
      crop: { w: 1920, h: 804, x: 0, y: 138 },
    });
  }

  async setWindowMode(mode: WindowMode): Promise<void> {
    if (isTauriRuntime()) {
      await this.invokeTauri('set_window_mode', { mode });
    } else {
      this.sendWs({ type: 'setWindowMode', mode });
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      state: { ...prev.state, windowMode: mode },
    }));
  }

  async setOpacity(opacity: number): Promise<void> {
    const clamped = clamp(roundTo(opacity, 2), OPACITY_MIN, OPACITY_MAX);
    if (isTauriRuntime()) {
      await this.invokeTauri('set_opacity', { opacity: clamped });
    } else {
      this.sendWs({ type: 'setOpacity', opacity: clamped });
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      state: { ...prev.state, opacity: clamped },
    }));
  }

  async setAlwaysOnTop(alwaysOnTop: boolean): Promise<void> {
    if (this.isTauriActive()) {
      await this.invokeTauri('set_always_on_top', { alwaysOnTop });
      if (isTauriRuntime()) {
        try {
          const { getCurrentWindow } = await import('@tauri-apps/api/window');
          await getCurrentWindow().setAlwaysOnTop(alwaysOnTop);
        } catch {
          // ignore if handled by Rust command
        }
      }
    }
    this.updateSnapshot((prev) => ({ ...prev, alwaysOnTop }));
  }

  async closeOverlayWindow(): Promise<void> {
    if (this.isTauriActive()) {
      if (isTauriRuntime()) {
        try {
          const { getCurrentWindow } = await import('@tauri-apps/api/window');
          await getCurrentWindow().close();
          return;
        } catch {
          // fallback to closeMedia
        }
      }
    }
    await this.closeMedia();
  }

  async toggleInspector(open?: boolean, tab?: InspectorTabId): Promise<void> {
    const targetOpen = open ?? !this.snapshot.inspectorOpen;
    const targetTab = tab ?? this.snapshot.inspectorTab;
    if (this.isTauriActive()) {
      await this.invokeTauri('toggle_inspector', {
        open: targetOpen,
        tab: targetTab,
      });
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      inspectorOpen: targetOpen,
      inspectorTab: targetTab,
    }));
    if (targetOpen && targetTab === 'sync') {
      void this.ensureGameProcessesLoaded();
    }
  }

  setInspectorTab(tab: InspectorTabId): void {
    this.updateSnapshot((prev) => ({ ...prev, inspectorTab: tab }));
    if (tab === 'sync') {
      void this.ensureGameProcessesLoaded();
    }
  }

  async selectTrack(trackType: TrackType, trackId: number | null): Promise<void> {
    if (isTauriRuntime()) {
      await this.invokeTauri('select_track', { trackType, trackId });
    } else {
      this.sendWs({ type: 'selectTrack', trackType, trackId });
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      state: {
        ...prev.state,
        tracks: prev.state.tracks.map((tr) =>
          tr.type === trackType ? { ...tr, selected: trackId !== null && tr.id === trackId } : tr,
        ),
      },
    }));
  }

  async addSubtitle(subtitle: SubtitleInput): Promise<void> {
    if (isTauriRuntime()) {
      await this.invokeTauri('add_subtitle', { subtitle });
    } else {
      this.sendWs({ type: 'addSubtitle', subtitle });
    }
    this.updateSnapshot((prev) => {
      const nextId =
        prev.state.tracks.reduce((max, t) => Math.max(max, t.id), 0) + 1;
      const updatedTracks = prev.state.tracks.map((t) =>
        t.type === 'sub' ? { ...t, selected: false } : t,
      );
      updatedTracks.push({
        id: nextId,
        type: 'sub',
        title: subtitle.label,
        lang: subtitle.lang,
        external: true,
        selected: true,
      });
      return {
        ...prev,
        state: {
          ...prev.state,
          tracks: updatedTracks,
        },
      };
    });
  }

  async setAbLoopPoint(
    point: 'a' | 'b' | 'toggle' | 'clear',
    timeSec = this.snapshot.state.timePosSec,
  ): Promise<AbLoopState> {
    const prevLoop = this.snapshot.state.abLoop;
    let nextLoop: AbLoopState;
    if (point === 'clear') {
      nextLoop = { aSec: null, bSec: null, enabled: false };
    } else if (point === 'toggle') {
      const canEnable =
        prevLoop.aSec !== null &&
        prevLoop.bSec !== null &&
        prevLoop.bSec > prevLoop.aSec;
      nextLoop = { ...prevLoop, enabled: canEnable ? !prevLoop.enabled : false };
    } else if (point === 'a') {
      const aSec = roundTo(Math.max(0, timeSec), 2);
      const validPair = prevLoop.bSec !== null && prevLoop.bSec > aSec;
      nextLoop = {
        aSec,
        bSec: prevLoop.bSec,
        enabled: validPair,
      };
    } else {
      const bSec = roundTo(Math.max(0, timeSec), 2);
      const validPair = prevLoop.aSec !== null && bSec > prevLoop.aSec;
      nextLoop = {
        aSec: prevLoop.aSec,
        bSec,
        enabled: validPair,
      };
    }

    if (isTauriRuntime()) {
      const res = await this.invokeTauri<AbLoopState>('set_ab_loop', {
        point,
        timeSec,
      });
      if (res) nextLoop = res;
    }

    this.updateSnapshot((prev) => ({
      ...prev,
      state: { ...prev.state, abLoop: nextLoop },
    }));
    return nextLoop;
  }

  async addBookmark(
    label: string,
    timeSec = this.snapshot.state.timePosSec,
    note?: string,
  ): Promise<Bookmark> {
    const media = this.snapshot.state.media;
    const mediaKey = media?.imdbId
      ? `${media.imdbId}:${media.season ?? 0}:${media.episode ?? 0}`
      : media?.url ?? 'local';
    const created: Bookmark = {
      id: `bm-${Date.now()}-${Math.floor(Math.random() * 1000)}`,
      mediaKey,
      timeSec: roundTo(Math.max(0, timeSec), 2),
      label: label.trim() || `Marker ${Math.round(timeSec)}s`,
      ...(note ? { note } : {}),
      createdAt: new Date().toISOString(),
    };

    if (isTauriRuntime()) {
      const serverBm = await this.invokeTauri<Bookmark>('add_bookmark', {
        label: created.label,
        timeSec: created.timeSec,
        note,
      });
      if (serverBm) {
        this.updateSnapshot((prev) => ({
          ...prev,
          bookmarks: [...prev.bookmarks, serverBm],
        }));
        return serverBm;
      }
    }

    this.updateSnapshot((prev) => ({
      ...prev,
      bookmarks: [...prev.bookmarks, created],
    }));
    return created;
  }

  async removeBookmark(id: string): Promise<void> {
    if (isTauriRuntime()) {
      await this.invokeTauri('remove_bookmark', { id });
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      bookmarks: prev.bookmarks.filter((bm) => bm.id !== id),
    }));
  }

  async setSkipPreferences(patch: Partial<SkipPreferences>): Promise<void> {
    const nextPrefs: SkipPreferences = {
      ...this.snapshot.skipPrefs,
      ...patch,
    };
    this.updateSnapshot((prev) => ({ ...prev, skipPrefs: nextPrefs }));
    if (this.isTauriActive()) {
      await this.invokeTauri('set_skip_preferences', { prefs: nextPrefs });
    }
  }

  async setKeybinds(
    patch: Partial<Record<KeybindActionId, string>>,
  ): Promise<Record<KeybindActionId, string>> {
    const next = mergeKeybinds({ ...this.snapshot.keybinds, ...patch });
    if (this.isTauriActive()) {
      await this.invokeTauri<Record<string, string>>('set_keybinds', { keybinds: next });
    }
    this.updateSnapshot((prev) => ({ ...prev, keybinds: next }));
    return next;
  }

  async resetKeybinds(): Promise<Record<KeybindActionId, string>> {
    const next = { ...DEFAULT_KEYBINDS };
    if (this.isTauriActive()) {
      await this.invokeTauri<Record<string, string>>('set_keybinds', { keybinds: next });
    }
    this.updateSnapshot((prev) => ({ ...prev, keybinds: next }));
    return next;
  }

  async triggerSkipSegment(segment: SkipSegment): Promise<void> {
    const fromSec = this.snapshot.state.timePosSec;
    const toSec = segment.endSec;
    this.skippedSegmentIds.add(segment.id);
    if (isTauriRuntime()) {
      await this.invokeTauri('skip_segment', { segmentId: segment.id });
    }
    await this.seek(toSec, false);
    this.updateSnapshot((prev) => ({
      ...prev,
      undoSkipToast: {
        segment,
        fromSec,
        toSec,
        expiresAtMs: Date.now() + UNDO_TOAST_DURATION_MS,
      },
    }));
  }

  async undoLastSkip(): Promise<void> {
    const toast = this.snapshot.undoSkipToast;
    if (!toast) return;
    if (isTauriRuntime()) {
      await this.invokeTauri('undo_last_skip');
    }
    await this.seek(toast.fromSec, false);
    this.updateSnapshot((prev) => ({ ...prev, undoSkipToast: null }));
  }

  dismissUndoToast(): void {
    this.updateSnapshot((prev) => ({ ...prev, undoSkipToast: null }));
  }

  triggerAuthPrompt(origin: string, message?: string): void {
    this.updateSnapshot((prev) => ({
      ...prev,
      authPrompt: {
        origin,
        message: message ?? `Allow ${origin} to control FloatPlay playback?`,
      },
    }));
  }

  async respondAuthPrompt(origin: string, approved: boolean): Promise<void> {
    if (isTauriRuntime()) {
      await this.invokeTauri('respond_rpc_auth', { origin, approved });
    } else if (typeof fetch !== 'undefined') {
      try {
        await fetch(`${FLOATPLAY_RPC_HTTP_URL}/v1/auth/decision`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ origin, approved }),
          signal:
            typeof AbortSignal !== 'undefined' && typeof AbortSignal.timeout === 'function'
              ? AbortSignal.timeout(2000)
              : undefined,
        });
      } catch {
        // Demo mode works offline without local RPC server
      }
    }
    this.updateSnapshot((prev) => ({ ...prev, authPrompt: null }));
  }

  async toggleMute(): Promise<void> {
    const currentVol = this.snapshot.state.modifiers.audio.volume;
    if (currentVol > 0) {
      this.preMuteVolume = currentVol;
      await this.setModifiers({ audio: { volume: 0 } });
    } else {
      await this.setModifiers({
        audio: { volume: this.preMuteVolume > 0 ? this.preMuteVolume : 100 },
      });
    }
  }

  async searchOpenSubtitles(
    query?: string,
    lang = 'eng',
  ): Promise<OpenSubtitlesCandidate[]> {
    this.updateSnapshot((prev) => ({ ...prev, openSubtitlesLoading: true }));
    if (isTauriRuntime()) {
      const results = await this.invokeTauri<OpenSubtitlesCandidate[]>(
        'search_opensubtitles',
        { query, lang, imdbId: this.snapshot.state.media?.imdbId },
      );
      if (results) {
        this.updateSnapshot((prev) => ({
          ...prev,
          openSubtitlesLoading: false,
          openSubtitlesResults: results,
        }));
        return results;
      }
    }

    const mediaTitle =
      query?.trim() ||
      this.snapshot.state.media?.title ||
      'Active Media';
    const demoResults: OpenSubtitlesCandidate[] = [
      {
        id: 'os-hash-1',
        title: `${mediaTitle} (64KB Hash Match)`,
        lang,
        label: `${lang.toUpperCase()} · Verified Hash Match`,
        url: 'https://opensubtitles.example.org/subtitles/hash-match.srt',
        downloads: 18420,
        hashMatched: true,
      },
      {
        id: 'os-rel-2',
        title: `${mediaTitle} [WEB-DL 1080p]`,
        lang,
        label: `${lang.toUpperCase()} · WEB-DL Sync`,
        url: 'https://opensubtitles.example.org/subtitles/webdl-sync.srt',
        downloads: 6310,
        hashMatched: false,
      },
    ];
    this.updateSnapshot((prev) => ({
      ...prev,
      openSubtitlesLoading: false,
      openSubtitlesResults: demoResults,
    }));
    return demoResults;
  }

  async loadOpenSubtitleCandidate(candidate: OpenSubtitlesCandidate): Promise<void> {
    await this.addSubtitle({
      url: candidate.url,
      lang: candidate.lang,
      label: candidate.label,
      isDefault: true,
      source: 'opensubtitles',
    });
  }

  async startTraktDeviceAuth(): Promise<TraktDeviceCodeInfo> {
    if (isTauriRuntime()) {
      const info = await this.invokeTauri<TraktDeviceCodeInfo>(
        'start_trakt_device_auth',
      );
      if (info) {
        this.updateSnapshot((prev) => ({
          ...prev,
          trakt: {
            connected: false,
            pendingCode: info,
            statusMessage: 'Enter code at trakt.tv/activate',
          },
        }));
        return info;
      }
    }

    const demoCode: TraktDeviceCodeInfo = {
      deviceCode: 'demo-device-code',
      userCode: 'FLTP-4829',
      verificationUrl: 'https://trakt.tv/activate',
      expiresInSec: 600,
      intervalSec: 5,
    };
    this.updateSnapshot((prev) => ({
      ...prev,
      trakt: {
        connected: false,
        pendingCode: demoCode,
        statusMessage: 'Enter code at trakt.tv/activate',
      },
    }));
    return demoCode;
  }

  async pollTraktDeviceAuth(): Promise<TraktAuthState> {
    const code = this.snapshot.trakt.pendingCode?.deviceCode;
    if (!code) {
      return this.snapshot.trakt;
    }
    if (isTauriRuntime()) {
      const status = await this.invokeTauri<TraktAuthState>(
        'poll_trakt_device_auth',
        { deviceCode: code },
      );
      if (status) {
        this.updateSnapshot((prev) => ({ ...prev, trakt: status }));
        return status;
      }
    }
    const nextTrakt: TraktAuthState = {
      connected: true,
      username: 'FloatPlayUser',
      pendingCode: null,
      statusMessage: 'Scrobble & resume sync active',
    };
    this.updateSnapshot((prev) => ({ ...prev, trakt: nextTrakt }));
    return nextTrakt;
  }

  async disconnectTrakt(): Promise<void> {
    if (this.isTauriActive()) {
      await this.invokeTauri('disconnect_trakt');
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      trakt: { connected: false, pendingCode: null },
    }));
  }

  async getStremioAuthState(): Promise<StremioAuthState> {
    if (this.isTauriActive()) {
      const auth = await this.invokeTauri<StremioAuthState>('get_stremio_auth_state');
      if (auth) {
        this.updateSnapshot((prev) => ({ ...prev, stremioAuth: auth }));
        return auth;
      }
    }
    return this.snapshot.stremioAuth;
  }

  async loginStremio(email: string, password: string): Promise<StremioAuthState> {
    if (this.isTauriActive()) {
      const auth = await this.invokeTauriStrict<StremioAuthState>('login_stremio', {
        email,
        password,
      });
      this.updateSnapshot((prev) => ({ ...prev, stremioAuth: auth }));
      return auth;
    }

    const trimmedEmail = email.trim();
    if (!trimmedEmail || !password.trim()) {
      throw new Error('Email and password are required');
    }
    const nextAuth: StremioAuthState = {
      ...this.snapshot.stremioAuth,
      connected: true,
      email: trimmedEmail,
      syncProgressEnabled: true,
      statusMessage: 'Connected to Stremio Cloud',
    };
    this.updateSnapshot((prev) => ({ ...prev, stremioAuth: nextAuth }));
    return nextAuth;
  }

  async connectStremioAuthKey(authKey: string): Promise<StremioAuthState> {
    if (this.isTauriActive()) {
      const auth = await this.invokeTauriStrict<StremioAuthState>('connect_stremio_auth_key', {
        authKey,
      });
      this.updateSnapshot((prev) => ({ ...prev, stremioAuth: auth }));
      return auth;
    }

    const trimmed = authKey.trim();
    if (!trimmed) {
      throw new Error('Auth key is required');
    }
    const nextAuth: StremioAuthState = {
      ...this.snapshot.stremioAuth,
      connected: true,
      email: 'stremio-user@example.com',
      syncProgressEnabled: true,
      statusMessage: 'Connected via Auth Key',
    };
    this.updateSnapshot((prev) => ({ ...prev, stremioAuth: nextAuth }));
    return nextAuth;
  }

  async setStremioSyncEnabled(enabled: boolean): Promise<StremioAuthState> {
    if (this.isTauriActive()) {
      const auth = await this.invokeTauriStrict<StremioAuthState>('set_stremio_sync_enabled', {
        enabled,
      });
      this.updateSnapshot((prev) => ({ ...prev, stremioAuth: auth }));
      return auth;
    }

    const nextAuth: StremioAuthState = {
      ...this.snapshot.stremioAuth,
      syncProgressEnabled: enabled,
    };
    this.updateSnapshot((prev) => ({ ...prev, stremioAuth: nextAuth }));
    return nextAuth;
  }

  async disconnectStremio(): Promise<StremioAuthState> {
    if (this.isTauriActive()) {
      const auth = await this.invokeTauri<StremioAuthState>('disconnect_stremio');
      if (auth) {
        this.updateSnapshot((prev) => ({ ...prev, stremioAuth: auth }));
        return auth;
      }
    }

    const nextAuth: StremioAuthState = {
      ...this.snapshot.stremioAuth,
      connected: false,
      email: null,
      syncProgressEnabled: true,
      statusMessage: null,
    };
    this.updateSnapshot((prev) => ({ ...prev, stremioAuth: nextAuth }));
    return nextAuth;
  }

  async addStremioAddon(manifestUrl: string): Promise<StremioAuthState> {
    if (this.isTauriActive()) {
      const auth = await this.invokeTauriStrict<StremioAuthState>('add_stremio_addon', {
        manifestUrl,
      });
      this.updateSnapshot((prev) => ({
        ...prev,
        stremioAuth: auth,
        stremioContext: prev.stremioContext
          ? { ...prev.stremioContext, addonStreamsAvailable: true }
          : null,
      }));
      return auth;
    }

    const trimmed = manifestUrl.trim();
    if (!trimmed) {
      throw new Error('Addon manifest URL is required');
    }
    const existing = this.snapshot.stremioAuth.customAddons ?? [];
    const customAddons = existing.includes(trimmed) ? existing : [...existing, trimmed];
    const nextAuth: StremioAuthState = {
      ...this.snapshot.stremioAuth,
      customAddons,
      statusMessage: 'Added Stremio addon',
    };
    this.updateSnapshot((prev) => ({
      ...prev,
      stremioAuth: nextAuth,
      stremioContext: prev.stremioContext
        ? { ...prev.stremioContext, addonStreamsAvailable: true }
        : null,
    }));
    return nextAuth;
  }

  async removeStremioAddon(manifestUrl: string): Promise<StremioAuthState> {
    if (this.isTauriActive()) {
      const auth = await this.invokeTauriStrict<StremioAuthState>('remove_stremio_addon', {
        manifestUrl,
      });
      this.updateSnapshot((prev) => ({ ...prev, stremioAuth: auth }));
      return auth;
    }

    const customAddons = (this.snapshot.stremioAuth.customAddons ?? []).filter(
      (url) => url !== manifestUrl,
    );
    const nextAuth: StremioAuthState = {
      ...this.snapshot.stremioAuth,
      customAddons,
      statusMessage: 'Removed Stremio addon',
    };
    this.updateSnapshot((prev) => ({ ...prev, stremioAuth: nextAuth }));
    return nextAuth;
  }

  async getStremioSeriesContext(): Promise<StremioSeriesContext | null> {
    if (this.isTauriActive()) {
      const ctx = await this.invokeTauri<StremioSeriesContext | null>(
        'get_stremio_series_context',
      );
      if (ctx !== null) {
        this.updateSnapshot((prev) => ({ ...prev, stremioContext: ctx }));
        return ctx;
      }
    }
    return this.snapshot.stremioContext;
  }

  async playStremioLocalEpisode(
    infoHash: string,
    fileIndex: number,
    title: string,
    imdbId: string,
    season: number,
    episode: number,
  ): Promise<PlaybackState> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<PlaybackState>('play_stremio_local_episode', {
        infoHash,
        fileIndex,
        title,
        imdbId,
        season,
        episode,
      });
      this.updateSnapshot((prev) => ({
        ...prev,
        state: next,
        stremioContext: prev.stremioContext
          ? {
              ...prev.stremioContext,
              activeInfoHash: infoHash,
              activeFileIndex: fileIndex,
              activeSeason: season,
              activeEpisode: episode,
              episodes: prev.stremioContext.episodes.map((ep) => ({
                ...ep,
                isCurrent: ep.season === season && ep.episode === episode,
              })),
            }
          : null,
      }));
      return next;
    }

    const url = `http://127.0.0.1:11470/${infoHash}/${fileIndex}`;
    const nextState: PlaybackState = {
      ...this.snapshot.state,
      idle: false,
      paused: false,
      eofReached: false,
      timePosSec: 0,
      error: null,
      media: {
        ...(this.snapshot.state.media ?? { url }),
        url,
        title,
        imdbId,
        season,
        episode,
        sourceOrigin: 'stremio-m3u',
      },
    };
    this.updateSnapshot((prev) => ({
      ...prev,
      state: nextState,
      stremioContext: prev.stremioContext
        ? {
            ...prev.stremioContext,
            activeInfoHash: infoHash,
            activeFileIndex: fileIndex,
            activeSeason: season,
            activeEpisode: episode,
            episodes: prev.stremioContext.episodes.map((ep) => ({
              ...ep,
              isCurrent: ep.season === season && ep.episode === episode,
            })),
          }
        : null,
    }));
    return nextState;
  }

  async fetchStremioEpisodeStreams(
    imdbId: string,
    season: number,
    episode: number,
  ): Promise<StremioAddonStream[]> {
    if (this.isTauriActive()) {
      return await this.invokeTauriStrict<StremioAddonStream[]>(
        'fetch_stremio_episode_streams',
        { imdbId, season, episode },
      );
    }

    const sPad = String(season).padStart(2, '0');
    const ePad = String(episode).padStart(2, '0');
    return [
      {
        addonName: 'Torrentio',
        name: 'Torrentio 1080p',
        title: `${imdbId} S${sPad}E${ePad} 1080p WEB-DL x265 · 👤 142 · 840 MB`,
        infoHash: 'demo-addon-hash-1080p',
        fileIdx: 0,
        bingeGroup: `torrentio-${imdbId}-1080p`,
      },
      {
        addonName: 'MediaFusion',
        name: 'MediaFusion Direct',
        title: `Direct HTTP Stream · S${sPad}E${ePad} 1080p`,
        url: `https://streams.example.org/stremio/${imdbId}/${season}/${episode}.mp4`,
      },
    ];
  }

  async playStremioAddonStream(
    stream: StremioAddonStream,
    imdbId: string,
    season: number,
    episode: number,
    title: string,
  ): Promise<PlaybackState> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<PlaybackState>('play_stremio_addon_stream', {
        stream,
        imdbId,
        season,
        episode,
        title,
      });
      this.updateSnapshot((prev) => ({
        ...prev,
        state: next,
        stremioContext: prev.stremioContext
          ? {
              ...prev.stremioContext,
              activeInfoHash: stream.infoHash ?? null,
              activeFileIndex: stream.fileIdx ?? null,
              activeSeason: season,
              activeEpisode: episode,
              activeBingeGroup: stream.bingeGroup ?? null,
              episodes: prev.stremioContext.episodes.map((ep) => ({
                ...ep,
                isCurrent: ep.season === season && ep.episode === episode,
              })),
            }
          : null,
      }));
      return next;
    }

    const url = stream.url
      ? stream.url
      : stream.infoHash
        ? `http://127.0.0.1:11470/${stream.infoHash}/${stream.fileIdx ?? 0}`
        : `http://127.0.0.1:11470/demo-stream/${episode}`;
    const nextState: PlaybackState = {
      ...this.snapshot.state,
      idle: false,
      paused: false,
      eofReached: false,
      timePosSec: 0,
      error: null,
      media: {
        ...(this.snapshot.state.media ?? { url }),
        url,
        title,
        imdbId,
        season,
        episode,
        sourceOrigin: 'stremio-m3u',
      },
    };
    this.updateSnapshot((prev) => ({
      ...prev,
      state: nextState,
      stremioContext: prev.stremioContext
        ? {
            ...prev.stremioContext,
            activeInfoHash: stream.infoHash ?? null,
            activeFileIndex: stream.fileIdx ?? null,
            activeSeason: season,
            activeEpisode: episode,
            activeBingeGroup: stream.bingeGroup ?? null,
            episodes: prev.stremioContext.episodes.map((ep) => ({
              ...ep,
              isCurrent: ep.season === season && ep.episode === episode,
            })),
          }
        : null,
    }));
    return nextState;
  }

  async playNextStremioEpisode(): Promise<{
    switched: boolean;
    nextEpisode: StremioEpisodeItem | null;
    needsAddonSetup?: boolean;
    message?: string;
  }> {
    const ctx = this.snapshot.stremioContext;
    const nextEp = findNextStremioEpisode(ctx);
    if (!ctx || !nextEp) {
      return {
        switched: false,
        nextEpisode: null,
        message: 'No next episode available in series.',
      };
    }

    const sPad = String(nextEp.season).padStart(2, '0');
    const ePad = String(nextEp.episode).padStart(2, '0');
    const epTitle = `${ctx.seriesTitle} · S${sPad}E${ePad} — ${nextEp.title}`;

    if (nextEp.localFileIndex != null && ctx.activeInfoHash) {
      await this.playStremioLocalEpisode(
        ctx.activeInfoHash,
        nextEp.localFileIndex,
        epTitle,
        ctx.imdbId,
        nextEp.season,
        nextEp.episode,
      );
      return { switched: true, nextEpisode: nextEp };
    }

    try {
      const streams = await this.fetchStremioEpisodeStreams(
        ctx.imdbId,
        nextEp.season,
        nextEp.episode,
      );
      const best = pickBestStremioAddonStream(streams, ctx.activeBingeGroup);
      if (!best) {
        return {
          switched: false,
          nextEpisode: nextEp,
          needsAddonSetup: true,
          message: `No streams found for S${sPad}E${ePad}. Pick a stream in Episodes.`,
        };
      }
      await this.playStremioAddonStream(
        best,
        ctx.imdbId,
        nextEp.season,
        nextEp.episode,
        epTitle,
      );
      return { switched: true, nextEpisode: nextEp };
    } catch (err) {
      return {
        switched: false,
        nextEpisode: nextEp,
        needsAddonSetup: true,
        message: err instanceof Error ? err.message : String(err),
      };
    }
  }

  async ensureGameProcessesLoaded(): Promise<GameProcessInfo[]> {
    if (!this.isTauriActive() || this.gamesLoadedFromTauri) {
      return this.snapshot.games;
    }
    return this.refreshGameProcesses();
  }

  async refreshGameProcesses(): Promise<GameProcessInfo[]> {
    if (this.gameRefreshInFlight) {
      return this.gameRefreshInFlight;
    }

    const run = async (): Promise<GameProcessInfo[]> => {
      if (this.isTauriActive()) {
        const list = await this.invokeTauri<GameProcessInfo[]>('list_game_processes');
        if (list) {
          this.gamesLoadedFromTauri = true;
          this.updateSnapshot((prev) => ({ ...prev, games: list }));
          return list;
        }
        return this.snapshot.games;
      }
      const demo = createDemoGames();
      this.updateSnapshot((prev) => ({ ...prev, games: demo }));
      return demo;
    };

    this.gameRefreshInFlight = run().finally(() => {
      this.gameRefreshInFlight = null;
    });
    return this.gameRefreshInFlight;
  }

  async attachToGame(pid: number): Promise<{ ok: boolean; error?: string }> {
    const target = this.snapshot.games.find((g) => g.pid === pid);
    if (!target) {
      return { ok: false, error: `Process ${pid} not found` };
    }
    if (target.blockedByAntiCheat) {
      return {
        ok: false,
        error: target.antiCheatReason ?? 'Blocked by anti-cheat safety guard',
      };
    }

    if (this.isTauriActive()) {
      const next = await this.invokeTauri<PlaybackState>('attach_game_overlay', { pid });
      if (next) {
        this.updateSnapshot((prev) => ({
          ...prev,
          state: next,
          games: prev.games.map((g) => ({ ...g, attached: g.pid === pid })),
        }));
        return { ok: true };
      }
    }

    const attachedGame: GameProcessInfo = { ...target, attached: true };
    this.updateSnapshot((prev) => ({
      ...prev,
      games: prev.games.map((g) => ({ ...g, attached: g.pid === pid })),
      state: {
        ...prev.state,
        windowMode: 'game_hook',
        attachedGame,
      },
    }));
    return { ok: true };
  }

  async detachFromGame(): Promise<void> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauri<PlaybackState>('detach_game_overlay');
      if (next) {
        this.updateSnapshot((prev) => ({
          ...prev,
          state: next,
          games: prev.games.map((g) => ({ ...g, attached: false })),
        }));
        return;
      }
    }

    this.updateSnapshot((prev) => ({
      ...prev,
      games: prev.games.map((g) => ({ ...g, attached: false })),
      state: {
        ...prev.state,
        windowMode:
          prev.state.windowMode === 'game_hook' ? 'overlay' : prev.state.windowMode,
        attachedGame: null,
      },
    }));
  }

  async setExcludeFromCapture(excluded: boolean): Promise<void> {
    if (this.isTauriActive()) {
      await this.invokeTauri('set_exclude_from_capture', { excluded });
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      state: {
        ...prev.state,
        excludeFromCapture: excluded,
        screenShareMode: excluded ? false : prev.state.screenShareMode,
      },
    }));
  }

  async setScreenShareMode(enabled: boolean): Promise<void> {
    if (this.isTauriActive()) {
      await this.invokeTauri('set_screen_share_mode', { enabled });
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      state: {
        ...prev.state,
        screenShareMode: enabled,
        excludeFromCapture: enabled ? false : prev.state.excludeFromCapture,
      },
    }));
  }

  async getPlatformCapabilities(): Promise<PlatformCapabilities> {
    if (this.isTauriActive()) {
      const caps = await this.invokeTauri<PlatformCapabilities>('get_platform_capabilities');
      if (caps) {
        this.updateSnapshot((prev) => ({ ...prev, platformCapabilities: caps }), false);
        return caps;
      }
    }
    return this.snapshot.platformCapabilities;
  }

  async closeWebPlayer(): Promise<void> {
    if (this.isTauriActive()) {
      await this.invokeTauri('close_web_player');
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      state: {
        ...prev.state,
        playbackBackend: 'mpv',
      },
    }));
  }
}

export const floatplayBridge = new FloatPlayDesktopBridge();
