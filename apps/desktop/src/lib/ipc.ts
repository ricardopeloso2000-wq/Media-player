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
  ContextProfilesStateDto,
  GameProcessInfo,
  OpenMediaPayload,
  PartialVideoModifiers,
  PlatformCapabilities,
  PlaybackBackend,
  PlaybackState,
  QueueStateDto,
  RpcEvent,
  RpcRequest,
  SaveContextProfileInput,
  SkipSegment,
  SkipSegmentCategory,
  SubtitleInput,
  SubtitleSearchResult,
  TrackType,
  VideoModifiers,
  WatchTogetherControlMode,
  WatchTogetherStateDto,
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
import { MAX_QUEUE_ITEMS } from './queueProfiles.ts';

export type WindowLabel = 'main' | 'inspector';
export type BridgeMode = 'tauri' | 'ws' | 'demo';

export interface SkipPreferences {
  sponsorBlockEnabled: boolean;
  aniSkipEnabled: boolean;
  introDbEnabled: boolean;
  chapterAutoSkipEnabled: boolean;
  autoSkipEnabled: boolean;
  autoSkipCategories: SkipSegmentCategory[];
  nextEpisodePromptEnabled: boolean;
  autoPlayNextEpisode: boolean;
}

export function createDefaultSkipPreferences(): SkipPreferences {
  return {
    sponsorBlockEnabled: true,
    aniSkipEnabled: true,
    introDbEnabled: true,
    chapterAutoSkipEnabled: false,
    autoSkipEnabled: false,
    autoSkipCategories: ['sponsor', 'op', 'intro', 'recap', 'outro', 'ed', 'credits'],
    nextEpisodePromptEnabled: true,
    autoPlayNextEpisode: true,
  };
}

export function mergeSkipPreferences(
  base: SkipPreferences,
  patch?: Partial<SkipPreferences> | null,
): SkipPreferences {
  if (!patch) return base;
  return {
    ...base,
    ...patch,
    introDbEnabled: patch.introDbEnabled ?? base.introDbEnabled ?? true,
    autoSkipEnabled:
      patch.autoSkipEnabled !== undefined
        ? Boolean(patch.autoSkipEnabled)
        : base.autoSkipEnabled,
    autoSkipCategories: Array.isArray(patch.autoSkipCategories)
      ? [...patch.autoSkipCategories]
      : [...base.autoSkipCategories],
    nextEpisodePromptEnabled:
      patch.nextEpisodePromptEnabled ?? base.nextEpisodePromptEnabled ?? true,
    autoPlayNextEpisode: patch.autoPlayNextEpisode ?? base.autoPlayNextEpisode ?? true,
  };
}

export interface ResumeEntryDto {
  mediaKey: string;
  url: string;
  title?: string;
  imdbId?: string;
  season?: number;
  episode?: number;
  timePosSec: number;
  durationSec: number;
  updatedAt: string;
  playbackBackend?: PlaybackBackend;
  sourceOrigin?: string;
  resolveWithYtdlp?: boolean;
  completed?: boolean;
}

export interface UserPreferencesDto {
  alwaysOnTop: boolean;
  holdBoostMultiplier: number;
  skipPrefs: SkipPreferences;
  bufferPreset: BufferPreset;
  preferredSubLang: string;
  systemSubLang: string;
  autoRestoreLastMedia: boolean;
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

export interface AvailableSubtitleDto {
  id: string;
  url: string;
  lang: string;
  label: string;
  source: string;
  isAuto: boolean;
  addonName?: string | null;
  encoding?: string | null;
  loadedTrackId?: number | null;
}

export interface AvailableAudioTrackDto {
  id: string;
  url: string;
  lang?: string;
  label: string;
  isDefault: boolean;
  isOriginal: boolean;
  isAutoDubbed: boolean;
  codec?: string;
  bitrateBps?: number;
  selected: boolean;
  loadedTrackId?: number | null;
}

export interface StremioDesktopIntegrationStatus {
  stremioInstalled: boolean;
  serverJsPaths: string[];
  installed: boolean;
  m3uAssociated: boolean;
  needsStremioRestart: boolean;
  message?: string | null;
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

export interface StremioUserAddon {
  id: string;
  manifestId: string;
  name: string;
  description?: string | null;
  logo?: string | null;
  transportUrl: string;
  source: 'account' | 'custom';
  enabled: boolean;
  supportsSeriesStreams: boolean;
  supportsMovieStreams?: boolean;
}

export interface StremioPlayerPreference {
  addonId: string;
  addonName: string;
  bingeGroup?: string | null;
  streamName?: string | null;
  playerSignature?: string | null;
  resolution?: string | null;
  releaseGroup?: string | null;
  preferDirectHttp: boolean;
}

export interface StremioSeriesContext {
  imdbId: string;
  seriesTitle: string;
  mediaType?: 'series' | 'movie';
  activeInfoHash?: string | null;
  activeFileIndex?: number | null;
  activeSeason?: number | null;
  activeEpisode?: number | null;
  seasons: number[];
  episodes: StremioEpisodeItem[];
  addonStreamsAvailable: boolean;
  activeBingeGroup?: string | null;
  activePlayer?: StremioPlayerPreference | null;
}

export interface StremioAddonStream {
  addonId: string;
  addonName: string;
  name?: string | null;
  title?: string | null;
  description?: string | null;
  url?: string | null;
  infoHash?: string | null;
  fileIdx?: number | null;
  bingeGroup?: string | null;
  playerSignature?: string | null;
  filename?: string | null;
  streamKey: string;
  sources?: string[];
  proxyHeaders?: Record<string, string> | null;
}

export interface StremioEpisodeStreamsResponse {
  imdbId: string;
  season: number;
  episode: number;
  streams: StremioAddonStream[];
  queriedAddons: number;
  errors: string[];
}

export interface StremioEpisodeStreamsPartialDto {
  imdbId: string;
  season: number;
  episode: number;
  streams: StremioAddonStream[];
  queriedAddons: number;
  totalAddons: number;
  done: boolean;
  errors: string[];
}

export type StremioPlayerFallbackReason =
  | 'path_not_found'
  | 'addon_disabled'
  | 'stream_launch_failed'
  | 'playback_error'
  | 'no_streams_found';

export interface StremioPlayerFallback {
  imdbId: string;
  season: number;
  episode: number;
  episodeTitle: string;
  reasonKind: StremioPlayerFallbackReason;
  message: string;
  failedAddonId?: string | null;
  failedAddonName?: string | null;
  failedPlayerLabel?: string | null;
  sameAddonStreams: StremioAddonStream[];
  otherAddonStreams: StremioAddonStream[];
  hasDisabledAddons: boolean;
}

export interface NextStremioEpisodeResult {
  switched: boolean;
  nextEpisode: StremioEpisodeItem | null;
  fallback?: StremioPlayerFallback | null;
  message?: string | null;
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
  preferredSubLang: string;
  systemSubLang: string;
  autoRestoreLastMedia: boolean;
  recentResumes: ResumeEntryDto[];
  availableSubtitles: AvailableSubtitleDto[];
  availableAudioTracks: AvailableAudioTrackDto[];
  stremioDesktopIntegration: StremioDesktopIntegrationStatus | null;
  trakt: TraktAuthState;
  stremioAuth: StremioAuthState;
  stremioAddons: StremioUserAddon[];
  stremioContext: StremioSeriesContext | null;
  stremioPlayerFallback: StremioPlayerFallback | null;
  contextProfiles: ContextProfile[];
  queueState: QueueStateDto;
  contextProfilesState: ContextProfilesStateDto;
  watchTogether: WatchTogetherStateDto;
  subtitleSearchResult: SubtitleSearchResult | null;
  subtitleSearchLoading: boolean;
  keybinds: Record<KeybindActionId, string>;
  platformCapabilities: PlatformCapabilities;
}

export function createDefaultQueueState(): QueueStateDto {
  return {
    items: [],
    activeItemId: null,
    autoAdvance: true,
  };
}

export function createDefaultContextProfilesState(): ContextProfilesStateDto {
  return {
    profiles: [],
    activeProfileId: null,
    currentDomain: null,
    currentImdbId: null,
    currentTitle: null,
    activeProfileDirty: false,
  };
}

export function createDefaultWatchTogetherState(): WatchTogetherStateDto {
  return {
    status: 'disconnected',
    roomCode: null,
    displayRoomCode: null,
    inviteUri: null,
    relayUrl: null,
    peerId: null,
    isHost: false,
    usingBuiltinRelay: false,
    lanExposed: false,
    detectedLanIp: null,
    displayName: 'Guest',
    customRelayUrl: null,
    controlMode: 'anyone',
    requireToken: true,
    joinToken: null,
    participants: [],
    bufferingPeers: [],
    roomPaused: true,
    userPaused: true,
    roomSpeed: 1.0,
    roomPositionSec: 0,
    driftMs: 0,
    syncCorrection: 'none',
    media: null,
    mediaMismatch: null,
    lastToast: null,
    reconnectAttempt: 0,
    rttMs: null,
    error: null,
  };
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

export function detectBrowserSubtitleLang(): string {
  if (typeof navigator !== 'undefined') {
    const raw = (navigator.language || navigator.languages?.[0] || '')
      .trim()
      .toLowerCase();
    if (raw) {
      if (raw.startsWith('pt-br') || raw === 'pt_br') {
        return 'pt-br';
      }
      const base = raw.split(/[-_]/)[0];
      if (base && /^[a-z]{2,3}$/.test(base)) {
        return base;
      }
    }
  }
  return 'en';
}

export function resolveEffectiveSubLang(
  preferredSubLang: string,
  systemSubLang: string,
  overrideLang?: string,
): string {
  const candidate = (overrideLang ?? preferredSubLang ?? '').trim().toLowerCase();
  if (!candidate || candidate === 'system' || candidate === 'off') {
    const sys = (systemSubLang || '').trim().toLowerCase();
    return sys && sys !== 'system' && sys !== 'off' ? sys : 'en';
  }
  return candidate;
}

export function isTauriRuntime(): boolean {
  if (typeof window === 'undefined') {
    return false;
  }
  const win = window as unknown as TauriLikeWindow;
  return Boolean(win.__TAURI_INTERNALS__ || win.__TAURI__);
}

const VALID_INSPECTOR_TABS: readonly InspectorTabId[] = [
  'speed',
  'transform',
  'audio',
  'tracks',
  'queue',
  'sync',
  'overlay',
  'keys',
  'episodes',
  'players',
];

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

export function detectInitialInspectorTab(): InspectorTabId {
  if (typeof window === 'undefined') {
    return 'speed';
  }
  const tab = new URLSearchParams(window.location.search).get('tab');
  if (tab && (VALID_INSPECTOR_TABS as readonly string[]).includes(tab)) {
    return tab as InspectorTabId;
  }
  return 'speed';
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

export function createDemoAvailableSubtitles(): AvailableSubtitleDto[] {
  return [
    {
      id: 'demo-sub-en-1',
      url: 'https://subs.example.org/demo/edgerunners-en.srt',
      lang: 'en',
      label: 'English [ASS Signs & Songs]',
      source: 'embedded',
      isAuto: false,
      loadedTrackId: 4,
    },
    {
      id: 'demo-sub-ptbr-1',
      url: 'https://subs.example.org/demo/edgerunners-pt-br.srt',
      lang: 'pt-br',
      label: 'Português (Brasil) · OpenSubtitles v3',
      source: 'stremio',
      isAuto: false,
      addonName: 'OpenSubtitles v3',
      encoding: 'utf-8',
      loadedTrackId: null,
    },
    {
      id: 'demo-sub-ja-auto',
      url: 'https://subs.example.org/demo/edgerunners-ja-auto.vtt',
      lang: 'ja',
      label: 'Japanese (Auto)',
      source: 'ytdlp',
      isAuto: true,
      loadedTrackId: null,
    },
  ];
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
  if (!ctx || ctx.mediaType === 'movie' || ctx.episodes.length === 0) {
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

  let currentIndex = -1;
  if (ctx.activeSeason != null && ctx.activeEpisode != null) {
    currentIndex = ordered.findIndex(
      (ep) => ep.season === ctx.activeSeason && ep.episode === ctx.activeEpisode,
    );
  } else {
    currentIndex = ordered.findIndex((ep) => ep.isCurrent);
  }
  if (currentIndex < 0) {
    return null;
  }
  return currentIndex + 1 < ordered.length ? ordered[currentIndex + 1]! : null;
}

export function normalizeStremioAddonId(urlOrId: string): string {
  return urlOrId
    .trim()
    .toLowerCase()
    .replace(/\/manifest\.json$/i, '')
    .replace(/\/+$/, '');
}

export function computeStremioPlayerSignature(
  name?: string | null,
  title?: string | null,
): string | null {
  const firstLine = (title ?? '')
    .split(/\r?\n/)
    .map((line) => line.trim())
    .find((line) => line.length > 0);
  const raw = (name && name.trim().length > 0 ? name.trim() : firstLine) ?? '';
  if (!raw) {
    return null;
  }
  const normalized = raw
    .toLowerCase()
    .replace(/\bs\d{1,2}\s*e\d{1,3}\b/gi, ' ')
    .replace(/\b\d{1,2}x\d{1,3}\b/gi, ' ')
    .replace(/\b(?:ep(?:isode)?\.?\s*\d{1,3})\b/gi, ' ')
    .replace(/\s+/g, ' ')
    .trim();
  return normalized.length > 0 ? normalized : null;
}

export function computeStremioStreamKey(
  stream: Pick<
    StremioAddonStream,
    'addonId' | 'url' | 'infoHash' | 'fileIdx' | 'name' | 'title'
  >,
): string {
  const addonPart = normalizeStremioAddonId(stream.addonId);
  const targetPart = stream.url?.trim()
    ? `url:${stream.url.trim()}`
    : stream.infoHash?.trim()
      ? `hash:${stream.infoHash.trim().toLowerCase()}:${stream.fileIdx ?? 0}`
      : 'unknown';
  const namePart = (stream.name ?? '').trim().toLowerCase();
  const titlePart = (stream.title ?? '').split(/\r?\n/)[0]?.trim().toLowerCase() ?? '';
  return `${addonPart}|${targetPart}|${namePart}|${titlePart}`;
}

function extractStreamResolution(text: string): string | null {
  const match = text.match(/\b(2160p|4k|uhd|1080p|720p|480p)\b/i);
  if (!match) return null;
  const raw = match[1]!.toLowerCase();
  if (raw === '4k' || raw === 'uhd') return '2160p';
  return raw;
}

function extractStreamReleaseGroup(text: string): string | null {
  const firstLine = text.split(/\r?\n/)[0]?.trim() ?? '';
  if (!firstLine) return null;
  const bracketed = firstLine.match(/^\[([A-Za-z0-9._-]{2,24})\]/);
  if (bracketed) {
    return bracketed[1]!.toLowerCase();
  }
  const cleaned = firstLine.replace(/\.[a-z0-9]{2,4}$/i, '');
  const dashed = cleaned.match(/-([A-Za-z0-9]{2,20})(?:\s|$|\[)/);
  if (dashed) {
    const candidate = dashed[1]!.toLowerCase();
    if (!/^(dl|rip|hd|web|x264|x265|hevc|av1|aac|ddp|hdr|10bit)$/i.test(candidate)) {
      return candidate;
    }
  }
  return null;
}

export function createStremioPlayerPreference(
  stream: StremioAddonStream,
): StremioPlayerPreference {
  const combined = [
    stream.name,
    stream.title,
    stream.description,
    stream.filename,
  ]
    .filter((v): v is string => Boolean(v && v.trim()))
    .join(' ');
  const releaseSource = stream.filename ?? stream.title ?? stream.name ?? '';
  return {
    addonId: normalizeStremioAddonId(stream.addonId),
    addonName: stream.addonName,
    bingeGroup: stream.bingeGroup ?? null,
    streamName: stream.name ?? null,
    playerSignature:
      stream.playerSignature ??
      computeStremioPlayerSignature(stream.name, stream.title),
    resolution: extractStreamResolution(combined),
    releaseGroup: extractStreamReleaseGroup(releaseSource),
    preferDirectHttp: Boolean(stream.url && stream.url.trim()),
  };
}

export function matchStremioPlayerPath(
  streams: StremioAddonStream[],
  pref: StremioPlayerPreference,
  activeInfoHash?: string | null,
  failedKeys: readonly string[] = [],
): StremioAddonStream | null {
  const targetAddonId = normalizeStremioAddonId(pref.addonId);
  const failedSet = new Set(failedKeys);
  const sameAddon = streams.filter((s) => {
    if (normalizeStremioAddonId(s.addonId) !== targetAddonId) {
      return false;
    }
    const key = s.streamKey || computeStremioStreamKey(s);
    return !failedSet.has(key);
  });

  if (sameAddon.length === 0) {
    return null;
  }

  // 1. Exact bingeGroup match
  if (pref.bingeGroup) {
    const exactBinge = sameAddon.find(
      (s) => s.bingeGroup && s.bingeGroup === pref.bingeGroup,
    );
    if (exactBinge) {
      return exactBinge;
    }
  }

  // 2. Exact playerSignature match
  if (pref.playerSignature) {
    const exactSig = sameAddon.find((s) => {
      const sig = s.playerSignature ?? computeStremioPlayerSignature(s.name, s.title);
      return sig === pref.playerSignature;
    });
    if (exactSig) {
      return exactSig;
    }
  }

  // 3. Same torrent infoHash (season pack)
  if (activeInfoHash) {
    const targetHash = activeInfoHash.toLowerCase();
    const exactHash = sameAddon.find(
      (s) => s.infoHash && s.infoHash.toLowerCase() === targetHash,
    );
    if (exactHash) {
      return exactHash;
    }
  }

  // 4. Matching (resolution, releaseGroup, preferDirectHttp) when unambiguous
  if (pref.resolution || pref.releaseGroup) {
    const profileMatches = sameAddon.filter((s) => {
      if (pref.bingeGroup && s.bingeGroup && s.bingeGroup !== pref.bingeGroup) {
        return false;
      }
      const isDirect = Boolean(s.url && s.url.trim());
      if (isDirect !== pref.preferDirectHttp) {
        return false;
      }
      const combined = [s.name, s.title, s.description, s.filename]
        .filter((v): v is string => Boolean(v && v.trim()))
        .join(' ');
      if (pref.resolution) {
        const res = extractStreamResolution(combined);
        if (res !== pref.resolution) {
          return false;
        }
      }
      if (pref.releaseGroup) {
        const group = extractStreamReleaseGroup(s.filename ?? s.title ?? s.name ?? '');
        if (group !== pref.releaseGroup) {
          return false;
        }
      }
      return true;
    });

    if (profileMatches.length === 1) {
      return profileMatches[0]!;
    }
    if (profileMatches.length > 1 && pref.resolution && pref.releaseGroup) {
      return profileMatches[0]!;
    }
  }

  return null;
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

export function createDemoStremioAddons(): StremioUserAddon[] {
  return [
    {
      id: 'https://torrentio.strem.fun',
      manifestId: 'com.stremio.torrentio.addon',
      name: 'Torrentio',
      description: 'Provides torrent streams from scraped torrent providers',
      logo: null,
      transportUrl: 'https://torrentio.strem.fun/manifest.json',
      source: 'account',
      enabled: true,
      supportsSeriesStreams: true,
    },
    {
      id: 'https://mediafusion.elfhosted.com',
      manifestId: 'elfhosted.mediafusion',
      name: 'MediaFusion',
      description: 'Universal Stremio addon for direct HTTP & P2P streams',
      logo: null,
      transportUrl: 'https://mediafusion.elfhosted.com/manifest.json',
      source: 'account',
      enabled: true,
      supportsSeriesStreams: true,
    },
    {
      id: 'https://v3-cinemeta.strem.io',
      manifestId: 'com.linvo.cinemeta',
      name: 'Cinemeta',
      description: 'Official Stremio metadata and catalog addon',
      logo: null,
      transportUrl: 'https://v3-cinemeta.strem.io/manifest.json',
      source: 'account',
      enabled: true,
      supportsSeriesStreams: false,
    },
  ];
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
    activeBingeGroup: null,
    activePlayer: null,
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
      {
        id: 'tt12590266:1:5',
        season: 1,
        episode: 5,
        title: 'All Eyez On Me',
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

type BridgeHydrationDomain =
  | 'state'
  | 'timePos'
  | 'prefs'
  | 'bookmarks'
  | 'keybinds'
  | 'platformCaps'
  | 'stremioAuth'
  | 'stremioAddons'
  | 'stremioContext'
  | 'stremioFallback'
  | 'subtitles'
  | 'audioTracks'
  | 'stremioDesktop'
  | 'recentResumes'
  | 'queue'
  | 'profiles'
  | 'watchTogether';

function createInitialHydrationDirtyMap(): Record<BridgeHydrationDomain, boolean> {
  return {
    state: false,
    timePos: false,
    prefs: false,
    bookmarks: false,
    keybinds: false,
    platformCaps: false,
    stremioAuth: false,
    stremioAddons: false,
    stremioContext: false,
    stremioFallback: false,
    subtitles: false,
    audioTracks: false,
    stremioDesktop: false,
    recentResumes: false,
    queue: false,
    profiles: false,
    watchTogether: false,
  };
}

export class FloatPlayDesktopBridge {
  private snapshot: DesktopBridgeSnapshot;
  private listeners = new Set<(snap: DesktopBridgeSnapshot) => void>();
  private openCommandPaletteListeners = new Set<() => void>();
  private stremioEpisodeStreamsPartialListeners = new Set<
    (partial: StremioEpisodeStreamsPartialDto) => void
  >();
  private ws: WebSocket | null = null;
  private wsReconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private demoTimer: ReturnType<typeof setInterval> | null = null;
  private undoToastTimer: ReturnType<typeof setTimeout> | null = null;
  private seekFallbackTimer: ReturnType<typeof setTimeout> | null = null;
  private stateEventSeq = 0;
  private lastSeekSeq = 0;
  private initHydrationEpoch = 0;
  private liveDirty: Record<BridgeHydrationDomain, boolean> =
    createInitialHydrationDirtyMap();
  private broadcast: BroadcastChannel | null = null;
  private unlistenTauri: Array<() => void> = [];
  private disposed = false;
  private started = false;
  private gamesLoadedFromTauri = false;
  private gameRefreshInFlight: Promise<GameProcessInfo[]> | null = null;
  private preMuteVolume = 100;
  private skippedSegmentIds = new Set<string>();
  private disabledDemoAddonIds = new Set<string>();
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
      inspectorTab: detectInitialInspectorTab(),
      holdBoostMultiplier: DEFAULT_HOLD_BOOST_MULTIPLIER,
      skipPrefs: createDefaultSkipPreferences(),
      bufferPreset: 'balanced',
      authPrompt: null,
      undoSkipToast: null,
      openSubtitlesResults: [],
      openSubtitlesLoading: false,
      preferredSubLang: 'system',
      systemSubLang: detectBrowserSubtitleLang(),
      autoRestoreLastMedia: false,
      recentResumes: [],
      availableSubtitles: this.options.seedDemoMedia
        ? createDemoAvailableSubtitles()
        : [],
      availableAudioTracks: [],
      stremioDesktopIntegration: null,
      trakt: { connected: false, pendingCode: null },
      stremioAuth: {
        connected: false,
        email: null,
        syncProgressEnabled: true,
        statusMessage: null,
        customAddons: [],
      },
      stremioAddons: [],
      stremioContext: null,
      stremioPlayerFallback: null,
      contextProfiles: [],
      queueState: createDefaultQueueState(),
      contextProfilesState: createDefaultContextProfilesState(),
      watchTogether: createDefaultWatchTogetherState(),
      subtitleSearchResult: null,
      subtitleSearchLoading: false,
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
          if (msg?.type === 'openCommandPalette') {
            this.emitOpenCommandPalette();
            return;
          }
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
              skipPrefs: mergeSkipPreferences(this.snapshot.skipPrefs, msg.snapshot.skipPrefs),
              bufferPreset: msg.snapshot.bufferPreset ?? this.snapshot.bufferPreset,
              preferredSubLang:
                msg.snapshot.preferredSubLang ?? this.snapshot.preferredSubLang,
              systemSubLang:
                msg.snapshot.systemSubLang ?? this.snapshot.systemSubLang,
              autoRestoreLastMedia:
                msg.snapshot.autoRestoreLastMedia ?? this.snapshot.autoRestoreLastMedia,
              recentResumes:
                msg.snapshot.recentResumes ?? this.snapshot.recentResumes,
              availableSubtitles:
                msg.snapshot.availableSubtitles ?? this.snapshot.availableSubtitles,
              availableAudioTracks:
                msg.snapshot.availableAudioTracks ?? this.snapshot.availableAudioTracks,
              stremioDesktopIntegration:
                msg.snapshot.stremioDesktopIntegration !== undefined
                  ? msg.snapshot.stremioDesktopIntegration
                  : this.snapshot.stremioDesktopIntegration,
              trakt: msg.snapshot.trakt,
              stremioAuth: msg.snapshot.stremioAuth,
              stremioAddons: msg.snapshot.stremioAddons,
              stremioContext: msg.snapshot.stremioContext,
              stremioPlayerFallback: msg.snapshot.stremioPlayerFallback,
              contextProfiles: msg.snapshot.contextProfiles ?? this.snapshot.contextProfiles,
              queueState: msg.snapshot.queueState ?? this.snapshot.queueState,
              contextProfilesState:
                msg.snapshot.contextProfilesState ?? this.snapshot.contextProfilesState,
              watchTogether: msg.snapshot.watchTogether ?? this.snapshot.watchTogether,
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
    if (this.undoToastTimer) {
      clearTimeout(this.undoToastTimer);
      this.undoToastTimer = null;
    }
    if (this.seekFallbackTimer) {
      clearTimeout(this.seekFallbackTimer);
      this.seekFallbackTimer = null;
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
    this.openCommandPaletteListeners.clear();
    this.stremioEpisodeStreamsPartialListeners.clear();
  }

  private emitOpenCommandPalette(): void {
    for (const cb of this.openCommandPaletteListeners) {
      cb();
    }
  }

  private emitStremioEpisodeStreamsPartial(
    partial: StremioEpisodeStreamsPartialDto,
  ): void {
    for (const cb of this.stremioEpisodeStreamsPartialListeners) {
      cb(partial);
    }
  }

  onOpenCommandPalette(cb: () => void): () => void {
    this.openCommandPaletteListeners.add(cb);
    return () => {
      this.openCommandPaletteListeners.delete(cb);
    };
  }

  onStremioEpisodeStreamsPartial(
    cb: (partial: StremioEpisodeStreamsPartialDto) => void,
  ): () => void {
    this.stremioEpisodeStreamsPartialListeners.add(cb);
    return () => {
      this.stremioEpisodeStreamsPartialListeners.delete(cb);
    };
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

  private syncUndoToastExpiry(toast: SkipUndoToast | null): void {
    if (this.undoToastTimer) {
      clearTimeout(this.undoToastTimer);
      this.undoToastTimer = null;
    }
    if (this.seekFallbackTimer) {
      clearTimeout(this.seekFallbackTimer);
      this.seekFallbackTimer = null;
    }
    if (!toast || this.disposed) {
      return;
    }
    const rawDelay = Number.isFinite(toast.expiresAtMs)
      ? toast.expiresAtMs - Date.now()
      : UNDO_TOAST_DURATION_MS;
    const delayMs = Math.max(0, Math.min(30_000, rawDelay));
    const timer = setTimeout(() => {
      this.undoToastTimer = null;
      if (this.disposed) return;
      this.updateSnapshot(
        (prev) => (prev.undoSkipToast === toast ? { ...prev, undoSkipToast: null } : prev),
        false,
      );
    }, delayMs);
    (timer as unknown as { unref?: () => void }).unref?.();
    this.undoToastTimer = timer;
  }

  private updateSnapshot(
    updater: (prev: DesktopBridgeSnapshot) => DesktopBridgeSnapshot,
    broadcast = true,
    options?: {
      fromInitHydration?: boolean;
      timePosOnly?: boolean;
      touchDomains?: readonly BridgeHydrationDomain[];
    },
  ): void {
    const prev = this.snapshot;
    const next = updater(prev);
    this.snapshot = next;

    if (!options?.fromInitHydration) {
      if (options?.touchDomains) {
        for (const domain of options.touchDomains) {
          this.liveDirty[domain] = true;
        }
      }
      if (next.state !== prev.state) {
        this.liveDirty.timePos = true;
        if (!options?.timePosOnly) {
          this.liveDirty.state = true;
        }
      }
      if (
        next.skipPrefs !== prev.skipPrefs ||
        next.alwaysOnTop !== prev.alwaysOnTop ||
        next.holdBoostMultiplier !== prev.holdBoostMultiplier ||
        next.bufferPreset !== prev.bufferPreset ||
        next.preferredSubLang !== prev.preferredSubLang ||
        next.systemSubLang !== prev.systemSubLang ||
        next.autoRestoreLastMedia !== prev.autoRestoreLastMedia
      ) {
        this.liveDirty.prefs = true;
      }
      if (next.recentResumes !== prev.recentResumes) {
        this.liveDirty.recentResumes = true;
      }
      if (next.bookmarks !== prev.bookmarks) this.liveDirty.bookmarks = true;
      if (next.keybinds !== prev.keybinds) this.liveDirty.keybinds = true;
      if (next.platformCapabilities !== prev.platformCapabilities) {
        this.liveDirty.platformCaps = true;
      }
      if (next.stremioAuth !== prev.stremioAuth) this.liveDirty.stremioAuth = true;
      if (next.stremioAddons !== prev.stremioAddons) this.liveDirty.stremioAddons = true;
      if (next.stremioContext !== prev.stremioContext) this.liveDirty.stremioContext = true;
      if (next.stremioPlayerFallback !== prev.stremioPlayerFallback) {
        this.liveDirty.stremioFallback = true;
      }
      if (next.availableSubtitles !== prev.availableSubtitles) {
        this.liveDirty.subtitles = true;
      }
      if (next.availableAudioTracks !== prev.availableAudioTracks) {
        this.liveDirty.audioTracks = true;
      }
      if (next.stremioDesktopIntegration !== prev.stremioDesktopIntegration) {
        this.liveDirty.stremioDesktop = true;
      }
      if (next.queueState !== prev.queueState) {
        this.liveDirty.queue = true;
      }
      if (next.contextProfilesState !== prev.contextProfilesState) {
        this.liveDirty.profiles = true;
      }
      if (next.watchTogether !== prev.watchTogether) {
        this.liveDirty.watchTogether = true;
      }
    }

    if (next.undoSkipToast !== prev.undoSkipToast) {
      this.syncUndoToastExpiry(next.undoSkipToast);
    }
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
    const epoch = ++this.initHydrationEpoch;
    this.liveDirty = createInitialHydrationDirtyMap();

    let hydratedAuth: StremioAuthState | null = null;
    let authFetchDone = false;
    let hydratedContext: StremioSeriesContext | null = null;
    let hydratedFallback: StremioPlayerFallback | null = null;

    const canApplyInit = () => !this.disposed && epoch === this.initHydrationEpoch;

    const reconcileStremioInit = () => {
      if (!canApplyInit()) return;
      this.updateSnapshot(
        (prev) => {
          const resolvedAuth =
            !this.liveDirty.stremioAuth && hydratedAuth
              ? hydratedAuth
              : prev.stremioAuth;
          const connected = resolvedAuth.connected;
          let nextContext = prev.stremioContext;
          if (!this.liveDirty.stremioContext) {
            if (connected) {
              nextContext = hydratedContext !== null ? hydratedContext : prev.stremioContext;
            } else if (authFetchDone || (!this.liveDirty.stremioAuth && hydratedAuth !== null)) {
              nextContext = null;
            }
          }
          if (nextContext && this.liveDirty.stremioAddons) {
            nextContext = {
              ...nextContext,
              addonStreamsAvailable: prev.stremioAddons.some(
                (a) => a.enabled && a.supportsSeriesStreams,
              ),
            };
          }
          let nextFallback = prev.stremioPlayerFallback;
          if (!this.liveDirty.stremioFallback) {
            if (connected) {
              nextFallback =
                hydratedFallback !== null ? hydratedFallback : prev.stremioPlayerFallback;
            } else if (authFetchDone || (!this.liveDirty.stremioAuth && hydratedAuth !== null)) {
              nextFallback = null;
            }
          }
          return {
            ...prev,
            mode: 'tauri',
            stremioAuth: resolvedAuth,
            stremioContext: nextContext,
            stremioPlayerFallback: nextFallback,
          };
        },
        false,
        { fromInitHydration: true },
      );
    };

    try {
      const listen = this.options.tauriApi
        ? this.options.tauriApi.listen
        : (await import('@tauri-apps/api/event')).listen;

      const [unlisteners] = await Promise.all([
        Promise.all([
          listen<PlaybackState>('floatplay://state', (ev) => {
            this.stateEventSeq += 1;
            this.updateSnapshot(
              (prev) => ({
                ...prev,
                mode: 'tauri',
                state: ev.payload,
              }),
              false,
              { touchDomains: ['state', 'timePos'] },
            );
          }),
          listen<{ timePosSec: number; durationSec?: number; bufferedSec?: number }>(
            'floatplay://time-pos',
            (ev) => {
              this.updateSnapshot(
                (prev) => ({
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
                }),
                false,
                { timePosOnly: true, touchDomains: ['timePos'] },
              );
            },
          ),
          listen<UserPreferencesDto>('floatplay://prefs-changed', (ev) => {
            this.updateSnapshot(
              (prev) => {
                const nextHold = clamp(roundTo(ev.payload.holdBoostMultiplier, 2), 1.1, 8.0);
                const nextSkipPrefs = mergeSkipPreferences(prev.skipPrefs, ev.payload.skipPrefs);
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
                  preferredSubLang:
                    ev.payload.preferredSubLang ?? prev.preferredSubLang,
                  systemSubLang: ev.payload.systemSubLang ?? prev.systemSubLang,
                  autoRestoreLastMedia:
                    ev.payload.autoRestoreLastMedia ?? prev.autoRestoreLastMedia,
                  state: nextState,
                };
              },
              false,
              { touchDomains: ['prefs'] },
            );
          }),
          listen<RpcAuthPrompt>('floatplay://auth-required', (ev) => {
            this.updateSnapshot((prev) => ({
              ...prev,
              authPrompt: ev.payload,
            }), false);
          }),
          listen<SkipUndoToast | null>('floatplay://skip-toast', (ev) => {
            this.updateSnapshot((prev) => ({
              ...prev,
              undoSkipToast: ev.payload ?? null,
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
              if (ev.payload.open && ev.payload.tab === 'overlay') {
                void this.ensureGameProcessesLoaded();
              }
            },
          ),
          listen<Bookmark[]>('floatplay://bookmarks-changed', (ev) => {
            this.updateSnapshot(
              (prev) => ({
                ...prev,
                bookmarks: ev.payload,
              }),
              false,
              { touchDomains: ['bookmarks'] },
            );
          }),
          listen<Record<string, string>>('floatplay://keybinds-changed', (ev) => {
            this.updateSnapshot(
              (prev) => ({
                ...prev,
                keybinds: mergeKeybinds(ev.payload),
              }),
              false,
              { touchDomains: ['keybinds'] },
            );
          }),
          listen<StremioAuthState>('floatplay://stremio-auth', (ev) => {
            this.updateSnapshot(
              (prev) => ({
                ...prev,
                stremioAuth: ev.payload,
                ...(ev.payload.connected
                  ? {}
                  : {
                      stremioContext: null,
                      stremioPlayerFallback: null,
                    }),
              }),
              false,
              {
                touchDomains: ev.payload.connected
                  ? ['stremioAuth']
                  : ['stremioAuth', 'stremioContext', 'stremioFallback'],
              },
            );
          }),
          listen<StremioUserAddon[]>('floatplay://stremio-addons', (ev) => {
            const addons = Array.isArray(ev.payload) ? ev.payload : [];
            const hasStreamAddon = addons.some(
              (a) => a.enabled && a.supportsSeriesStreams,
            );
            this.updateSnapshot(
              (prev) => ({
                ...prev,
                stremioAddons: addons,
                stremioContext: prev.stremioContext
                  ? { ...prev.stremioContext, addonStreamsAvailable: hasStreamAddon }
                  : null,
              }),
              false,
              { touchDomains: ['stremioAddons'] },
            );
          }),
          listen<StremioSeriesContext | null>('floatplay://stremio-context', (ev) => {
            this.updateSnapshot(
              (prev) => ({
                ...prev,
                stremioContext: ev.payload,
              }),
              false,
              { touchDomains: ['stremioContext'] },
            );
          }),
          listen<StremioPlayerFallback | null>(
            'floatplay://stremio-player-fallback',
            (ev) => {
              this.updateSnapshot(
                (prev) => ({
                  ...prev,
                  stremioPlayerFallback: ev.payload,
                }),
                false,
                { touchDomains: ['stremioFallback'] },
              );
            },
          ),
          listen<AvailableSubtitleDto[]>('floatplay://subtitles', (ev) => {
            this.updateSnapshot(
              (prev) => ({
                ...prev,
                availableSubtitles: Array.isArray(ev.payload) ? ev.payload : [],
              }),
              false,
              { touchDomains: ['subtitles'] },
            );
          }),
          listen<AvailableAudioTrackDto[]>('floatplay://audio-tracks', (ev) => {
            this.updateSnapshot(
              (prev) => ({
                ...prev,
                availableAudioTracks: Array.isArray(ev.payload) ? ev.payload : [],
              }),
              false,
              { touchDomains: ['audioTracks'] },
            );
          }),
          listen<void>('floatplay://open-command-palette', () => {
            this.emitOpenCommandPalette();
          }),
          listen<StremioEpisodeStreamsPartialDto>(
            'floatplay://stremio-episode-streams-partial',
            (ev) => {
              if (ev.payload) {
                this.emitStremioEpisodeStreamsPartial(ev.payload);
              }
            },
          ),
          listen<ResumeEntryDto[]>('floatplay://resumes-changed', (ev) => {
            const list = Array.isArray(ev.payload) ? ev.payload : [];
            this.updateSnapshot(
              (prev) => ({
                ...prev,
                recentResumes: list,
              }),
              false,
              { touchDomains: ['recentResumes'] },
            );
          }),
          listen<QueueStateDto>('floatplay://queue-changed', (ev) => {
            if (!ev.payload) return;
            this.updateSnapshot(
              (prev) => ({
                ...prev,
                queueState: ev.payload,
              }),
              false,
              { touchDomains: ['queue'] },
            );
          }),
          listen<ContextProfilesStateDto>('floatplay://profiles-changed', (ev) => {
            if (!ev.payload) return;
            this.updateSnapshot(
              (prev) => ({
                ...prev,
                contextProfilesState: ev.payload,
                contextProfiles: ev.payload.profiles,
              }),
              false,
              { touchDomains: ['profiles'] },
            );
          }),
          listen<WatchTogetherStateDto>('floatplay://watch-together', (ev) => {
            if (!ev.payload) return;
            this.updateSnapshot(
              (prev) => ({
                ...prev,
                watchTogether: ev.payload,
              }),
              false,
              { touchDomains: ['watchTogether'] },
            );
          }),
        ]),
        this.invokeTauri<PlaybackState>('get_playback_state').then((initial) => {
          if (!canApplyInit() || !initial) return;
          this.updateSnapshot(
            (prev) => {
              if (this.liveDirty.state) return prev;
              const nextState: PlaybackState = {
                ...initial,
                ...(this.liveDirty.timePos
                  ? {
                      timePosSec: prev.state.timePosSec,
                      durationSec:
                        prev.state.durationSec > 0
                          ? prev.state.durationSec
                          : initial.durationSec,
                      bufferedSec:
                        prev.state.bufferedSec !== undefined
                          ? prev.state.bufferedSec
                          : initial.bufferedSec,
                    }
                  : {}),
              };
              if (nextState.holdBoostActive) {
                nextState.effectiveSpeed = computeEffectiveSpeed(
                  nextState,
                  prev.holdBoostMultiplier,
                );
              }
              return { ...prev, mode: 'tauri', state: nextState };
            },
            false,
            { fromInitHydration: true },
          );
        }),
        this.invokeTauri<UserPreferencesDto>('get_user_preferences').then((userPrefs) => {
          if (!canApplyInit() || !userPrefs) return;
          this.updateSnapshot(
            (prev) => {
              if (this.liveDirty.prefs) return prev;
              const nextHold =
                userPrefs.holdBoostMultiplier !== undefined
                  ? clamp(roundTo(userPrefs.holdBoostMultiplier, 2), 1.1, 8.0)
                  : prev.holdBoostMultiplier;
              const nextState = { ...prev.state };
              if (userPrefs.holdBoostMultiplier !== undefined && nextState.holdBoostActive) {
                nextState.effectiveSpeed = computeEffectiveSpeed(nextState, nextHold);
              }
              return {
                ...prev,
                mode: 'tauri',
                state: nextState,
                alwaysOnTop: userPrefs.alwaysOnTop ?? prev.alwaysOnTop,
                holdBoostMultiplier: nextHold,
                skipPrefs: mergeSkipPreferences(prev.skipPrefs, userPrefs.skipPrefs),
                bufferPreset: userPrefs.bufferPreset ?? prev.bufferPreset,
                preferredSubLang: userPrefs.preferredSubLang ?? prev.preferredSubLang,
                systemSubLang: userPrefs.systemSubLang ?? prev.systemSubLang,
                autoRestoreLastMedia:
                  userPrefs.autoRestoreLastMedia ?? prev.autoRestoreLastMedia,
              };
            },
            false,
            { fromInitHydration: true },
          );
        }),
        this.invokeTauri<Bookmark[]>('get_bookmarks').then((bookmarks) => {
          if (!canApplyInit() || !bookmarks) return;
          this.updateSnapshot(
            (prev) => (this.liveDirty.bookmarks ? prev : { ...prev, mode: 'tauri', bookmarks }),
            false,
            { fromInitHydration: true },
          );
        }),
        this.invokeTauri<Record<string, string>>('get_keybinds').then((savedKeybinds) => {
          if (!canApplyInit() || !savedKeybinds) return;
          this.updateSnapshot(
            (prev) =>
              this.liveDirty.keybinds
                ? prev
                : { ...prev, mode: 'tauri', keybinds: mergeKeybinds(savedKeybinds) },
            false,
            { fromInitHydration: true },
          );
        }),
        this.invokeTauri<PlatformCapabilities>('get_platform_capabilities').then((platformCaps) => {
          if (!canApplyInit() || !platformCaps) return;
          this.updateSnapshot(
            (prev) =>
              this.liveDirty.platformCaps
                ? prev
                : { ...prev, mode: 'tauri', platformCapabilities: platformCaps },
            false,
            { fromInitHydration: true },
          );
        }),
        this.invokeTauri<StremioAuthState>('get_stremio_auth_state').then((stremioAuth) => {
          hydratedAuth = stremioAuth;
          authFetchDone = true;
          reconcileStremioInit();
        }),
        this.invokeTauri<StremioUserAddon[]>('list_stremio_addons', { refresh: false }).then(
          (stremioAddons) => {
            if (!canApplyInit() || !stremioAddons) return;
            const hasStreamAddon = stremioAddons.some(
              (a) => a.enabled && a.supportsSeriesStreams,
            );
            this.updateSnapshot(
              (prev) =>
                this.liveDirty.stremioAddons
                  ? prev
                  : {
                      ...prev,
                      mode: 'tauri',
                      stremioAddons,
                      stremioContext: prev.stremioContext
                        ? { ...prev.stremioContext, addonStreamsAvailable: hasStreamAddon }
                        : null,
                    },
              false,
              { fromInitHydration: true },
            );
          },
        ),
        this.invokeTauri<StremioSeriesContext | null>('get_stremio_series_context').then(
          (stremioContext) => {
            hydratedContext = stremioContext;
            reconcileStremioInit();
          },
        ),
        this.invokeTauri<StremioPlayerFallback | null>('get_stremio_player_fallback').then(
          (stremioPlayerFallback) => {
            hydratedFallback = stremioPlayerFallback;
            reconcileStremioInit();
          },
        ),
        this.invokeTauri<AvailableSubtitleDto[]>('get_available_subtitles').then(
          (availableSubtitles) => {
            if (!canApplyInit() || !Array.isArray(availableSubtitles)) return;
            this.updateSnapshot(
              (prev) =>
                this.liveDirty.subtitles
                  ? prev
                  : { ...prev, mode: 'tauri', availableSubtitles },
              false,
              { fromInitHydration: true },
            );
          },
        ),
        this.invokeTauri<AvailableAudioTrackDto[]>('get_available_audio_tracks').then(
          (availableAudioTracks) => {
            if (!canApplyInit() || !Array.isArray(availableAudioTracks)) return;
            this.updateSnapshot(
              (prev) =>
                this.liveDirty.audioTracks
                  ? prev
                  : { ...prev, mode: 'tauri', availableAudioTracks },
              false,
              { fromInitHydration: true },
            );
          },
        ),
        this.invokeTauri<StremioDesktopIntegrationStatus>(
          'get_stremio_desktop_integration',
        ).then((stremioDesktopIntegration) => {
          if (!canApplyInit() || !stremioDesktopIntegration) return;
          this.updateSnapshot(
            (prev) =>
              this.liveDirty.stremioDesktop
                ? prev
                : { ...prev, mode: 'tauri', stremioDesktopIntegration },
            false,
            { fromInitHydration: true },
          );
        }),
        this.invokeTauri<ResumeEntryDto[]>('get_recent_resumes', { limit: 5 }).then(
          (recentResumes) => {
            if (!canApplyInit() || !Array.isArray(recentResumes)) return;
            this.updateSnapshot(
              (prev) =>
                this.liveDirty.recentResumes
                  ? prev
                  : { ...prev, mode: 'tauri', recentResumes },
              false,
              { fromInitHydration: true },
            );
          },
        ),
        this.invokeTauri<QueueStateDto>('get_queue').then((queueState) => {
          if (!canApplyInit() || !queueState) return;
          this.updateSnapshot(
            (prev) =>
              this.liveDirty.queue
                ? prev
                : { ...prev, mode: 'tauri', queueState },
            false,
            { fromInitHydration: true },
          );
        }),
        this.invokeTauri<ContextProfilesStateDto>('list_context_profiles').then(
          (contextProfilesState) => {
            if (!canApplyInit() || !contextProfilesState) return;
            this.updateSnapshot(
              (prev) =>
                this.liveDirty.profiles
                  ? prev
                  : {
                      ...prev,
                      mode: 'tauri',
                      contextProfilesState,
                      contextProfiles: contextProfilesState.profiles,
                    },
              false,
              { fromInitHydration: true },
            );
          },
        ),
        this.invokeTauri<WatchTogetherStateDto>('get_watch_together_state').then(
          (watchTogether) => {
            if (!canApplyInit() || !watchTogether) return;
            this.updateSnapshot(
              (prev) =>
                this.liveDirty.watchTogether
                  ? prev
                  : { ...prev, mode: 'tauri', watchTogether },
              false,
              { fromInitHydration: true },
            );
          },
        ),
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
        this.stateEventSeq += 1;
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
              bufferingReason: undefined,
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
            (seg.source === 'introdb' && this.snapshot.skipPrefs.introDbEnabled) ||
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
    const prevSnapshot = this.snapshot;
    const prevStateSnapshot = {
      idle: prevSnapshot.state.idle,
      loading: prevSnapshot.state.loading,
      buffering: prevSnapshot.state.buffering,
      bufferingPercent: prevSnapshot.state.bufferingPercent,
      bufferingReason: prevSnapshot.state.bufferingReason,
      bufferedSec: prevSnapshot.state.bufferedSec,
      isLive: prevSnapshot.state.isLive,
      media: prevSnapshot.state.media,
      playbackBackend: prevSnapshot.state.playbackBackend,
      timePosSec: prevSnapshot.state.timePosSec,
      durationSec: prevSnapshot.state.durationSec,
      paused: prevSnapshot.state.paused,
      eofReached: prevSnapshot.state.eofReached,
      skipSegments: prevSnapshot.state.skipSegments,
      chapters: prevSnapshot.state.chapters,
    };
    this.updateSnapshot((prev) => ({
      ...prev,
      undoSkipToast: null,
      availableSubtitles: !tauriActive && payload.subtitles
        ? payload.subtitles.map((sub, idx) => ({
            id: `sub-${idx}-${sub.lang}`,
            url: sub.url,
            lang: sub.lang,
            label: sub.label,
            source: sub.source ?? 'external',
            isAuto: false,
            loadedTrackId: null,
          }))
        : [],
      availableAudioTracks: [],
      state: {
        ...prev.state,
        idle: false,
        loading: true,
        buffering: true,
        bufferingPercent: undefined,
        bufferingReason: undefined,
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
        skipSegments: tauriActive ? [] : prev.state.skipSegments,
        chapters: tauriActive ? [] : prev.state.chapters,
        error: null,
      },
    }));

    if (tauriActive) {
      try {
        const next = await this.invokeTauriStrict<PlaybackState>('open_media', {
          payload,
          resolveWithYtdlp,
        });
        if (next) {
          this.updateSnapshot((prev) => ({ ...prev, state: next }));
        }
        return;
      } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        this.updateSnapshot((prev) => ({
          ...prev,
          availableSubtitles: prevSnapshot.availableSubtitles,
          availableAudioTracks: prevSnapshot.availableAudioTracks,
          state: {
            ...prev.state,
            ...prevStateSnapshot,
            error: message,
          },
        }));
        throw err;
      }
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
      stremioPlayerFallback: null,
      availableSubtitles: [],
      availableAudioTracks: [],
      subtitleSearchResult: null,
      subtitleSearchLoading: false,
      state: {
        ...prev.state,
        idle: true,
        loading: false,
        buffering: false,
        bufferingPercent: undefined,
        bufferingReason: undefined,
        isLive: false,
        bufferedSec: 0,
        paused: true,
        timePosSec: 0,
        secondarySubId: null,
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
    const prevPos = this.snapshot.state.timePosSec;
    const prevBuffered = this.snapshot.state.bufferedSec ?? 0;
    const prevSeekState = {
      timePosSec: prevPos,
      eofReached: this.snapshot.state.eofReached,
      buffering: this.snapshot.state.buffering,
      bufferingReason: this.snapshot.state.bufferingReason,
      bufferedSec: prevBuffered,
    };
    const rawTarget = relative ? prevPos + timeSec : timeSec;
    const clamped =
      dur > 0 ? clamp(rawTarget, 0, dur) : Math.max(0, rawTarget);
    const mediaUrl = this.snapshot.state.media?.url?.trim().toLowerCase() ?? '';
    const isFileUrl = mediaUrl.startsWith('file://');
    const outsideBuffer =
      !this.snapshot.state.idle &&
      !isFileUrl &&
      (clamped > prevBuffered + 0.25 ||
        clamped + 5 < prevPos ||
        (prevBuffered <= 0.01 && clamped > 0.5));
    const tauriActive = this.isTauriActive();
    const isLiveBackend = tauriActive || this.snapshot.mode === 'ws';
    const seekSeq = ++this.lastSeekSeq;
    const seqAtStart = this.stateEventSeq;

    if (this.seekFallbackTimer) {
      clearTimeout(this.seekFallbackTimer);
      this.seekFallbackTimer = null;
    }

    if (isLiveBackend) {
      this.updateSnapshot((prev) => ({
        ...prev,
        state: {
          ...prev.state,
          timePosSec: roundTo(clamped, 2),
          eofReached: false,
          ...(outsideBuffer
            ? {
                buffering: true,
                bufferingReason: 'Seeking…',
                bufferedSec: roundTo(clamped, 2),
              }
            : {}),
        },
      }));
    }

    if (tauriActive) {
      try {
        await this.invokeTauriStrict('seek_media', { timeSec, relative });
      } catch {
        if (this.lastSeekSeq === seekSeq && this.stateEventSeq === seqAtStart) {
          this.updateSnapshot((prev) => ({
            ...prev,
            state: {
              ...prev.state,
              ...prevSeekState,
            },
          }));
        }
        return;
      }
      if (!this.disposed && this.lastSeekSeq === seekSeq && this.stateEventSeq === seqAtStart) {
        const timer = setTimeout(() => {
          this.seekFallbackTimer = null;
          if (this.disposed || this.lastSeekSeq !== seekSeq || this.stateEventSeq !== seqAtStart) {
            return;
          }
          void this.invokeTauri<PlaybackState>('get_playback_state').then((refreshed) => {
            if (
              refreshed &&
              !this.disposed &&
              this.lastSeekSeq === seekSeq &&
              this.stateEventSeq === seqAtStart
            ) {
              this.updateSnapshot((prev) => ({ ...prev, state: refreshed }));
            }
          });
        }, 750);
        (timer as unknown as { unref?: () => void })?.unref?.();
        this.seekFallbackTimer = timer;
      }
      return;
    }
    if (this.snapshot.mode === 'ws') {
      this.sendWs({ type: 'seek', timeSec, relative });
      return;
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
    let resolved = clampVideoModifiers(
      mergeVideoModifiers(this.snapshot.state.modifiers, patch),
    );
    if (this.isTauriActive()) {
      const updated = await this.invokeTauri<VideoModifiers>('set_modifiers', {
        modifiers: patch,
      });
      if (updated) {
        resolved = clampVideoModifiers(updated);
      }
    } else {
      this.sendWs({ type: 'setModifiers', modifiers: patch });
    }
    this.updateSnapshot((prev) => {
      const nextState: PlaybackState = {
        ...prev.state,
        modifiers: resolved,
        silenceActive: resolved.silenceSkip.enabled ? prev.state.silenceActive : false,
      };
      nextState.effectiveSpeed = computeEffectiveSpeed(
        nextState,
        prev.holdBoostMultiplier,
      );
      return { ...prev, state: nextState };
    });
  }

  async resetModifiers(): Promise<void> {
    let resolved = createDefaultVideoModifiers();
    if (this.isTauriActive()) {
      const updated = await this.invokeTauri<VideoModifiers>('reset_modifiers');
      if (updated) {
        resolved = clampVideoModifiers(updated);
      }
    } else {
      this.sendWs({ type: 'resetModifiers' });
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      state: {
        ...prev.state,
        modifiers: resolved,
        silenceActive: false,
        holdBoostActive: false,
        effectiveSpeed: resolved.speed,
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

  async refreshRecentResumes(limit = 5): Promise<ResumeEntryDto[]> {
    if (this.isTauriActive()) {
      const entries = await this.invokeTauri<ResumeEntryDto[]>(
        'get_recent_resumes',
        { limit },
      );
      if (Array.isArray(entries)) {
        this.updateSnapshot((prev) => ({ ...prev, recentResumes: entries }));
        return entries;
      }
    }
    return this.snapshot.recentResumes;
  }

  async resumeMedia(
    mediaKey: string,
    restart = false,
  ): Promise<PlaybackState | null> {
    if (!this.isTauriActive()) {
      const entry = this.snapshot.recentResumes.find(
        (item) => item.mediaKey === mediaKey,
      );
      if (!entry) {
        return null;
      }
      await this.openMedia(
        {
          url: entry.url,
          title: entry.title,
          imdbId: entry.imdbId,
          season: entry.season,
          episode: entry.episode,
          startTimeSec: restart ? 0 : entry.timePosSec,
          sourceOrigin: entry.sourceOrigin,
          playbackBackend: entry.playbackBackend,
        },
        Boolean(entry.resolveWithYtdlp),
      );
      return this.snapshot.state;
    }

    this.skippedSegmentIds.clear();
    this.updateSnapshot((prev) => ({
      ...prev,
      undoSkipToast: null,
      availableSubtitles: [],
      availableAudioTracks: [],
      state: {
        ...prev.state,
        idle: false,
        loading: true,
        buffering: true,
        bufferingPercent: undefined,
        bufferingReason: undefined,
        skipSegments: [],
        chapters: [],
        error: null,
      },
    }));

    try {
      const next = await this.invokeTauriStrict<PlaybackState>('resume_media', {
        mediaKey,
        restart,
      });
      if (next) {
        this.updateSnapshot((prev) => ({ ...prev, state: next }));
        return next;
      }
      this.updateSnapshot((prev) => ({
        ...prev,
        state: {
          ...prev.state,
          loading: false,
          buffering: false,
          idle: true,
        },
      }));
      return null;
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      this.updateSnapshot((prev) => ({
        ...prev,
        state: {
          ...prev.state,
          loading: false,
          buffering: false,
          idle: true,
          error: message,
        },
      }));
      return null;
    }
  }

  async removeResume(mediaKey: string): Promise<void> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauri<ResumeEntryDto[]>('remove_resume', {
        mediaKey,
      });
      if (Array.isArray(next)) {
        this.updateSnapshot((prev) => ({ ...prev, recentResumes: next }));
        return;
      }
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      recentResumes: prev.recentResumes.filter((item) => item.mediaKey !== mediaKey),
    }));
  }

  async clearResumes(): Promise<void> {
    if (this.isTauriActive()) {
      await this.invokeTauri('clear_resumes');
    }
    this.updateSnapshot((prev) => ({ ...prev, recentResumes: [] }));
  }

  async setAutoRestoreLastMedia(enabled: boolean): Promise<void> {
    this.updateSnapshot((prev) => ({ ...prev, autoRestoreLastMedia: enabled }));
    if (this.isTauriActive()) {
      const prefs = await this.invokeTauri<UserPreferencesDto>(
        'set_auto_restore_last_media',
        { enabled },
      );
      if (prefs) {
        this.updateSnapshot((prev) => ({
          ...prev,
          alwaysOnTop: prefs.alwaysOnTop ?? prev.alwaysOnTop,
          holdBoostMultiplier:
            prefs.holdBoostMultiplier ?? prev.holdBoostMultiplier,
          skipPrefs: mergeSkipPreferences(prev.skipPrefs, prefs.skipPrefs),
          bufferPreset: prefs.bufferPreset ?? prev.bufferPreset,
          preferredSubLang: prefs.preferredSubLang ?? prev.preferredSubLang,
          systemSubLang: prefs.systemSubLang ?? prev.systemSubLang,
          autoRestoreLastMedia: prefs.autoRestoreLastMedia ?? enabled,
        }));
      }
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
    if (targetOpen && targetTab === 'overlay') {
      void this.ensureGameProcessesLoaded();
    }
  }

  setInspectorTab(tab: InspectorTabId): void {
    this.updateSnapshot((prev) => ({ ...prev, inspectorTab: tab }));
    if (tab === 'overlay') {
      void this.ensureGameProcessesLoaded();
    }
  }

  async selectTrack(trackType: TrackType, trackId: number | null): Promise<void> {
    if (this.isTauriActive()) {
      await this.invokeTauri('select_track', { trackType, trackId });
    } else {
      this.sendWs({ type: 'selectTrack', trackType, trackId });
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      ...(trackType === 'audio' && prev.availableAudioTracks.length > 0
        ? {
            availableAudioTracks: prev.availableAudioTracks.map((item) => ({
              ...item,
              selected: trackId !== null && item.loadedTrackId === trackId,
            })),
          }
        : {}),
      state: {
        ...prev.state,
        tracks: prev.state.tracks.map((tr) =>
          tr.type === trackType ? { ...tr, selected: trackId !== null && tr.id === trackId } : tr,
        ),
      },
    }));
  }

  async addSubtitle(subtitle: SubtitleInput): Promise<void> {
    if (this.isTauriActive()) {
      await this.invokeTauri('add_subtitle', { subtitle });
    } else {
      this.sendWs({ type: 'addSubtitle', subtitle });
    }
    this.updateSnapshot((prev) => {
      const targetLang = (subtitle.lang ?? '').trim().toLowerCase();
      const alreadySynced = prev.state.tracks.some(
        (t) =>
          t.type === 'sub' &&
          t.external &&
          t.selected &&
          t.title === subtitle.label &&
          (t.lang ?? '').trim().toLowerCase() === targetLang,
      );
      if (alreadySynced) {
        return prev;
      }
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
    if (this.isTauriActive()) {
      await this.invokeTauri('skip_segment', { segmentId: segment.id });
    } else {
      await this.seek(toSec, false);
    }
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
    if (this.isTauriActive()) {
      await this.invokeTauri('undo_last_skip');
    } else {
      await this.seek(toast.fromSec, false);
    }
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

  async openCommandPalette(): Promise<void> {
    if (this.isTauriActive()) {
      await this.invokeTauriStrict<void>('open_command_palette');
      return;
    }
    this.emitOpenCommandPalette();
    if (this.broadcast) {
      try {
        this.broadcast.postMessage({ type: 'openCommandPalette' });
      } catch {
        // ignore serialization errors
      }
    }
  }

  async setPreferredSubLang(lang: string): Promise<UserPreferencesDto> {
    const normalized = lang.trim().toLowerCase() || 'system';
    if (this.isTauriActive()) {
      const prefs = await this.invokeTauriStrict<UserPreferencesDto>(
        'set_preferred_sub_lang',
        { lang: normalized },
      );
      if (prefs) {
        this.updateSnapshot((prev) => ({
          ...prev,
          alwaysOnTop: prefs.alwaysOnTop ?? prev.alwaysOnTop,
          holdBoostMultiplier:
            prefs.holdBoostMultiplier ?? prev.holdBoostMultiplier,
          skipPrefs: mergeSkipPreferences(prev.skipPrefs, prefs.skipPrefs),
          bufferPreset: prefs.bufferPreset ?? prev.bufferPreset,
          preferredSubLang: prefs.preferredSubLang ?? normalized,
          systemSubLang: prefs.systemSubLang ?? prev.systemSubLang,
          autoRestoreLastMedia:
            prefs.autoRestoreLastMedia ?? prev.autoRestoreLastMedia,
        }));
        return prefs;
      }
    }

    this.updateSnapshot((prev) => {
      if (normalized === 'off') {
        return {
          ...prev,
          preferredSubLang: normalized,
          state: {
            ...prev.state,
            tracks: prev.state.tracks.map((tr) =>
              tr.type === 'sub' ? { ...tr, selected: false } : tr,
            ),
          },
        };
      }
      return {
        ...prev,
        preferredSubLang: normalized,
      };
    });
    return {
      alwaysOnTop: this.snapshot.alwaysOnTop,
      holdBoostMultiplier: this.snapshot.holdBoostMultiplier,
      skipPrefs: this.snapshot.skipPrefs,
      bufferPreset: this.snapshot.bufferPreset,
      preferredSubLang: this.snapshot.preferredSubLang,
      systemSubLang: this.snapshot.systemSubLang,
      autoRestoreLastMedia: this.snapshot.autoRestoreLastMedia,
    };
  }

  async getAvailableSubtitles(): Promise<AvailableSubtitleDto[]> {
    if (this.isTauriActive()) {
      const list = await this.invokeTauri<AvailableSubtitleDto[]>(
        'get_available_subtitles',
      );
      if (Array.isArray(list)) {
        this.updateSnapshot((prev) => ({
          ...prev,
          availableSubtitles: list,
        }));
        return list;
      }
    }
    return this.snapshot.availableSubtitles;
  }

  async loadAvailableSubtitle(subId: string): Promise<PlaybackState> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<PlaybackState>(
        'load_available_subtitle',
        { subId },
      );
      if (next) {
        this.updateSnapshot((prev) => ({
          ...prev,
          state: next,
        }));
        return next;
      }
      return this.snapshot.state;
    }

    const sub = this.snapshot.availableSubtitles.find((item) => item.id === subId);
    if (!sub) {
      return this.snapshot.state;
    }

    this.updateSnapshot((prev) => {
      const existingTrack =
        sub.loadedTrackId != null
          ? prev.state.tracks.find(
              (tr) => tr.type === 'sub' && tr.id === sub.loadedTrackId,
            )
          : undefined;
      const targetTrackId =
        existingTrack?.id ??
        prev.state.tracks.reduce((max, t) => Math.max(max, t.id), 0) + 1;
      const nextTracks = prev.state.tracks.map((tr) =>
        tr.type === 'sub'
          ? { ...tr, selected: tr.id === targetTrackId }
          : tr,
      );
      if (!existingTrack) {
        nextTracks.push({
          id: targetTrackId,
          type: 'sub',
          title: sub.label,
          lang: sub.lang,
          external: true,
          selected: true,
        });
      }
      return {
        ...prev,
        availableSubtitles: prev.availableSubtitles.map((item) =>
          item.id === subId ? { ...item, loadedTrackId: targetTrackId } : item,
        ),
        state: {
          ...prev.state,
          tracks: nextTracks,
        },
      };
    });
    return this.snapshot.state;
  }

  async getAvailableAudioTracks(): Promise<AvailableAudioTrackDto[]> {
    if (this.isTauriActive()) {
      const list = await this.invokeTauri<AvailableAudioTrackDto[]>(
        'get_available_audio_tracks',
      );
      if (Array.isArray(list)) {
        this.updateSnapshot((prev) => ({
          ...prev,
          availableAudioTracks: list,
        }));
        return list;
      }
    }
    return this.snapshot.availableAudioTracks;
  }

  async loadAvailableAudioTrack(audioId: string): Promise<PlaybackState> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<PlaybackState>(
        'load_available_audio_track',
        { audioId },
      );
      if (next) {
        this.updateSnapshot((prev) => ({
          ...prev,
          state: next,
        }));
        return next;
      }
      return this.snapshot.state;
    }

    const audio = this.snapshot.availableAudioTracks.find((item) => item.id === audioId);
    if (!audio) {
      return this.snapshot.state;
    }

    this.updateSnapshot((prev) => {
      const existingTrack =
        audio.loadedTrackId != null
          ? prev.state.tracks.find(
              (tr) => tr.type === 'audio' && tr.id === audio.loadedTrackId,
            )
          : undefined;
      const targetTrackId =
        existingTrack?.id ??
        prev.state.tracks.reduce((max, t) => Math.max(max, t.id), 0) + 1;
      const nextTracks = prev.state.tracks.map((tr) =>
        tr.type === 'audio'
          ? { ...tr, selected: tr.id === targetTrackId }
          : tr,
      );
      if (!existingTrack) {
        nextTracks.push({
          id: targetTrackId,
          type: 'audio',
          title: audio.label,
          lang: audio.lang,
          codec: audio.codec,
          external: true,
          selected: true,
        });
      }
      return {
        ...prev,
        availableAudioTracks: prev.availableAudioTracks.map((item) =>
          item.id === audioId
            ? { ...item, loadedTrackId: targetTrackId, selected: true }
            : { ...item, selected: false },
        ),
        state: {
          ...prev.state,
          tracks: nextTracks,
        },
      };
    });
    return this.snapshot.state;
  }

  async searchOpenSubtitles(
    query?: string,
    lang?: string,
  ): Promise<OpenSubtitlesCandidate[]> {
    const effectiveLang = resolveEffectiveSubLang(
      this.snapshot.preferredSubLang,
      this.snapshot.systemSubLang,
      lang,
    );
    this.updateSnapshot((prev) => ({ ...prev, openSubtitlesLoading: true }));
    if (this.isTauriActive()) {
      const results = await this.invokeTauri<OpenSubtitlesCandidate[]>(
        'search_opensubtitles',
        {
          query,
          lang: effectiveLang,
          imdbId: this.snapshot.state.media?.imdbId,
        },
      );
      if (Array.isArray(results)) {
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
        lang: effectiveLang,
        label: `${effectiveLang.toUpperCase()} · Verified Hash Match`,
        url: 'https://opensubtitles.example.org/subtitles/hash-match.srt',
        downloads: 18420,
        hashMatched: true,
      },
      {
        id: 'os-rel-2',
        title: `${mediaTitle} [WEB-DL 1080p]`,
        lang: effectiveLang,
        label: `${effectiveLang.toUpperCase()} · WEB-DL Sync`,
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

  private buildDemoStremioAddons(customAddonUrls: readonly string[]): StremioUserAddon[] {
    const base = createDemoStremioAddons();
    const seen = new Set(base.map((a) => normalizeStremioAddonId(a.id)));
    const merged: StremioUserAddon[] = base.map((addon) => {
      const id = normalizeStremioAddonId(addon.id);
      return {
        ...addon,
        id,
        enabled: !this.disabledDemoAddonIds.has(id),
      };
    });

    for (const rawUrl of customAddonUrls) {
      const trimmed = rawUrl.trim();
      if (!trimmed) continue;
      const id = normalizeStremioAddonId(trimmed);
      if (seen.has(id)) continue;
      seen.add(id);
      let displayName = trimmed;
      try {
        displayName = new URL(trimmed).hostname;
      } catch {
        displayName = id;
      }
      merged.push({
        id,
        manifestId: `custom.${displayName}`,
        name: displayName,
        description: 'Custom Stremio addon',
        logo: null,
        transportUrl: trimmed,
        source: 'custom',
        enabled: !this.disabledDemoAddonIds.has(id),
        supportsSeriesStreams: true,
      });
    }
    return merged;
  }

  private buildDemoStreamsForAddon(
    addon: StremioUserAddon,
    imdbId: string,
    season: number,
    episode: number,
  ): StremioAddonStream[] {
    const sPad = String(season).padStart(2, '0');
    const ePad = String(episode).padStart(2, '0');
    const makeStream = (
      raw: Omit<StremioAddonStream, 'addonId' | 'addonName' | 'playerSignature' | 'streamKey'> & {
        playerSignature?: string | null;
      },
    ): StremioAddonStream => {
      const base = {
        ...raw,
        addonId: addon.id,
        addonName: addon.name,
        playerSignature:
          raw.playerSignature ??
          computeStremioPlayerSignature(raw.name, raw.title),
      };
      return {
        ...base,
        streamKey: computeStremioStreamKey(base),
      };
    };

    if (addon.id === 'https://torrentio.strem.fun') {
      return [
        makeStream({
          name: 'Torrentio 1080p',
          title: `${imdbId} S${sPad}E${ePad} 1080p WEB-DL x265-NTb\n👤 142 · 💾 840 MB`,
          infoHash: 'demo-addon-hash-1080p',
          fileIdx: 0,
          bingeGroup: `torrentio-${imdbId}-1080p`,
          filename: `${imdbId}.S${sPad}E${ePad}.1080p.WEB-DL.x265-NTb.mkv`,
        }),
        makeStream({
          name: 'Torrentio 720p',
          title: `${imdbId} S${sPad}E${ePad} 720p WEB-DL x264-FLUX\n👤 88 · 💾 420 MB`,
          infoHash: 'demo-addon-hash-720p',
          fileIdx: 0,
          bingeGroup: `torrentio-${imdbId}-720p`,
          filename: `${imdbId}.S${sPad}E${ePad}.720p.WEB-DL.x264-FLUX.mkv`,
        }),
      ];
    }

    if (addon.id === 'https://mediafusion.elfhosted.com') {
      const list: StremioAddonStream[] = [
        makeStream({
          name: 'MediaFusion Direct',
          title: `Direct HTTP Stream · S${sPad}E${ePad} 1080p`,
          url: `https://streams.example.org/stremio/${imdbId}/${season}/${episode}/1080p.mp4`,
          bingeGroup: `mediafusion-${imdbId}-direct`,
          filename: `${imdbId}.S${sPad}E${ePad}.1080p.mp4`,
        }),
      ];
      if (episode <= 4) {
        list.push(
          makeStream({
            name: 'MediaFusion 4K HDR',
            title: `Direct HTTP 4K · S${sPad}E${ePad} 2160p HDR`,
            url: `https://streams.example.org/stremio/${imdbId}/${season}/${episode}/2160p.mp4`,
            bingeGroup: `mediafusion-${imdbId}-4k`,
            filename: `${imdbId}.S${sPad}E${ePad}.2160p.HDR.mp4`,
          }),
        );
      }
      return list;
    }

    return [
      makeStream({
        name: `${addon.name} 1080p`,
        title: `${addon.name} Stream · S${sPad}E${ePad} 1080p`,
        url: `${addon.id}/stream/${imdbId}/${season}/${episode}.mp4`,
        bingeGroup: `${addon.id}-${imdbId}-1080p`,
      }),
    ];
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
    const nextAddons = this.buildDemoStremioAddons(nextAuth.customAddons ?? []);
    const hasStreamAddon = nextAddons.some((a) => a.enabled && a.supportsSeriesStreams);
    const shouldSeedContext =
      this.options.seedDemoMedia ||
      Boolean(!this.snapshot.state.idle && this.snapshot.state.media?.imdbId);
    const nextContext =
      this.snapshot.stremioContext ??
      (shouldSeedContext
        ? { ...createDemoStremioContext(), addonStreamsAvailable: hasStreamAddon }
        : null);

    this.updateSnapshot((prev) => ({
      ...prev,
      stremioAuth: nextAuth,
      stremioAddons: nextAddons,
      stremioContext: nextContext,
      stremioPlayerFallback: null,
    }));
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
    const nextAddons = this.buildDemoStremioAddons(nextAuth.customAddons ?? []);
    const hasStreamAddon = nextAddons.some((a) => a.enabled && a.supportsSeriesStreams);
    const shouldSeedContext =
      this.options.seedDemoMedia ||
      Boolean(!this.snapshot.state.idle && this.snapshot.state.media?.imdbId);
    const nextContext =
      this.snapshot.stremioContext ??
      (shouldSeedContext
        ? { ...createDemoStremioContext(), addonStreamsAvailable: hasStreamAddon }
        : null);

    this.updateSnapshot((prev) => ({
      ...prev,
      stremioAuth: nextAuth,
      stremioAddons: nextAddons,
      stremioContext: nextContext,
      stremioPlayerFallback: null,
    }));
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
        this.updateSnapshot((prev) => ({
          ...prev,
          stremioAuth: auth,
          stremioAddons: [],
          stremioContext: null,
          stremioPlayerFallback: null,
        }));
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
    this.updateSnapshot((prev) => ({
      ...prev,
      stremioAuth: nextAuth,
      stremioAddons: [],
      stremioContext: null,
      stremioPlayerFallback: null,
    }));
    return nextAuth;
  }

  async listStremioAddons(refresh = false): Promise<StremioUserAddon[]> {
    if (this.isTauriActive()) {
      const addons = await this.invokeTauriStrict<StremioUserAddon[]>(
        'list_stremio_addons',
        { refresh },
      );
      const hasStreamAddon = addons.some((a) => a.enabled && a.supportsSeriesStreams);
      this.updateSnapshot((prev) => ({
        ...prev,
        stremioAddons: addons,
        stremioContext: prev.stremioContext
          ? { ...prev.stremioContext, addonStreamsAvailable: hasStreamAddon }
          : null,
      }));
      return addons;
    }

    if (!this.snapshot.stremioAuth.connected) {
      this.updateSnapshot((prev) => ({ ...prev, stremioAddons: [] }));
      return [];
    }

    const addons = this.buildDemoStremioAddons(
      this.snapshot.stremioAuth.customAddons ?? [],
    );
    const hasStreamAddon = addons.some((a) => a.enabled && a.supportsSeriesStreams);
    this.updateSnapshot((prev) => ({
      ...prev,
      stremioAddons: addons,
      stremioContext: prev.stremioContext
        ? { ...prev.stremioContext, addonStreamsAvailable: hasStreamAddon }
        : null,
    }));
    return addons;
  }

  async setStremioAddonEnabled(
    addonId: string,
    enabled: boolean,
  ): Promise<StremioUserAddon[]> {
    if (this.isTauriActive()) {
      const addons = await this.invokeTauriStrict<StremioUserAddon[]>(
        'set_stremio_addon_enabled',
        { addonId, enabled },
      );
      const hasStreamAddon = addons.some((a) => a.enabled && a.supportsSeriesStreams);
      this.updateSnapshot((prev) => ({
        ...prev,
        stremioAddons: addons,
        stremioContext: prev.stremioContext
          ? { ...prev.stremioContext, addonStreamsAvailable: hasStreamAddon }
          : null,
      }));
      return addons;
    }

    const canonicalId = normalizeStremioAddonId(addonId);
    if (enabled) {
      this.disabledDemoAddonIds.delete(canonicalId);
    } else {
      this.disabledDemoAddonIds.add(canonicalId);
    }

    const nextAddons = this.snapshot.stremioAddons.map((addon) =>
      normalizeStremioAddonId(addon.id) === canonicalId
        ? { ...addon, enabled }
        : addon,
    );
    const hasStreamAddon = nextAddons.some((a) => a.enabled && a.supportsSeriesStreams);
    this.updateSnapshot((prev) => ({
      ...prev,
      stremioAddons: nextAddons,
      stremioContext: prev.stremioContext
        ? { ...prev.stremioContext, addonStreamsAvailable: hasStreamAddon }
        : null,
    }));
    return nextAddons;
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
    const nextAddons = nextAuth.connected
      ? this.buildDemoStremioAddons(customAddons)
      : [];
    const hasStreamAddon = nextAddons.some((a) => a.enabled && a.supportsSeriesStreams);
    this.updateSnapshot((prev) => ({
      ...prev,
      stremioAuth: nextAuth,
      stremioAddons: nextAddons,
      stremioContext: prev.stremioContext
        ? { ...prev.stremioContext, addonStreamsAvailable: hasStreamAddon }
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
    const nextAddons = nextAuth.connected
      ? this.buildDemoStremioAddons(customAddons)
      : [];
    const hasStreamAddon = nextAddons.some((a) => a.enabled && a.supportsSeriesStreams);
    this.updateSnapshot((prev) => ({
      ...prev,
      stremioAuth: nextAuth,
      stremioAddons: nextAddons,
      stremioContext: prev.stremioContext
        ? { ...prev.stremioContext, addonStreamsAvailable: hasStreamAddon }
        : null,
    }));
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

  async getStremioPlayerFallback(): Promise<StremioPlayerFallback | null> {
    if (this.isTauriActive()) {
      const fallback = await this.invokeTauri<StremioPlayerFallback | null>(
        'get_stremio_player_fallback',
      );
      this.updateSnapshot((prev) => ({ ...prev, stremioPlayerFallback: fallback }));
      return fallback;
    }
    return this.snapshot.stremioPlayerFallback;
  }

  async dismissStremioPlayerFallback(): Promise<void> {
    if (this.isTauriActive()) {
      await this.invokeTauri('dismiss_stremio_player_fallback');
    }
    this.updateSnapshot((prev) => ({ ...prev, stremioPlayerFallback: null }));
  }

  async clearStremioActivePlayer(): Promise<StremioSeriesContext | null> {
    if (this.isTauriActive()) {
      const ctx = await this.invokeTauri<StremioSeriesContext | null>(
        'clear_stremio_active_player',
      );
      this.updateSnapshot((prev) => ({
        ...prev,
        stremioContext:
          ctx !== null
            ? ctx
            : prev.stremioContext
              ? {
                  ...prev.stremioContext,
                  activePlayer: null,
                  activeBingeGroup: null,
                }
              : null,
      }));
      return this.snapshot.stremioContext;
    }

    this.updateSnapshot((prev) => ({
      ...prev,
      stremioContext: prev.stremioContext
        ? {
            ...prev.stremioContext,
            activePlayer: null,
            activeBingeGroup: null,
          }
        : null,
    }));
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
      const prevSubs = this.snapshot.availableSubtitles;
      const prevAudio = this.snapshot.availableAudioTracks;
      const clearedSubs: AvailableSubtitleDto[] = [];
      const clearedAudio: AvailableAudioTrackDto[] = [];
      this.updateSnapshot((prev) => ({
        ...prev,
        availableSubtitles: clearedSubs,
        availableAudioTracks: clearedAudio,
      }));
      let next: PlaybackState;
      try {
        next = await this.invokeTauriStrict<PlaybackState>('play_stremio_local_episode', {
          infoHash,
          fileIndex,
          title,
          imdbId,
          season,
          episode,
        });
      } catch (err) {
        this.updateSnapshot((prev) => ({
          ...prev,
          ...(prev.availableSubtitles === clearedSubs
            ? { availableSubtitles: prevSubs }
            : {}),
          ...(prev.availableAudioTracks === clearedAudio
            ? { availableAudioTracks: prevAudio }
            : {}),
        }));
        throw err;
      }
      this.updateSnapshot((prev) => ({
        ...prev,
        state: next,
        undoSkipToast: null,
        stremioPlayerFallback: null,
        stremioContext: prev.stremioContext
          ? {
              ...prev.stremioContext,
              activeInfoHash: infoHash,
              activeFileIndex: fileIndex,
              activeSeason: season,
              activeEpisode: episode,
              activePlayer: null,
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
      loading: false,
      buffering: false,
      bufferingPercent: undefined,
      bufferingReason: undefined,
      isLive: false,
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
      undoSkipToast: null,
      stremioPlayerFallback: null,
      availableSubtitles: [],
      availableAudioTracks: [],
      stremioContext: prev.stremioContext
        ? {
            ...prev.stremioContext,
            activeInfoHash: infoHash,
            activeFileIndex: fileIndex,
            activeSeason: season,
            activeEpisode: episode,
            activePlayer: null,
            episodes: prev.stremioContext.episodes.map((ep) => ({
              ...ep,
              isCurrent: ep.season === season && ep.episode === episode,
            })),
          }
        : null,
    }));
    return nextState;
  }

  async getStremioDesktopIntegration(): Promise<StremioDesktopIntegrationStatus> {
    if (this.isTauriActive()) {
      const status = await this.invokeTauri<StremioDesktopIntegrationStatus>(
        'get_stremio_desktop_integration',
      );
      if (status) {
        this.updateSnapshot((prev) => ({
          ...prev,
          stremioDesktopIntegration: status,
        }));
        return status;
      }
    }

    const fallback: StremioDesktopIntegrationStatus =
      this.snapshot.stremioDesktopIntegration ?? {
        stremioInstalled: false,
        serverJsPaths: [],
        installed: false,
        m3uAssociated: false,
        needsStremioRestart: false,
        message: 'Stremio Desktop integration is available in the desktop app.',
      };
    this.updateSnapshot((prev) => ({
      ...prev,
      stremioDesktopIntegration: fallback,
    }));
    return fallback;
  }

  async installStremioDesktopIntegration(): Promise<StremioDesktopIntegrationStatus> {
    if (this.isTauriActive()) {
      const status = await this.invokeTauriStrict<StremioDesktopIntegrationStatus>(
        'install_stremio_desktop_integration',
      );
      this.updateSnapshot((prev) => ({
        ...prev,
        stremioDesktopIntegration: status,
      }));
      return status;
    }

    const demoInstalled: StremioDesktopIntegrationStatus = {
      stremioInstalled: true,
      serverJsPaths: ['demo/stremio/server.js'],
      installed: true,
      m3uAssociated: true,
      needsStremioRestart: true,
      message: 'Added "Watch in FloatPlay" to Stremio Desktop (demo).',
    };
    this.updateSnapshot((prev) => ({
      ...prev,
      stremioDesktopIntegration: demoInstalled,
    }));
    return demoInstalled;
  }

  async uninstallStremioDesktopIntegration(): Promise<StremioDesktopIntegrationStatus> {
    if (this.isTauriActive()) {
      const status = await this.invokeTauriStrict<StremioDesktopIntegrationStatus>(
        'uninstall_stremio_desktop_integration',
      );
      this.updateSnapshot((prev) => ({
        ...prev,
        stremioDesktopIntegration: status,
      }));
      return status;
    }

    const demoRemoved: StremioDesktopIntegrationStatus = {
      stremioInstalled: true,
      serverJsPaths: ['demo/stremio/server.js'],
      installed: false,
      m3uAssociated: false,
      needsStremioRestart: true,
      message: 'Removed "Watch in FloatPlay" from Stremio Desktop (demo).',
    };
    this.updateSnapshot((prev) => ({
      ...prev,
      stremioDesktopIntegration: demoRemoved,
    }));
    return demoRemoved;
  }

  async openWindowsDefaultApps(): Promise<void> {
    if (this.isTauriActive()) {
      await this.invokeTauriStrict<void>('open_windows_default_apps');
    }
  }

  async fetchStremioEpisodeStreams(
    imdbId: string,
    season: number,
    episode: number,
    addonIds?: string[],
    forceRefresh?: boolean,
    mediaType?: 'series' | 'movie',
  ): Promise<StremioEpisodeStreamsResponse> {
    if (this.isTauriActive()) {
      const args: Record<string, unknown> = { imdbId, season, episode };
      if (addonIds && addonIds.length > 0) {
        args.addonIds = addonIds;
      }
      if (forceRefresh !== undefined) {
        args.forceRefresh = forceRefresh;
      }
      if (mediaType !== undefined) {
        args.mediaType = mediaType;
      }
      return await this.invokeTauriStrict<StremioEpisodeStreamsResponse>(
        'fetch_stremio_episode_streams',
        args,
      );
    }

    if (!this.snapshot.stremioAuth.connected) {
      throw new Error('Sign in to Stremio to load episode streams.');
    }

    const isMovie = mediaType === 'movie';
    const requestedIds =
      addonIds && addonIds.length > 0
        ? new Set(addonIds.map((id) => normalizeStremioAddonId(id)))
        : null;
    const targetAddons = this.snapshot.stremioAddons.filter((addon) => {
      const supports = isMovie
        ? (addon.supportsMovieStreams ?? addon.supportsSeriesStreams)
        : addon.supportsSeriesStreams;
      if (!supports) return false;
      if (requestedIds) {
        return requestedIds.has(normalizeStremioAddonId(addon.id));
      }
      return addon.enabled;
    });

    const streams: StremioAddonStream[] = [];
    for (const addon of targetAddons) {
      streams.push(...this.buildDemoStreamsForAddon(addon, imdbId, season, episode));
    }

    this.emitStremioEpisodeStreamsPartial({
      imdbId,
      season,
      episode,
      streams,
      queriedAddons: targetAddons.length,
      totalAddons: targetAddons.length,
      done: true,
      errors: [],
    });

    return {
      imdbId,
      season,
      episode,
      streams,
      queriedAddons: targetAddons.length,
      errors: [],
    };
  }

  async playStremioAddonStream(
    stream: StremioAddonStream,
    imdbId: string,
    season: number,
    episode: number,
    title: string,
    mediaType?: 'series' | 'movie',
  ): Promise<PlaybackState> {
    const activePlayer = createStremioPlayerPreference(stream);
    const isMovie = mediaType === 'movie';
    if (this.isTauriActive()) {
      const prevSubs = this.snapshot.availableSubtitles;
      const prevAudio = this.snapshot.availableAudioTracks;
      const clearedSubs: AvailableSubtitleDto[] = [];
      const clearedAudio: AvailableAudioTrackDto[] = [];
      this.updateSnapshot((prev) => ({
        ...prev,
        availableSubtitles: clearedSubs,
        availableAudioTracks: clearedAudio,
      }));
      const args: Record<string, unknown> = {
        stream,
        imdbId,
        season,
        episode,
        title,
      };
      if (mediaType !== undefined) {
        args.mediaType = mediaType;
      }
      let next: PlaybackState;
      try {
        next = await this.invokeTauriStrict<PlaybackState>('play_stremio_addon_stream', args);
      } catch (err) {
        this.updateSnapshot((prev) => ({
          ...prev,
          ...(prev.availableSubtitles === clearedSubs
            ? { availableSubtitles: prevSubs }
            : {}),
          ...(prev.availableAudioTracks === clearedAudio
            ? { availableAudioTracks: prevAudio }
            : {}),
        }));
        throw err;
      }
      this.updateSnapshot((prev) => ({
        ...prev,
        state: next,
        undoSkipToast: null,
        stremioPlayerFallback: null,
        stremioContext: prev.stremioContext
          ? {
              ...prev.stremioContext,
              activeInfoHash: stream.infoHash ?? null,
              activeFileIndex: stream.fileIdx ?? null,
              activeSeason: isMovie ? null : season,
              activeEpisode: isMovie ? null : episode,
              activeBingeGroup: stream.bingeGroup ?? null,
              activePlayer,
              episodes: isMovie
                ? prev.stremioContext.episodes
                : prev.stremioContext.episodes.map((ep) => ({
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
      loading: false,
      buffering: false,
      bufferingPercent: undefined,
      bufferingReason: undefined,
      isLive: false,
      paused: false,
      eofReached: false,
      timePosSec: 0,
      error: null,
      media: {
        ...(this.snapshot.state.media ?? { url }),
        url,
        title,
        imdbId,
        season: isMovie ? undefined : season,
        episode: isMovie ? undefined : episode,
        sourceOrigin: 'stremio-addon',
      },
    };
    this.updateSnapshot((prev) => ({
      ...prev,
      state: nextState,
      undoSkipToast: null,
      stremioPlayerFallback: null,
      availableSubtitles: [],
      availableAudioTracks: [],
      stremioContext: prev.stremioContext
        ? {
            ...prev.stremioContext,
            activeInfoHash: stream.infoHash ?? null,
            activeFileIndex: stream.fileIdx ?? null,
            activeSeason: isMovie ? null : season,
            activeEpisode: isMovie ? null : episode,
            activeBingeGroup: stream.bingeGroup ?? null,
            activePlayer,
            episodes: isMovie
              ? prev.stremioContext.episodes
              : prev.stremioContext.episodes.map((ep) => ({
                  ...ep,
                  isCurrent: ep.season === season && ep.episode === episode,
                })),
          }
        : null,
    }));
    return nextState;
  }

  async playNextStremioEpisode(): Promise<NextStremioEpisodeResult> {
    if (this.isTauriActive()) {
      const prevSubs = this.snapshot.availableSubtitles;
      const prevAudio = this.snapshot.availableAudioTracks;
      const res = await this.invokeTauriStrict<NextStremioEpisodeResult>(
        'play_next_stremio_episode',
      );
      if (res.fallback !== undefined || res.switched) {
        this.updateSnapshot((prev) => ({
          ...prev,
          ...(res.fallback !== undefined
            ? { stremioPlayerFallback: res.fallback ?? null }
            : res.switched
              ? { stremioPlayerFallback: null }
              : {}),
          ...(res.switched && prev.availableSubtitles === prevSubs
            ? { availableSubtitles: [] }
            : {}),
          ...(res.switched && prev.availableAudioTracks === prevAudio
            ? { availableAudioTracks: [] }
            : {}),
        }));
      }
      return res;
    }

    if (!this.snapshot.stremioAuth.connected || !this.snapshot.stremioContext) {
      return {
        switched: false,
        nextEpisode: null,
        fallback: null,
        message: 'Sign in to Stremio with an active series to play the next episode.',
      };
    }

    const ctx = this.snapshot.stremioContext;
    const nextEp = findNextStremioEpisode(ctx);
    if (!nextEp) {
      return {
        switched: false,
        nextEpisode: null,
        fallback: null,
        message: 'No next episode available in series.',
      };
    }

    const sPad = String(nextEp.season).padStart(2, '0');
    const ePad = String(nextEp.episode).padStart(2, '0');
    const epTitle = `${ctx.seriesTitle} · S${sPad}E${ePad} — ${nextEp.title}`;
    const hasDisabledAddons = this.snapshot.stremioAddons.some(
      (a) => a.supportsSeriesStreams && !a.enabled,
    );

    const activePlayer = ctx.activePlayer ?? null;

    if (activePlayer) {
      const lockedAddonId = normalizeStremioAddonId(activePlayer.addonId);
      const lockedAddon = this.snapshot.stremioAddons.find(
        (a) => normalizeStremioAddonId(a.id) === lockedAddonId,
      );
      const failedPlayerLabel =
        activePlayer.streamName ??
        activePlayer.playerSignature ??
        activePlayer.addonName;

      const streamsResp = await this.fetchStremioEpisodeStreams(
        ctx.imdbId,
        nextEp.season,
        nextEp.episode,
      );

      if (!lockedAddon || !lockedAddon.enabled) {
        const fallback: StremioPlayerFallback = {
          imdbId: ctx.imdbId,
          season: nextEp.season,
          episode: nextEp.episode,
          episodeTitle: nextEp.title,
          reasonKind: 'addon_disabled',
          message: `${activePlayer.addonName} is currently disabled for S${sPad}E${ePad}. Re-enable ${activePlayer.addonName} or choose a player from another addon.`,
          failedAddonId: activePlayer.addonId,
          failedAddonName: activePlayer.addonName,
          failedPlayerLabel,
          sameAddonStreams: [],
          otherAddonStreams: streamsResp.streams,
          hasDisabledAddons: true,
        };
        this.updateSnapshot((prev) => ({
          ...prev,
          stremioPlayerFallback: fallback,
        }));
        return {
          switched: false,
          nextEpisode: nextEp,
          fallback,
          message: fallback.message,
        };
      }

      const matched = matchStremioPlayerPath(
        streamsResp.streams,
        activePlayer,
        ctx.activeInfoHash,
      );
      if (matched) {
        await this.playStremioAddonStream(
          matched,
          ctx.imdbId,
          nextEp.season,
          nextEp.episode,
          epTitle,
        );
        return {
          switched: true,
          nextEpisode: nextEp,
          fallback: null,
          message: null,
        };
      }

      const sameAddonStreams = streamsResp.streams.filter(
        (s) => normalizeStremioAddonId(s.addonId) === lockedAddonId,
      );
      const otherAddonStreams = streamsResp.streams.filter(
        (s) => normalizeStremioAddonId(s.addonId) !== lockedAddonId,
      );
      const reasonKind: StremioPlayerFallbackReason =
        streamsResp.streams.length === 0 ? 'no_streams_found' : 'path_not_found';
      const message =
        sameAddonStreams.length > 0
          ? `"${failedPlayerLabel}" from ${activePlayer.addonName} isn't available for S${sPad}E${ePad}. Try another player from ${activePlayer.addonName} or switch addons.`
          : otherAddonStreams.length > 0
            ? `${activePlayer.addonName} has no matching player for S${sPad}E${ePad}. Switch to a different addon.`
            : `No streams found from enabled addons for S${sPad}E${ePad}.`;
      const fallback: StremioPlayerFallback = {
        imdbId: ctx.imdbId,
        season: nextEp.season,
        episode: nextEp.episode,
        episodeTitle: nextEp.title,
        reasonKind,
        message,
        failedAddonId: activePlayer.addonId,
        failedAddonName: activePlayer.addonName,
        failedPlayerLabel,
        sameAddonStreams,
        otherAddonStreams,
        hasDisabledAddons,
      };
      this.updateSnapshot((prev) => ({
        ...prev,
        stremioPlayerFallback: fallback,
      }));
      return {
        switched: false,
        nextEpisode: nextEp,
        fallback,
        message: fallback.message,
      };
    }

    // No locked player yet: use local torrent file if available, otherwise auto-pick best from enabled addons & lock.
    if (nextEp.localFileIndex != null && ctx.activeInfoHash) {
      await this.playStremioLocalEpisode(
        ctx.activeInfoHash,
        nextEp.localFileIndex,
        epTitle,
        ctx.imdbId,
        nextEp.season,
        nextEp.episode,
      );
      return {
        switched: true,
        nextEpisode: nextEp,
        fallback: null,
        message: null,
      };
    }

    try {
      const streamsResp = await this.fetchStremioEpisodeStreams(
        ctx.imdbId,
        nextEp.season,
        nextEp.episode,
      );
      const best = pickBestStremioAddonStream(
        streamsResp.streams,
        ctx.activeBingeGroup,
      );
      if (!best) {
        const fallback: StremioPlayerFallback = {
          imdbId: ctx.imdbId,
          season: nextEp.season,
          episode: nextEp.episode,
          episodeTitle: nextEp.title,
          reasonKind: 'no_streams_found',
          message: `No streams found from enabled addons for S${sPad}E${ePad}.`,
          failedAddonId: null,
          failedAddonName: null,
          failedPlayerLabel: null,
          sameAddonStreams: [],
          otherAddonStreams: [],
          hasDisabledAddons,
        };
        this.updateSnapshot((prev) => ({
          ...prev,
          stremioPlayerFallback: fallback,
        }));
        return {
          switched: false,
          nextEpisode: nextEp,
          fallback,
          message: fallback.message,
        };
      }
      await this.playStremioAddonStream(
        best,
        ctx.imdbId,
        nextEp.season,
        nextEp.episode,
        epTitle,
      );
      return {
        switched: true,
        nextEpisode: nextEp,
        fallback: null,
        message: null,
      };
    } catch (err) {
      return {
        switched: false,
        nextEpisode: nextEp,
        fallback: null,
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

  // -------------------------------------------------------------------------
  // Feature 1: Dual Subtitles, Drag-Drop Local Subtitles, & Dialogue Search
  // -------------------------------------------------------------------------

  async selectSecondarySubtitle(trackId: number | null): Promise<void> {
    if (this.isTauriActive()) {
      await this.invokeTauriStrict('select_secondary_subtitle', { trackId });
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      state: {
        ...prev.state,
        secondarySubId: trackId,
        // Keep primary/secondary mutually exclusive when selecting the same ID
        tracks:
          trackId !== null
            ? prev.state.tracks.map((tr) =>
                tr.type === 'sub' && tr.id === trackId && tr.selected
                  ? { ...tr, selected: false }
                  : tr,
              )
            : prev.state.tracks,
      },
    }));
  }

  async loadAvailableSecondarySubtitle(subId: string): Promise<PlaybackState> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<PlaybackState>(
        'load_available_secondary_subtitle',
        { subId },
      );
      this.updateSnapshot((prev) => ({ ...prev, state: next }));
      return next;
    }

    const entry = this.snapshot.availableSubtitles.find((s) => s.id === subId);
    if (!entry) {
      throw new Error(`Subtitle not found: ${subId}`);
    }
    let nextId = entry.loadedTrackId ?? null;
    this.updateSnapshot((prev) => {
      let tracks = prev.state.tracks;
      if (nextId === null) {
        nextId = prev.state.tracks.reduce((max, t) => Math.max(max, t.id), 0) + 1;
        tracks = [
          ...tracks,
          {
            id: nextId,
            type: 'sub',
            title: entry.label,
            lang: entry.lang,
            external: true,
            selected: false,
          },
        ];
      }
      return {
        ...prev,
        availableSubtitles: prev.availableSubtitles.map((s) =>
          s.id === subId ? { ...s, loadedTrackId: nextId } : s,
        ),
        state: {
          ...prev.state,
          tracks,
          secondarySubId: nextId,
        },
      };
    });
    return this.snapshot.state;
  }

  async attachDroppedSubtitleFile(path: string): Promise<void> {
    const trimmed = path.trim();
    if (!trimmed) {
      throw new Error('Subtitle path cannot be empty');
    }
    if (this.isTauriActive()) {
      await this.invokeTauriStrict('attach_dropped_subtitle_file', { path: trimmed });
      return;
    }
    const baseName = trimmed.replace(/\\/g, '/').split('/').pop() ?? trimmed;
    await this.addSubtitle({
      url: `https://local-preview.invalid/${encodeURIComponent(baseName)}`,
      lang: 'und',
      label: baseName,
      source: 'local',
    });
  }

  async searchSubtitleDialogue(
    query: string,
    target: 'primary' | 'secondary' = 'primary',
  ): Promise<SubtitleSearchResult> {
    const trimmed = query.trim();
    this.updateSnapshot((prev) => ({ ...prev, subtitleSearchLoading: true }));
    try {
      if (this.isTauriActive()) {
        const result = await this.invokeTauriStrict<SubtitleSearchResult>(
          'search_subtitle_dialogue',
          { query: trimmed, target },
        );
        this.updateSnapshot((prev) => ({
          ...prev,
          subtitleSearchResult: result,
          subtitleSearchLoading: false,
        }));
        return result;
      }
      const demoResult: SubtitleSearchResult = {
        searchable: false,
        reason: 'Dialogue search is available when running inside FloatPlay Desktop.',
        trackLabel: null,
        totalCues: 0,
        hits: [],
      };
      this.updateSnapshot((prev) => ({
        ...prev,
        subtitleSearchResult: demoResult,
        subtitleSearchLoading: false,
      }));
      return demoResult;
    } catch (err) {
      const errorResult: SubtitleSearchResult = {
        searchable: false,
        reason: err instanceof Error ? err.message : String(err),
        trackLabel: null,
        totalCues: 0,
        hits: [],
      };
      this.updateSnapshot((prev) => ({
        ...prev,
        subtitleSearchResult: errorResult,
        subtitleSearchLoading: false,
      }));
      return errorResult;
    }
  }

  clearSubtitleSearch(): void {
    this.updateSnapshot((prev) => ({
      ...prev,
      subtitleSearchResult: null,
      subtitleSearchLoading: false,
    }));
  }

  // -------------------------------------------------------------------------
  // Feature 2: Up-Next Queue & Context Profiles
  // -------------------------------------------------------------------------

  async addToQueue(
    payload: OpenMediaPayload,
    options?: {
      resolveWithYtdlp?: boolean;
      playNext?: boolean;
      durationSec?: number;
      thumbnailUrl?: string;
    },
  ): Promise<QueueStateDto> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<QueueStateDto>('add_to_queue', {
        payload,
        resolveWithYtdlp: options?.resolveWithYtdlp,
        playNext: options?.playNext,
        durationSec: options?.durationSec,
        thumbnailUrl: options?.thumbnailUrl,
      });
      this.updateSnapshot((prev) => ({ ...prev, queueState: next }));
      return next;
    }
    const nowIso = new Date().toISOString();
    const canonicalUrl = (raw: string): string => {
      const trimmed = raw.trim();
      try {
        return new URL(trimmed).toString();
      } catch {
        return trimmed;
      }
    };
    const incomingUrl = canonicalUrl(payload.url);
    const computePlayNextIdx = (
      list: QueueStateDto['items'],
      activeId?: string | null,
    ): number => {
      if (activeId) {
        const activeIdx = list.findIndex((entry) => entry.id === activeId);
        if (activeIdx >= 0) return activeIdx + 1;
      }
      const firstUnplayed = list.findIndex((entry) => !entry.played);
      return firstUnplayed >= 0 ? firstUnplayed : 0;
    };
    this.updateSnapshot((prev) => {
      const items = [...prev.queueState.items];
      const activeId = prev.queueState.activeItemId ?? null;
      const existingIdx = items.findIndex(
        (entry) =>
          entry.id !== activeId && canonicalUrl(entry.payload.url) === incomingUrl,
      );
      let targetId: string;
      if (existingIdx >= 0) {
        const existing = items[existingIdx]!;
        const wasPlayed = existing.played;
        const updated = {
          ...existing,
          payload: {
            ...existing.payload,
            title: existing.payload.title ?? payload.title,
            imdbId: existing.payload.imdbId ?? payload.imdbId,
            season: existing.payload.season ?? payload.season,
            episode: existing.payload.episode ?? payload.episode,
            sourceOrigin: existing.payload.sourceOrigin ?? payload.sourceOrigin,
          },
          resolveWithYtdlp: Boolean(existing.resolveWithYtdlp || options?.resolveWithYtdlp),
          durationSec: existing.durationSec ?? options?.durationSec ?? null,
          thumbnailUrl: existing.thumbnailUrl ?? options?.thumbnailUrl ?? null,
          ...(wasPlayed ? { played: false, lastPlayedAt: null, addedAt: nowIso } : {}),
        };
        targetId = updated.id;
        if (options?.playNext) {
          items.splice(existingIdx, 1);
          const insertIdx = computePlayNextIdx(items, activeId);
          items.splice(insertIdx, 0, updated);
        } else if (wasPlayed) {
          items.splice(existingIdx, 1);
          items.push(updated);
        } else {
          items[existingIdx] = updated;
        }
      } else {
        targetId = `demo-q-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;
        const item = {
          id: targetId,
          payload: { ...payload, url: incomingUrl },
          addedAt: nowIso,
          played: false,
          lastPlayedAt: null,
          resolveWithYtdlp: Boolean(options?.resolveWithYtdlp),
          durationSec: options?.durationSec ?? null,
          thumbnailUrl: options?.thumbnailUrl ?? null,
        };
        if (options?.playNext) {
          const insertIdx = computePlayNextIdx(items, activeId);
          items.splice(insertIdx, 0, item);
        } else {
          items.push(item);
        }
      }

      while (items.length > MAX_QUEUE_ITEMS) {
        let evictIdx = -1;
        let oldestPlayedKey = '\uffff';
        for (let i = 0; i < items.length; i += 1) {
          const entry = items[i]!;
          if (!entry.played || entry.id === targetId || entry.id === activeId) continue;
          const key = entry.lastPlayedAt ?? entry.addedAt ?? '';
          if (key < oldestPlayedKey) {
            oldestPlayedKey = key;
            evictIdx = i;
          }
        }
        if (evictIdx < 0) {
          evictIdx = items.findIndex(
            (entry) => entry.id !== targetId && entry.id !== activeId,
          );
        }
        if (evictIdx < 0) break;
        items.splice(evictIdx, 1);
      }

      return {
        ...prev,
        queueState: { ...prev.queueState, items },
      };
    });
    return this.snapshot.queueState;
  }

  async removeFromQueue(id: string): Promise<QueueStateDto> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<QueueStateDto>('remove_from_queue', { id });
      this.updateSnapshot((prev) => ({ ...prev, queueState: next }));
      return next;
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      queueState: {
        ...prev.queueState,
        items: prev.queueState.items.filter((item) => item.id !== id),
        activeItemId:
          prev.queueState.activeItemId === id ? null : prev.queueState.activeItemId,
      },
    }));
    return this.snapshot.queueState;
  }

  async reorderQueueItem(id: string, toIndex: number): Promise<QueueStateDto> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<QueueStateDto>('reorder_queue_item', {
        id,
        toIndex,
      });
      this.updateSnapshot((prev) => ({ ...prev, queueState: next }));
      return next;
    }
    this.updateSnapshot((prev) => {
      const items = [...prev.queueState.items];
      const fromIndex = items.findIndex((item) => item.id === id);
      if (fromIndex === -1) return prev;
      const [moved] = items.splice(fromIndex, 1);
      const clamped = Math.max(0, Math.min(items.length, toIndex));
      items.splice(clamped, 0, moved!);
      return {
        ...prev,
        queueState: { ...prev.queueState, items },
      };
    });
    return this.snapshot.queueState;
  }

  async playQueueItem(id: string): Promise<PlaybackState | null> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<PlaybackState>('play_queue_item', { id });
      this.updateSnapshot((prev) => ({ ...prev, state: next }));
      return next;
    }
    const target = this.snapshot.queueState.items.find((item) => item.id === id);
    if (!target) return null;
    const playedAt = new Date().toISOString();
    this.updateSnapshot((prev) => ({
      ...prev,
      queueState: {
        ...prev.queueState,
        activeItemId: id,
        items: prev.queueState.items.map((item) =>
          item.id === id ? { ...item, played: true, lastPlayedAt: playedAt } : item,
        ),
      },
    }));
    await this.openMedia(target.payload, Boolean(target.resolveWithYtdlp));
    return this.snapshot.state;
  }

  async playNextInQueue(): Promise<PlaybackState | null> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<PlaybackState | null>('play_next_in_queue');
      if (next) {
        this.updateSnapshot((prev) => ({ ...prev, state: next }));
      }
      return next;
    }
    const nextItem = this.snapshot.queueState.items.find((item) => !item.played);
    if (!nextItem) return null;
    return this.playQueueItem(nextItem.id);
  }

  async clearQueue(playedOnly = false): Promise<QueueStateDto> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<QueueStateDto>('clear_queue', { playedOnly });
      this.updateSnapshot((prev) => ({ ...prev, queueState: next }));
      return next;
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      queueState: {
        ...prev.queueState,
        items: playedOnly
          ? prev.queueState.items.filter(
              (item) => !item.played || item.id === prev.queueState.activeItemId,
            )
          : [],
        activeItemId: playedOnly ? prev.queueState.activeItemId : null,
      },
    }));
    return this.snapshot.queueState;
  }

  async setQueueAutoAdvance(enabled: boolean): Promise<QueueStateDto> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<QueueStateDto>('set_queue_auto_advance', {
        enabled,
      });
      this.updateSnapshot((prev) => ({ ...prev, queueState: next }));
      return next;
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      queueState: { ...prev.queueState, autoAdvance: enabled },
    }));
    return this.snapshot.queueState;
  }

  async saveContextProfile(
    input: SaveContextProfileInput,
  ): Promise<ContextProfilesStateDto> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<ContextProfilesStateDto>(
        'save_context_profile',
        { input },
      );
      this.updateSnapshot((prev) => ({
        ...prev,
        contextProfilesState: next,
        contextProfiles: next.profiles,
      }));
      return next;
    }
    const id = input.id ?? `demo-prof-${Date.now()}`;
    const saved: ContextProfile = {
      id,
      keyType: input.keyType,
      key: input.key,
      name: input.name,
      modifiers: input.modifiers ?? { speed: this.snapshot.state.modifiers.speed },
      ...(input.autoSkipCategories ? { autoSkipCategories: input.autoSkipCategories } : {}),
      ...(input.preferredAudioLang ? { preferredAudioLang: input.preferredAudioLang } : {}),
      ...(input.preferredSubLang ? { preferredSubLang: input.preferredSubLang } : {}),
      updatedAt: new Date().toISOString(),
    };
    this.updateSnapshot((prev) => {
      const rest = prev.contextProfilesState.profiles.filter((p) => p.id !== id);
      const profiles = [saved, ...rest];
      return {
        ...prev,
        contextProfiles: profiles,
        contextProfilesState: {
          ...prev.contextProfilesState,
          profiles,
          activeProfileId: id,
          activeProfileDirty: false,
        },
      };
    });
    return this.snapshot.contextProfilesState;
  }

  async deleteContextProfile(id: string): Promise<ContextProfilesStateDto> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<ContextProfilesStateDto>(
        'delete_context_profile',
        { id },
      );
      this.updateSnapshot((prev) => ({
        ...prev,
        contextProfilesState: next,
        contextProfiles: next.profiles,
      }));
      return next;
    }
    this.updateSnapshot((prev) => {
      const profiles = prev.contextProfilesState.profiles.filter((p) => p.id !== id);
      return {
        ...prev,
        contextProfiles: profiles,
        contextProfilesState: {
          ...prev.contextProfilesState,
          profiles,
          activeProfileId:
            prev.contextProfilesState.activeProfileId === id
              ? null
              : prev.contextProfilesState.activeProfileId,
          activeProfileDirty: false,
        },
      };
    });
    return this.snapshot.contextProfilesState;
  }

  async applyContextProfile(id: string | null): Promise<ContextProfilesStateDto> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<ContextProfilesStateDto>(
        'apply_context_profile',
        { id },
      );
      this.updateSnapshot((prev) => ({
        ...prev,
        contextProfilesState: next,
        contextProfiles: next.profiles,
      }));
      return next;
    }
    const target = id
      ? this.snapshot.contextProfilesState.profiles.find((p) => p.id === id)
      : undefined;
    if (target) {
      await this.setModifiers(target.modifiers);
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      contextProfilesState: {
        ...prev.contextProfilesState,
        activeProfileId: id,
        activeProfileDirty: false,
      },
    }));
    return this.snapshot.contextProfilesState;
  }

  // -------------------------------------------------------------------------
  // Feature 4: Watch-Together Room
  // -------------------------------------------------------------------------

  async createWatchTogetherRoom(options?: {
    displayName?: string;
    exposeLan?: boolean;
    advertiseHost?: string;
    requireToken?: boolean;
    customRelayUrl?: string;
    controlMode?: WatchTogetherControlMode;
    relayPort?: number;
  }): Promise<WatchTogetherStateDto> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<WatchTogetherStateDto>(
        'create_watch_together_room',
        { options: options ?? {} },
      );
      this.updateSnapshot((prev) => ({ ...prev, watchTogether: next }));
      return next;
    }
    const demo: WatchTogetherStateDto = {
      ...createDefaultWatchTogetherState(),
      status: 'connected',
      roomCode: 'DEMO42',
      displayRoomCode: 'DEM-O42',
      inviteUri: 'floatplay://room?code=DEMO42&relay=ws%3A%2F%2F127.0.0.1%3A21471%2Fwt%2Fws',
      relayUrl: options?.customRelayUrl || 'ws://127.0.0.1:21471/wt/ws',
      peerId: 'demo-host',
      isHost: true,
      usingBuiltinRelay: !options?.customRelayUrl,
      lanExposed: Boolean(options?.exposeLan),
      displayName: options?.displayName || 'You',
      customRelayUrl: options?.customRelayUrl ?? null,
      controlMode: options?.controlMode ?? 'anyone',
      requireToken: options?.requireToken ?? true,
      participants: [
        {
          peerId: 'demo-host',
          displayName: options?.displayName || 'You',
          isHost: true,
          rttMs: 1,
          buffering: false,
          mediaReady: true,
        },
      ],
    };
    this.updateSnapshot((prev) => ({ ...prev, watchTogether: demo }));
    return demo;
  }

  async joinWatchTogetherRoom(options: {
    inviteOrCode: string;
    displayName?: string;
    relayUrl?: string;
    token?: string;
  }): Promise<WatchTogetherStateDto> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<WatchTogetherStateDto>(
        'join_watch_together_room',
        { options },
      );
      this.updateSnapshot((prev) => ({ ...prev, watchTogether: next }));
      return next;
    }
    const rawCode = options.inviteOrCode.trim().slice(0, 8).toUpperCase();
    const demo: WatchTogetherStateDto = {
      ...createDefaultWatchTogetherState(),
      status: 'connected',
      roomCode: rawCode,
      displayRoomCode: rawCode,
      peerId: 'demo-guest',
      displayName: options.displayName || 'Guest',
      relayUrl: options.relayUrl || 'ws://127.0.0.1:21471/wt/ws',
      participants: [
        {
          peerId: 'demo-guest',
          displayName: options.displayName || 'Guest',
          isHost: false,
          rttMs: 18,
          buffering: false,
          mediaReady: true,
        },
      ],
    };
    this.updateSnapshot((prev) => ({ ...prev, watchTogether: demo }));
    return demo;
  }

  async leaveWatchTogetherRoom(): Promise<WatchTogetherStateDto> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<WatchTogetherStateDto>(
        'leave_watch_together_room',
      );
      this.updateSnapshot((prev) => ({ ...prev, watchTogether: next }));
      return next;
    }
    const next = createDefaultWatchTogetherState();
    this.updateSnapshot((prev) => ({ ...prev, watchTogether: next }));
    return next;
  }

  async setWatchTogetherControlMode(
    controlMode: WatchTogetherControlMode,
  ): Promise<WatchTogetherStateDto> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<WatchTogetherStateDto>(
        'set_watch_together_control_mode',
        { controlMode },
      );
      this.updateSnapshot((prev) => ({ ...prev, watchTogether: next }));
      return next;
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      watchTogether: { ...prev.watchTogether, controlMode },
    }));
    return this.snapshot.watchTogether;
  }

  async updateWatchTogetherSettings(
    displayName?: string | null,
    customRelayUrl?: string | null,
  ): Promise<WatchTogetherStateDto> {
    if (this.isTauriActive()) {
      const next = await this.invokeTauriStrict<WatchTogetherStateDto>(
        'update_watch_together_settings',
        { displayName, customRelayUrl },
      );
      this.updateSnapshot((prev) => ({ ...prev, watchTogether: next }));
      return next;
    }
    this.updateSnapshot((prev) => ({
      ...prev,
      watchTogether: {
        ...prev.watchTogether,
        displayName: displayName ?? prev.watchTogether.displayName,
        customRelayUrl: customRelayUrl ?? prev.watchTogether.customRelayUrl,
      },
    }));
    return this.snapshot.watchTogether;
  }

  async forceWatchTogetherResync(): Promise<void> {
    if (this.isTauriActive()) {
      await this.invokeTauriStrict('force_watch_together_resync');
    }
  }
}

export const floatplayBridge = new FloatPlayDesktopBridge();
