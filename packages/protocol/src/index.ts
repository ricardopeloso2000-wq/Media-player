/**
 * Shared protocol types, defaults, URI helpers, and runtime validators for FloatPlay.
 *
 * Consumed by the Tauri desktop React UI, `@floatplay/web-sdk`, and the MV3 browser
 * extension, mirroring the Rust backend schemas across `mpv-bridge`, `media-intel`,
 * `overlay-win32`, and `local-rpc`.
 */

// ---------------------------------------------------------------------------
// Network, Port, & Limit Constants
// ---------------------------------------------------------------------------

/** Default dedicated WebSocket relay port used by Watch-Together rooms. */
export const FLOATPLAY_WATCH_TOGETHER_PORT = 21471 as const;

/** Localhost HTTP/WebSocket RPC port used by `@floatplay/web-sdk` and the MV3 extension. */
export const FLOATPLAY_RPC_PORT = 21470 as const;

/** Default local torrent streaming port exposed by Stremio Desktop. */
export const STREMIO_STREAM_PORT = 11470 as const;

/** Loopback host bound by the local RPC server. */
export const FLOATPLAY_RPC_HOST = '127.0.0.1' as const;

/** Base HTTP origin for the local RPC server. */
export const FLOATPLAY_RPC_HTTP_URL = `http://${FLOATPLAY_RPC_HOST}:${FLOATPLAY_RPC_PORT}` as const;

/** WebSocket endpoint URL for live bidirectional RPC control and state events. */
export const FLOATPLAY_RPC_WS_URL = `ws://${FLOATPLAY_RPC_HOST}:${FLOATPLAY_RPC_PORT}/v1/ws` as const;

/** Custom OS deep-link URI scheme registered by FloatPlay. */
export const FLOATPLAY_URI_SCHEME = 'floatplay' as const;

/** URI prefix for custom deep links. */
export const FLOATPLAY_URI_PREFIX = `${FLOATPLAY_URI_SCHEME}://` as const;

/** Canonical wake URI used to launch/focus a single-instance FloatPlay window. */
export const FLOATPLAY_URI_WAKE = `${FLOATPLAY_URI_PREFIX}wake` as const;

/** Supported `floatplay://` URI action hosts. */
export const FLOATPLAY_URI_ACTIONS = ['wake', 'play', 'open', 'queue', 'room'] as const;
export type FloatPlayUriAction = (typeof FLOATPLAY_URI_ACTIONS)[number];

/** Playback speed bounds supported by `libmpv` scaletempo2/rubberband filters. */
export const SPEED_MIN = 0.1;
export const SPEED_MAX = 8.0;

/** Volume percentage bounds (`300%` max software boost). */
export const VOLUME_MIN = 0;
export const VOLUME_MAX = 300;

/** Floating overlay opacity bounds (`15%` - `100%`). */
export const OPACITY_MIN = 0.15;
export const OPACITY_MAX = 1.0;

/** Subtitle styling bounds matching `mpv-bridge`. */
export const SUBTITLE_SCALE_MIN = 0.3;
export const SUBTITLE_SCALE_MAX = 3.0;
export const SUBTITLE_POS_MIN = 0;
export const SUBTITLE_POS_MAX = 150;
export const SUBTITLE_OUTLINE_MIN = 0;
export const SUBTITLE_OUTLINE_MAX = 10;

/** Center frequencies (Hz) for the 10-band `superequalizer` filter. */
export const EQ_BAND_FREQUENCIES_HZ = [
  31, 62, 125, 250, 500, 1000, 2000, 4000, 8000, 16000,
] as const;

// ---------------------------------------------------------------------------
// Core Enumerated Unions & Tuple Constants
// ---------------------------------------------------------------------------

export const WINDOW_MODES = ['overlay', 'standard', 'fullscreen', 'game_hook'] as const;
export type WindowMode = (typeof WINDOW_MODES)[number];

export const PITCH_CORRECTION_MODES = ['scaletempo2', 'rubberband'] as const;
export type PitchCorrectionMode = (typeof PITCH_CORRECTION_MODES)[number];

export const SHADER_PRESETS = [
  'none',
  'anime4k-fast',
  'anime4k-hq',
  'fsr',
  'fsrcnnx',
] as const;
export type ShaderPreset = (typeof SHADER_PRESETS)[number];

export const ASPECT_RATIO_PRESETS = ['auto', '16:9', '21:9', '4:3'] as const;
export type AspectRatioPreset = (typeof ASPECT_RATIO_PRESETS)[number];

export const SKIP_SEGMENT_SOURCES = ['sponsorblock', 'aniskip', 'introdb', 'chapter', 'manual'] as const;
export type SkipSegmentSource = (typeof SKIP_SEGMENT_SOURCES)[number];

export const SKIP_SEGMENT_CATEGORIES = [
  'intro',
  'op',
  'ed',
  'outro',
  'recap',
  'preview',
  'sponsor',
  'selfpromo',
  'interaction',
  'music_offtopic',
  'filler',
  'credits',
  'chapter',
] as const;
export type SkipSegmentCategory = (typeof SKIP_SEGMENT_CATEGORIES)[number];

export const TRACK_TYPES = ['video', 'audio', 'sub'] as const;
export type TrackType = (typeof TRACK_TYPES)[number];

export const GRAPHICS_APIS = ['dx9', 'dx11', 'dx12', 'opengl', 'vulkan', 'unknown'] as const;
export type GraphicsApi = (typeof GRAPHICS_APIS)[number];

export const PLAYBACK_BACKENDS = ['mpv', 'webview'] as const;
export type PlaybackBackend = (typeof PLAYBACK_BACKENDS)[number];

export const PLATFORM_OS_VALUES = ['windows', 'macos', 'linux'] as const;
export type PlatformOs = (typeof PLATFORM_OS_VALUES)[number];

export const DISPLAY_SERVERS = ['win32', 'cocoa', 'x11', 'wayland', 'unknown'] as const;
export type DisplayServer = (typeof DISPLAY_SERVERS)[number];

export const WEBVIEW_DRM_SUPPORTS = ['full', 'fairplay', 'none'] as const;
export type WebviewDrmSupport = (typeof WEBVIEW_DRM_SUPPORTS)[number];

export const BUFFER_PRESETS = ['fast_start', 'balanced', 'low_internet'] as const;
export type BufferPreset = (typeof BUFFER_PRESETS)[number];

/** Runtime platform capability flags exposed by the desktop host. */
export interface PlatformCapabilities {
  os: PlatformOs;
  displayServer: DisplayServer;
  supportsExcludeFromCapture: boolean;
  supportsScreenShareMode: boolean;
  supportsGameHook: boolean;
  webviewDrmSupport: WebviewDrmSupport;
  primaryModifierLabel: 'Ctrl' | 'Cmd';
}

// ---------------------------------------------------------------------------
// Shared Media, Modifier, Intelligence, & State Interfaces
// ---------------------------------------------------------------------------

/** External subtitle track input passed alongside media open payloads. */
export interface SubtitleInput {
  url: string;
  lang: string;
  label: string;
  isDefault?: boolean;
  source?: 'embedded' | 'stremio' | 'opensubtitles' | 'ytdlp' | 'local' | 'external';
}

/** Payload required to open a local file, Stremio stream, or authenticated web stream. */
export interface OpenMediaPayload {
  url: string;
  audioUrl?: string;
  title?: string;
  headers?: Record<string, string>; // Cookie, Referer, User-Agent, Authorization
  subtitles?: SubtitleInput[];
  imdbId?: string;
  mediaType?: 'movie' | 'series';
  season?: number;
  episode?: number;
  startTimeSec?: number;
  isLive?: boolean;
  sourceOrigin?: string; // e.g. 'stremio-m3u' | 'stremio-web' | 'youtube.com'
  playbackBackend?: PlaybackBackend;
}

/** Smart Silence Skipper state-machine parameters (`lavfi` `silencedetect`). */
export interface SilenceSkipConfig {
  enabled: boolean;
  thresholdDb: number;
  minSilenceSec: number;
  skipSpeed: number;
}

/** Explicit pixel crop rectangle applied via `@crop:crop=w:h:x:y`. */
export interface CropRect {
  w: number;
  h: number;
  x: number;
  y: number;
}

export type CropSetting = CropRect | 'auto';

/** Live `libmpv` video equalizer properties. */
export interface ColorSettings {
  brightness: number;
  contrast: number;
  saturation: number;
  gamma: number;
  hue: number;
}

/** Fixed 10-band equalizer gain tuple in decibels. */
export type EqBandsDb = [
  number,
  number,
  number,
  number,
  number,
  number,
  number,
  number,
  number,
  number,
];

/** Audio output volume, night-mode normalization, EQ, and A/V sync offset. */
export interface AudioSettings {
  volume: number;
  nightMode: boolean;
  eqBandsDb: EqBandsDb;
  delayMs: number;
}

/** Subtitle styling, positioning, dual-sub offset, and PiP auto-scale preferences. */
export interface SubtitleStyleSettings {
  scale: number; // 0.3 .. 3.0 (mpv sub-scale)
  pos: number; // 0 .. 150 (mpv sub-pos)
  bgOpacity: number; // 0.0 .. 1.0 (mpv sub-back-color alpha / opaque box)
  outlineSize: number; // 0 .. 10 (mpv sub-border-size)
  color: string; // #RRGGBB or #AARRGGBB (mpv sub-color)
  outlineColor: string; // #RRGGBB or #AARRGGBB (mpv sub-border-color)
  secondaryPos: number; // 0 .. 150 (mpv secondary-sub-pos)
  autoScalePip: boolean; // dynamically scale up subtitles in small PiP windows
}

/** Full real-time video/audio modifier state synchronized across UI and `mpv-bridge`. */
export interface VideoModifiers {
  speed: number; // 0.10 .. 8.00
  pitchCorrection: PitchCorrectionMode;
  silenceSkip: SilenceSkipConfig;
  zoom: number; // log2 scale, 0 = 100%
  panX: number;
  panY: number;
  crop?: CropSetting;
  aspectOverride?: string; // 'auto' | '16:9' | '21:9' | '4:3'
  rotateDeg: number; // 0..359
  flipH: boolean;
  flipV: boolean;
  color: ColorSettings;
  sharpen: number;
  deband: boolean;
  shaderPreset: ShaderPreset;
  audio: AudioSettings;
  subDelayMs: number;
  subtitle?: SubtitleStyleSettings;
}

/** Deep-partial update payload for mutating a subset of `VideoModifiers`. */
export type PartialVideoModifiers = Omit<
  Partial<VideoModifiers>,
  'silenceSkip' | 'color' | 'audio' | 'subtitle'
> & {
  silenceSkip?: Partial<SilenceSkipConfig>;
  color?: Partial<ColorSettings>;
  audio?: Partial<AudioSettings>;
  subtitle?: Partial<SubtitleStyleSettings>;
};

/** Unified timeline skip segment from SponsorBlock, AniSkip, or MKV chapters. */
export interface SkipSegment {
  id: string;
  startSec: number;
  endSec: number;
  category: SkipSegmentCategory;
  source: SkipSegmentSource;
  label?: string;
  autoSkip?: boolean;
  actionType?: 'skip' | 'mute' | 'poi';
}

/** Track metadata reported by `libmpv`'s `track-list` property. */
export interface TrackInfo {
  id: number;
  type: TrackType;
  title?: string;
  lang?: string;
  codec?: string;
  selected: boolean;
  default?: boolean;
  forced?: boolean;
  external?: boolean;
  channels?: number;
  sampleRateHz?: number;
  width?: number;
  height?: number;
}

/** Chapter marker extracted from container metadata or `yt-dlp`. */
export interface ChapterInfo {
  index: number;
  title: string;
  startSec: number;
  endSec?: number;
}

/** Persistent user timestamp bookmark bound to a media key. */
export interface Bookmark {
  id: string;
  mediaKey: string;
  timeSec: number;
  label: string;
  note?: string;
  createdAt: string;
}

/** A-B loop interval bounds in seconds. */
export interface AbLoopState {
  aSec: number | null;
  bSec: number | null;
  enabled: boolean;
}

export type ContextProfileKeyType = 'domain' | 'imdb' | 'preset';

/** Per-domain, per-series, or named preset profile storing modifier defaults. */
export interface ContextProfile {
  id: string;
  keyType: ContextProfileKeyType;
  key: string;
  name: string;
  modifiers: PartialVideoModifiers;
  autoSkipCategories?: SkipSegmentCategory[];
  preferredAudioLang?: string;
  preferredSubLang?: string;
  updatedAt: string;
}

/** Enumerated running desktop/game process candidate for opt-in game hook attachment. */
export interface GameProcessInfo {
  pid: number;
  exeName: string;
  windowTitle: string;
  graphicsApi?: GraphicsApi;
  isFullscreen?: boolean;
  blockedByAntiCheat: boolean;
  antiCheatReason?: string;
  attached?: boolean;
}

/** Complete synchronized player state broadcast over Tauri IPC and local RPC. */
export interface PlaybackState {
  idle: boolean;
  media: OpenMediaPayload | null;
  timePosSec: number;
  durationSec: number;
  paused: boolean;
  buffering: boolean;
  loading?: boolean;
  isLive?: boolean;
  bufferedSec?: number;
  bufferingPercent?: number;
  bufferingReason?: string;
  eofReached: boolean;
  windowMode: WindowMode;
  opacity: number;
  modifiers: VideoModifiers;
  effectiveSpeed: number;
  silenceActive: boolean;
  holdBoostActive: boolean;
  tracks: TrackInfo[];
  chapters: ChapterInfo[];
  skipSegments: SkipSegment[];
  abLoop: AbLoopState;
  attachedGame: GameProcessInfo | null;
  playbackBackend?: PlaybackBackend;
  excludeFromCapture?: boolean;
  screenShareMode?: boolean;
  secondarySubId?: number | null;
  error?: string | null;
}

// ---------------------------------------------------------------------------
// Feature DTOs (Subtitles Search, Queue, Profiles, Watch Together)
// ---------------------------------------------------------------------------

/** Single dialogue hit returned by backend subtitle cue search. */
export interface SubtitleSearchHit {
  index: number;
  startSec: number;
  endSec: number;
  text: string;
  trackId?: number | null;
  trackLabel?: string | null;
}

/** Result envelope from `search_subtitle_dialogue`. */
export interface SubtitleSearchResult {
  searchable: boolean;
  reason?: string | null;
  trackLabel?: string | null;
  totalCues: number;
  hits: SubtitleSearchHit[];
}

/** Persistent Up-Next Queue item. */
export interface QueueItem {
  id: string;
  payload: OpenMediaPayload;
  addedAt: string;
  played: boolean;
  lastPlayedAt?: string | null;
  resolveWithYtdlp?: boolean;
  durationSec?: number | null;
  thumbnailUrl?: string | null;
}

/** Synchronized Up-Next Queue snapshot emitted over `floatplay://queue-changed`. */
export interface QueueStateDto {
  items: QueueItem[];
  activeItemId?: string | null;
  autoAdvance: boolean;
}

/** Synchronized Context Profiles snapshot emitted over `floatplay://profiles-changed`. */
export interface ContextProfilesStateDto {
  profiles: ContextProfile[];
  activeProfileId?: string | null;
  currentDomain?: string | null;
  currentImdbId?: string | null;
  currentTitle?: string | null;
  activeProfileDirty: boolean;
}

/** Input payload for saving/updating a `ContextProfile`. */
export interface SaveContextProfileInput {
  id?: string | null;
  keyType: ContextProfileKeyType;
  key: string;
  name: string;
  modifiers?: PartialVideoModifiers | null;
  includeCrop?: boolean;
  autoSkipCategories?: SkipSegmentCategory[] | null;
  preferredAudioLang?: string | null;
  preferredSubLang?: string | null;
}

export type WatchTogetherControlMode = 'anyone' | 'host_only';
export type WatchTogetherConnectionStatus =
  | 'disconnected'
  | 'connecting'
  | 'connected'
  | 'reconnecting'
  | 'error';
export type WatchTogetherSyncCorrection =
  | 'none'
  | 'nudge_up'
  | 'nudge_down'
  | 'hard_seek';

export interface WatchTogetherParticipant {
  peerId: string;
  displayName: string;
  isHost: boolean;
  buffering: boolean;
  mediaReady: boolean;
  rttMs?: number | null;
}

export interface WatchTogetherMedia {
  kind: 'stremio' | 'youtube' | 'streamUrl' | 'localFile';
  imdbId?: string;
  season?: number | null;
  episode?: number | null;
  infoHash?: string | null;
  fileIdx?: number | null;
  videoId?: string;
  url?: string;
  title?: string | null;
  fileName?: string;
  durationSec?: number | null;
  fileSizeBytes?: number | null;
  isLive?: boolean;
}

export interface WatchTogetherActionToast {
  id: string;
  kind: string;
  actorName: string;
  message: string;
  positionSec?: number | null;
  timestampMs: number;
}

export interface WatchTogetherMediaMismatch {
  media: WatchTogetherMedia;
  expectedLabel: string;
  message: string;
  suggestedFileName?: string | null;
}

/** Synchronized Watch-Together snapshot emitted over `floatplay://watch-together`. */
export interface WatchTogetherStateDto {
  status: WatchTogetherConnectionStatus;
  roomCode?: string | null;
  displayRoomCode?: string | null;
  inviteUri?: string | null;
  relayUrl?: string | null;
  peerId?: string | null;
  isHost: boolean;
  usingBuiltinRelay: boolean;
  lanExposed: boolean;
  detectedLanIp?: string | null;
  displayName: string;
  customRelayUrl?: string | null;
  controlMode: WatchTogetherControlMode;
  requireToken: boolean;
  joinToken?: string | null;
  participants: WatchTogetherParticipant[];
  bufferingPeers: string[];
  roomPaused: boolean;
  userPaused: boolean;
  roomSpeed: number;
  roomPositionSec: number;
  driftMs: number;
  syncCorrection: WatchTogetherSyncCorrection;
  media?: WatchTogetherMedia | null;
  mediaMismatch?: WatchTogetherMediaMismatch | null;
  lastToast?: WatchTogetherActionToast | null;
  reconnectAttempt: number;
  rttMs?: number | null;
  error?: string | null;
}

// ---------------------------------------------------------------------------
// Localhost WebSocket / HTTP RPC Protocol
// ---------------------------------------------------------------------------

/** Client-to-player RPC command messages sent to `127.0.0.1:21470`. */
export type RpcRequest =
  | {
      type: 'hello';
      requestId?: string;
      clientName: string;
      clientVersion?: string;
      origin?: string;
      token?: string;
    }
  | {
      type: 'ping';
      requestId?: string;
    }
  | {
      type: 'getState';
      requestId?: string;
    }
  | {
      type: 'openMedia';
      requestId?: string;
      payload: OpenMediaPayload;
      resolveWithYtdlp?: boolean;
    }
  | {
      type: 'setPaused';
      requestId?: string;
      paused: boolean;
    }
  | {
      type: 'togglePause';
      requestId?: string;
    }
  | {
      type: 'seek';
      requestId?: string;
      timeSec: number;
      relative?: boolean;
    }
  | {
      type: 'frameStep';
      requestId?: string;
      direction: 'forward' | 'backward';
    }
  | {
      type: 'setModifiers';
      requestId?: string;
      modifiers: PartialVideoModifiers;
    }
  | {
      type: 'resetModifiers';
      requestId?: string;
    }
  | {
      type: 'setWindowMode';
      requestId?: string;
      mode: WindowMode;
    }
  | {
      type: 'setOpacity';
      requestId?: string;
      opacity: number;
    }
  | {
      type: 'selectTrack';
      requestId?: string;
      trackType: TrackType;
      trackId: number | null;
    }
  | {
      type: 'addSubtitle';
      requestId?: string;
      subtitle: SubtitleInput;
    }
  | {
      type: 'addToQueue';
      requestId?: string;
      payload: OpenMediaPayload;
      resolveWithYtdlp?: boolean;
      playNext?: boolean;
      thumbnailUrl?: string;
      durationSec?: number;
    }
  | {
      type: 'closeMedia';
      requestId?: string;
      exitApp?: boolean;
    };

/** Player-to-client RPC event and acknowledgement messages emitted from `127.0.0.1:21470`. */
export type RpcEvent =
  | {
      type: 'ready';
      version: string;
      rpcPort: number;
      authenticated: boolean;
    }
  | {
      type: 'pong';
      requestId?: string;
      timestampMs: number;
    }
  | {
      type: 'ack';
      requestId: string;
      ok: true;
    }
  | {
      type: 'error';
      requestId?: string;
      code: string;
      message: string;
    }
  | {
      type: 'authRequired';
      origin: string;
      message: string;
    }
  | {
      type: 'authResult';
      origin: string;
      approved: boolean;
      token?: string;
    }
  | {
      type: 'state';
      state: PlaybackState;
    }
  | {
      type: 'timePos';
      timePosSec: number;
      durationSec?: number;
      bufferedSec?: number;
    }
  | {
      type: 'paused';
      paused: boolean;
    }
  | {
      type: 'speed';
      speed: number;
      effectiveSpeed: number;
      silenceActive?: boolean;
      holdBoostActive?: boolean;
    }
  | {
      type: 'tracksChanged';
      tracks: TrackInfo[];
    }
  | {
      type: 'skipSegments';
      segments: SkipSegment[];
    }
  | {
      type: 'queueChanged';
      queueLength: number;
    }
  | {
      type: 'windowModeChanged';
      mode: WindowMode;
    }
  | {
      type: 'closed';
      lastTimePosSec: number;
      url?: string;
    };

// ---------------------------------------------------------------------------
// Default Configurations & Clone Helpers
// ---------------------------------------------------------------------------

export const DEFAULT_SILENCE_SKIP_CONFIG: Readonly<SilenceSkipConfig> = Object.freeze({
  enabled: false,
  thresholdDb: -35,
  minSilenceSec: 0.35,
  skipSpeed: 3.0,
});

export const DEFAULT_COLOR_SETTINGS: Readonly<ColorSettings> = Object.freeze({
  brightness: 0,
  contrast: 0,
  saturation: 0,
  gamma: 0,
  hue: 0,
});

export const DEFAULT_EQ_BANDS_DB: Readonly<EqBandsDb> = Object.freeze([
  0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
]) as Readonly<EqBandsDb>;

export const DEFAULT_AUDIO_SETTINGS: Readonly<AudioSettings> = Object.freeze({
  volume: 100,
  nightMode: false,
  eqBandsDb: DEFAULT_EQ_BANDS_DB as EqBandsDb,
  delayMs: 0,
});

export const DEFAULT_SUBTITLE_STYLE_SETTINGS: Readonly<SubtitleStyleSettings> = Object.freeze({
  scale: 1.0,
  pos: 100.0,
  bgOpacity: 0.0,
  outlineSize: 3.0,
  color: '#FFFFFFFF',
  outlineColor: '#FF000000',
  secondaryPos: 0.0,
  autoScalePip: true,
});

export const DEFAULT_VIDEO_MODIFIERS: Readonly<VideoModifiers> = Object.freeze({
  speed: 1.0,
  pitchCorrection: 'scaletempo2',
  silenceSkip: DEFAULT_SILENCE_SKIP_CONFIG,
  zoom: 0,
  panX: 0,
  panY: 0,
  aspectOverride: 'auto',
  rotateDeg: 0,
  flipH: false,
  flipV: false,
  color: DEFAULT_COLOR_SETTINGS,
  sharpen: 0,
  deband: false,
  shaderPreset: 'none',
  audio: DEFAULT_AUDIO_SETTINGS,
  subDelayMs: 0,
  subtitle: DEFAULT_SUBTITLE_STYLE_SETTINGS,
});

/** Creates a fresh mutable deep copy of `DEFAULT_VIDEO_MODIFIERS`. */
export function createDefaultVideoModifiers(): VideoModifiers {
  return {
    ...DEFAULT_VIDEO_MODIFIERS,
    silenceSkip: { ...DEFAULT_SILENCE_SKIP_CONFIG },
    color: { ...DEFAULT_COLOR_SETTINGS },
    audio: {
      ...DEFAULT_AUDIO_SETTINGS,
      eqBandsDb: [...DEFAULT_EQ_BANDS_DB] as EqBandsDb,
    },
    subtitle: { ...DEFAULT_SUBTITLE_STYLE_SETTINGS },
  };
}

/** Creates an idle `PlaybackState` initialized with default modifiers. */
export function createInitialPlaybackState(): PlaybackState {
  return {
    idle: true,
    media: null,
    timePosSec: 0,
    durationSec: 0,
    paused: false,
    buffering: false,
    loading: false,
    isLive: false,
    bufferedSec: 0,
    eofReached: false,
    windowMode: 'overlay',
    opacity: 1.0,
    modifiers: createDefaultVideoModifiers(),
    effectiveSpeed: 1.0,
    silenceActive: false,
    holdBoostActive: false,
    tracks: [],
    chapters: [],
    skipSegments: [],
    abLoop: { aSec: null, bSec: null, enabled: false },
    attachedGame: null,
    playbackBackend: 'mpv',
    excludeFromCapture: false,
    screenShareMode: false,
    secondarySubId: null,
    error: null,
  };
}

/** Merges a deep-partial modifier patch onto a base `VideoModifiers` object. */
export function mergeVideoModifiers(
  base: VideoModifiers,
  patch: PartialVideoModifiers,
): VideoModifiers {
  const baseSubtitle = base.subtitle ?? DEFAULT_SUBTITLE_STYLE_SETTINGS;
  return {
    ...base,
    ...patch,
    silenceSkip: patch.silenceSkip
      ? { ...base.silenceSkip, ...patch.silenceSkip }
      : { ...base.silenceSkip },
    color: patch.color ? { ...base.color, ...patch.color } : { ...base.color },
    audio: patch.audio
      ? {
          ...base.audio,
          ...patch.audio,
          eqBandsDb: patch.audio.eqBandsDb
            ? ([...patch.audio.eqBandsDb] as EqBandsDb)
            : ([...base.audio.eqBandsDb] as EqBandsDb),
        }
      : {
          ...base.audio,
          eqBandsDb: [...base.audio.eqBandsDb] as EqBandsDb,
        },
    subtitle: patch.subtitle
      ? { ...baseSubtitle, ...patch.subtitle }
      : { ...baseSubtitle },
  };
}

/** Clamps numeric `VideoModifiers` fields to safe operational bounds. */
export function clampVideoModifiers(modifiers: VideoModifiers): VideoModifiers {
  const clamp = (value: number, min: number, max: number): number =>
    Math.min(max, Math.max(min, value));
  const normalizeDeg = (deg: number): number => ((deg % 360) + 360) % 360;
  const sub = modifiers.subtitle ?? DEFAULT_SUBTITLE_STYLE_SETTINGS;

  return {
    ...modifiers,
    speed: clamp(modifiers.speed, SPEED_MIN, SPEED_MAX),
    silenceSkip: {
      ...modifiers.silenceSkip,
      thresholdDb: clamp(modifiers.silenceSkip.thresholdDb, -90, 0),
      minSilenceSec: clamp(modifiers.silenceSkip.minSilenceSec, 0.05, 30),
      skipSpeed: clamp(modifiers.silenceSkip.skipSpeed, 0.5, 16),
    },
    zoom: clamp(modifiers.zoom, -5, 5),
    panX: clamp(modifiers.panX, -5, 5),
    panY: clamp(modifiers.panY, -5, 5),
    rotateDeg: normalizeDeg(modifiers.rotateDeg),
    color: {
      brightness: clamp(modifiers.color.brightness, -100, 100),
      contrast: clamp(modifiers.color.contrast, -100, 100),
      saturation: clamp(modifiers.color.saturation, -100, 100),
      gamma: clamp(modifiers.color.gamma, -100, 100),
      hue: clamp(modifiers.color.hue, -100, 100),
    },
    sharpen: clamp(modifiers.sharpen, 0, 5),
    audio: {
      ...modifiers.audio,
      volume: clamp(modifiers.audio.volume, VOLUME_MIN, VOLUME_MAX),
      eqBandsDb: modifiers.audio.eqBandsDb.map((db) => clamp(db, -24, 24)) as EqBandsDb,
      delayMs: clamp(modifiers.audio.delayMs, -10000, 10000),
    },
    subDelayMs: clamp(modifiers.subDelayMs, -60000, 60000),
    subtitle: {
      ...sub,
      scale: clamp(sub.scale, SUBTITLE_SCALE_MIN, SUBTITLE_SCALE_MAX),
      pos: clamp(sub.pos, SUBTITLE_POS_MIN, SUBTITLE_POS_MAX),
      bgOpacity: clamp(sub.bgOpacity, 0, 1),
      outlineSize: clamp(sub.outlineSize, SUBTITLE_OUTLINE_MIN, SUBTITLE_OUTLINE_MAX),
      secondaryPos: clamp(sub.secondaryPos, SUBTITLE_POS_MIN, SUBTITLE_POS_MAX),
    },
  };
}

// ---------------------------------------------------------------------------
// URI Builders & Parsers (`floatplay://`)
// ---------------------------------------------------------------------------

export type ParsedFloatPlayUri =
  | {
      action: 'wake';
      origin?: string;
      client?: string;
    }
  | {
      action: 'play' | 'open';
      payload: OpenMediaPayload;
    }
  | {
      action: 'queue';
      payload: OpenMediaPayload;
      resolveWithYtdlp?: boolean;
      playNext?: boolean;
      thumbnailUrl?: string;
      durationSec?: number;
    }
  | {
      action: 'room';
      code: string;
      relay?: string;
      token?: string;
      name?: string;
    };

const MAX_WS_RELAY_URL_LENGTH = 2048;
const MAX_THUMBNAIL_URL_LENGTH = 2048;
const MAX_ROOM_TOKEN_LENGTH = 256;
const MAX_ROOM_DISPLAY_NAME_CHARS = 32;
// eslint-disable-next-line no-control-regex
const CONTROL_CHAR_RE = /[\u0000-\u001f\u007f]/;
// eslint-disable-next-line no-control-regex
const CONTROL_CHAR_GLOBAL_RE = /[\u0000-\u001f\u007f]/g;

/** Returns `true` when `candidate` is a safe `http://` or `https://` thumbnail URL (`<= 2048` chars). */
export function isValidHttpThumbnailUrl(candidate: unknown): candidate is string {
  if (
    typeof candidate !== 'string' ||
    candidate.length === 0 ||
    candidate.length > MAX_THUMBNAIL_URL_LENGTH ||
    candidate.trim() !== candidate ||
    CONTROL_CHAR_RE.test(candidate) ||
    !/^https?:\/\//i.test(candidate) ||
    candidate.includes('#')
  ) {
    return false;
  }
  try {
    const parsed = new URL(candidate);
    return (
      (parsed.protocol === 'http:' || parsed.protocol === 'https:') &&
      parsed.hostname.length > 0 &&
      parsed.username === '' &&
      parsed.password === '' &&
      parsed.hash === ''
    );
  } catch {
    return false;
  }
}

function isValidWsRelayUrl(candidate: string): boolean {
  if (
    candidate.length === 0 ||
    candidate.length > MAX_WS_RELAY_URL_LENGTH ||
    CONTROL_CHAR_RE.test(candidate) ||
    candidate.includes('#')
  ) {
    return false;
  }
  try {
    const parsed = new URL(candidate);
    if (parsed.protocol !== 'ws:' && parsed.protocol !== 'wss:') {
      return false;
    }
    if (!parsed.hostname || parsed.username !== '' || parsed.password !== '' || parsed.hash !== '') {
      return false;
    }
    return true;
  } catch {
    return false;
  }
}

function normalizeRoomCode(raw: string): string {
  return raw.replace(/[^a-zA-Z0-9]/g, '').toUpperCase();
}

function sanitizeRoomDisplayName(raw: string): string | undefined {
  const cleaned = raw.replace(CONTROL_CHAR_GLOBAL_RE, '').trim();
  if (cleaned.length === 0) {
    return undefined;
  }
  const capped = [...cleaned].slice(0, MAX_ROOM_DISPLAY_NAME_CHARS).join('').trim();
  return capped.length > 0 ? capped : undefined;
}

function isValidRoomToken(token: string): boolean {
  return (
    token.length > 0 &&
    token.length <= MAX_ROOM_TOKEN_LENGTH &&
    !CONTROL_CHAR_RE.test(token)
  );
}

function encodeOpenMediaParams(payload: OpenMediaPayload): URLSearchParams {
  const params = new URLSearchParams();
  params.set('url', payload.url);
  if (payload.title !== undefined) {
    params.set('title', payload.title);
  }
  if (payload.startTimeSec !== undefined) {
    params.set('startTimeSec', String(payload.startTimeSec));
  }
  if (payload.isLive === true) {
    params.set('isLive', 'true');
  }
  if (payload.imdbId !== undefined) {
    params.set('imdbId', payload.imdbId);
  }
  if (payload.mediaType !== undefined) {
    params.set('mediaType', payload.mediaType);
  }
  if (payload.season !== undefined) {
    params.set('season', String(payload.season));
  }
  if (payload.episode !== undefined) {
    params.set('episode', String(payload.episode));
  }
  if (payload.sourceOrigin !== undefined) {
    params.set('sourceOrigin', payload.sourceOrigin);
  }
  if (payload.playbackBackend !== undefined) {
    params.set('playbackBackend', payload.playbackBackend);
  }
  if (payload.headers && Object.keys(payload.headers).length > 0) {
    params.set('headers', JSON.stringify(payload.headers));
  }
  if (payload.subtitles && payload.subtitles.length > 0) {
    params.set('subtitles', JSON.stringify(payload.subtitles));
  }
  return params;
}

/** Builds a `floatplay://wake` URI with optional caller metadata. */
export function buildWakeUri(options?: { origin?: string; client?: string }): string {
  const params = new URLSearchParams();
  if (options?.origin) {
    params.set('origin', options.origin);
  }
  if (options?.client) {
    params.set('client', options.client);
  }
  const query = params.toString();
  return query ? `${FLOATPLAY_URI_WAKE}?${query}` : FLOATPLAY_URI_WAKE;
}

/** Builds a `floatplay://play?...` URI encoding an `OpenMediaPayload`. */
export function buildPlayUri(payload: OpenMediaPayload): string {
  const validation = validateOpenMediaPayload(payload);
  if (!validation.ok) {
    throw new Error(`Invalid OpenMediaPayload for floatplay:// URI: ${validation.errors.join('; ')}`);
  }

  return `${FLOATPLAY_URI_PREFIX}play?${encodeOpenMediaParams(payload).toString()}`;
}

/** Builds a `floatplay://queue?...` URI encoding an `OpenMediaPayload` and queue options. */
export function buildQueueUri(
  payload: OpenMediaPayload,
  options?: {
    resolveWithYtdlp?: boolean;
    playNext?: boolean;
    thumbnailUrl?: string;
    durationSec?: number;
  },
): string {
  const validation = validateOpenMediaPayload(payload);
  if (!validation.ok) {
    throw new Error(`Invalid OpenMediaPayload for floatplay://queue URI: ${validation.errors.join('; ')}`);
  }
  const params = encodeOpenMediaParams(payload);
  if (options?.resolveWithYtdlp !== undefined) {
    params.set('resolveWithYtdlp', options.resolveWithYtdlp ? 'true' : 'false');
  }
  if (options?.playNext === true) {
    params.set('playNext', 'true');
  }
  if (options?.thumbnailUrl !== undefined) {
    if (!isValidHttpThumbnailUrl(options.thumbnailUrl)) {
      throw new Error(
        `Invalid thumbnailUrl for floatplay://queue URI: must be an http:// or https:// URL <= ${MAX_THUMBNAIL_URL_LENGTH} characters without credentials, fragments, or control characters`,
      );
    }
    params.set('thumbnailUrl', options.thumbnailUrl);
  }
  if (options?.durationSec !== undefined) {
    if (!isFiniteNumber(options.durationSec) || options.durationSec <= 0) {
      throw new Error(
        'Invalid durationSec for floatplay://queue URI: must be a finite number > 0',
      );
    }
    params.set('durationSec', String(options.durationSec));
  }
  return `${FLOATPLAY_URI_PREFIX}queue?${params.toString()}`;
}

function isValidNormalizedRoomCode(raw: string): boolean {
  const normalized = normalizeRoomCode(raw);
  return normalized.length >= 4 && normalized.length <= 16;
}

/** Builds a `floatplay://room?...` invite URI for Watch-Together rooms. */
export function buildRoomUri(params: {
  code: string;
  relay?: string;
  token?: string;
  name?: string;
}): string {
  const code = normalizeRoomCode(params.code);
  if (!isValidNormalizedRoomCode(code)) {
    throw new Error('Watch-Together room code must be 4-16 alphanumeric characters');
  }
  const search = new URLSearchParams();
  search.set('code', code);
  if (params.relay !== undefined && params.relay.trim().length > 0) {
    if (CONTROL_CHAR_RE.test(params.relay)) {
      throw new Error(
        'Watch-Together relay URL must use ws:// or wss:// without credentials, fragments, or control characters',
      );
    }
    const relay = params.relay.trim();
    if (!isValidWsRelayUrl(relay)) {
      throw new Error(
        'Watch-Together relay URL must use ws:// or wss:// without credentials, fragments, or control characters',
      );
    }
    search.set('relay', relay);
  }
  if (params.token !== undefined && params.token.trim().length > 0) {
    if (CONTROL_CHAR_RE.test(params.token)) {
      throw new Error(
        `Watch-Together token must be <= ${MAX_ROOM_TOKEN_LENGTH} characters without control characters`,
      );
    }
    const token = params.token.trim();
    if (!isValidRoomToken(token)) {
      throw new Error(
        `Watch-Together token must be <= ${MAX_ROOM_TOKEN_LENGTH} characters without control characters`,
      );
    }
    search.set('token', token);
  }
  if (params.name !== undefined) {
    const sanitizedName = sanitizeRoomDisplayName(params.name);
    if (sanitizedName !== undefined) {
      search.set('name', sanitizedName);
    }
  }
  return `${FLOATPLAY_URI_PREFIX}room?${search.toString()}`;
}

/** Parses and validates a `floatplay://` deep-link URI. */
export function parseFloatPlayUri(
  uri: string,
  options?: { allowFileUrl?: boolean },
): ValidationResult<ParsedFloatPlayUri> {
  if (typeof uri !== 'string' || uri.trim().length === 0) {
    return fail(['URI must be a non-empty string']);
  }

  let parsed: URL;
  try {
    parsed = new URL(uri);
  } catch {
    return fail(['Malformed URI']);
  }

  if (parsed.protocol !== `${FLOATPLAY_URI_SCHEME}:`) {
    return fail([`Unsupported URI scheme "${parsed.protocol}"; expected "${FLOATPLAY_URI_SCHEME}:"`]);
  }

  const rawAction = (parsed.hostname || parsed.pathname.replace(/^\/+/, '')).toLowerCase();
  if (rawAction === 'wake') {
    const origin = parsed.searchParams.get('origin') ?? undefined;
    const client = parsed.searchParams.get('client') ?? undefined;
    return {
      ok: true,
      value: {
        action: 'wake',
        ...(origin !== undefined ? { origin } : {}),
        ...(client !== undefined ? { client } : {}),
      },
    };
  }

  if (rawAction === 'room') {
    const rawPathCode = parsed.pathname.replace(/^\/+/, '').split('/')[0]?.trim() ?? '';
    let pathCode = rawPathCode;
    if (rawPathCode.includes('%')) {
      try {
        pathCode = decodeURIComponent(rawPathCode);
      } catch {
        return fail(['Room URI path code contains malformed percent-encoding']);
      }
    }
    const rawCode = normalizeRoomCode(parsed.searchParams.get('code') ?? pathCode);
    if (!isValidNormalizedRoomCode(rawCode)) {
      return fail(['Room URI requires a valid "code" parameter or path segment']);
    }
    const rawRelay = parsed.searchParams.get('relay');
    if (rawRelay !== null && CONTROL_CHAR_RE.test(rawRelay)) {
      return fail([
        'Room URI "relay" must use ws:// or wss:// without credentials, fragments, or control characters',
      ]);
    }
    const relay = rawRelay?.trim() || undefined;
    if (relay !== undefined && !isValidWsRelayUrl(relay)) {
      return fail([
        'Room URI "relay" must use ws:// or wss:// without credentials, fragments, or control characters',
      ]);
    }
    const rawToken = parsed.searchParams.get('token');
    if (rawToken !== null && CONTROL_CHAR_RE.test(rawToken)) {
      return fail([
        `Room URI "token" must be <= ${MAX_ROOM_TOKEN_LENGTH} characters without control characters`,
      ]);
    }
    const token = rawToken?.trim() || undefined;
    if (token !== undefined && !isValidRoomToken(token)) {
      return fail([
        `Room URI "token" must be <= ${MAX_ROOM_TOKEN_LENGTH} characters without control characters`,
      ]);
    }
    const rawName = parsed.searchParams.get('name');
    const name = rawName !== null ? sanitizeRoomDisplayName(rawName) : undefined;
    return {
      ok: true,
      value: {
        action: 'room',
        code: rawCode,
        ...(relay !== undefined ? { relay } : {}),
        ...(token !== undefined ? { token } : {}),
        ...(name !== undefined ? { name } : {}),
      },
    };
  }

  if (rawAction !== 'play' && rawAction !== 'open' && rawAction !== 'queue') {
    return fail([`Unsupported floatplay:// action "${rawAction}"`]);
  }

  const urlParam = parsed.searchParams.get('url');
  if (!urlParam) {
    return fail(['Missing required "url" query parameter']);
  }

  const candidate: Record<string, unknown> = { url: urlParam };
  const audioUrl = parsed.searchParams.get('audioUrl');
  if (audioUrl !== null && audioUrl.trim().length > 0) candidate.audioUrl = audioUrl;

  const title = parsed.searchParams.get('title');
  if (title !== null) candidate.title = title;

  const imdbId = parsed.searchParams.get('imdbId');
  if (imdbId !== null) candidate.imdbId = imdbId;

  const mediaType = parsed.searchParams.get('mediaType');
  if (mediaType !== null) candidate.mediaType = mediaType;

  const sourceOrigin = parsed.searchParams.get('sourceOrigin');
  if (sourceOrigin !== null) candidate.sourceOrigin = sourceOrigin;

  const playbackBackend = parsed.searchParams.get('playbackBackend');
  if (playbackBackend !== null) candidate.playbackBackend = playbackBackend;

  const isLiveRaw = parsed.searchParams.get('isLive');
  if (isLiveRaw !== null) {
    if (isLiveRaw === 'true' || isLiveRaw === '1') {
      candidate.isLive = true;
    } else if (isLiveRaw === 'false' || isLiveRaw === '0') {
      candidate.isLive = false;
    } else {
      return fail(['Query parameter "isLive" must be a boolean']);
    }
  }

  const startTimeRaw = parsed.searchParams.get('startTimeSec') ?? parsed.searchParams.get('t');
  if (startTimeRaw !== null) {
    const num = Number(startTimeRaw);
    if (!Number.isFinite(num)) {
      return fail(['Query parameter "startTimeSec" must be a finite number']);
    }
    candidate.startTimeSec = num;
  }

  const seasonRaw = parsed.searchParams.get('season');
  if (seasonRaw !== null) {
    const num = Number(seasonRaw);
    if (!Number.isInteger(num)) {
      return fail(['Query parameter "season" must be an integer']);
    }
    candidate.season = num;
  }

  const episodeRaw = parsed.searchParams.get('episode');
  if (episodeRaw !== null) {
    const num = Number(episodeRaw);
    if (!Number.isInteger(num)) {
      return fail(['Query parameter "episode" must be an integer']);
    }
    candidate.episode = num;
  }

  const headersRaw = parsed.searchParams.get('headers');
  if (headersRaw !== null) {
    try {
      candidate.headers = JSON.parse(headersRaw);
    } catch {
      return fail(['Query parameter "headers" must be valid JSON']);
    }
  }

  const subtitlesRaw = parsed.searchParams.get('subtitles');
  if (subtitlesRaw !== null) {
    try {
      candidate.subtitles = JSON.parse(subtitlesRaw);
    } catch {
      return fail(['Query parameter "subtitles" must be valid JSON']);
    }
  }

  const validated = validateOpenMediaPayload(candidate, options);
  if (!validated.ok) {
    return validated;
  }

  if (rawAction === 'queue') {
    let resolveWithYtdlp: boolean | undefined;
    const resolveRaw = parsed.searchParams.get('resolveWithYtdlp');
    if (resolveRaw !== null) {
      if (resolveRaw === 'true' || resolveRaw === '1') {
        resolveWithYtdlp = true;
      } else if (resolveRaw === 'false' || resolveRaw === '0') {
        resolveWithYtdlp = false;
      } else {
        return fail(['Query parameter "resolveWithYtdlp" must be a boolean']);
      }
    }
    let playNext: boolean | undefined;
    const playNextRaw = parsed.searchParams.get('playNext');
    if (playNextRaw !== null) {
      if (playNextRaw === 'true' || playNextRaw === '1') {
        playNext = true;
      } else if (playNextRaw === 'false' || playNextRaw === '0') {
        playNext = false;
      } else {
        return fail(['Query parameter "playNext" must be a boolean']);
      }
    }
    let thumbnailUrl: string | undefined;
    const rawThumbnailUrl = parsed.searchParams.get('thumbnailUrl');
    if (rawThumbnailUrl !== null) {
      if (CONTROL_CHAR_RE.test(rawThumbnailUrl)) {
        return fail([
          `Query parameter "thumbnailUrl" must be an http:// or https:// URL <= ${MAX_THUMBNAIL_URL_LENGTH} characters without credentials, fragments, or control characters`,
        ]);
      }
      const trimmedThumbnailUrl = rawThumbnailUrl.trim();
      if (!isValidHttpThumbnailUrl(trimmedThumbnailUrl)) {
        return fail([
          `Query parameter "thumbnailUrl" must be an http:// or https:// URL <= ${MAX_THUMBNAIL_URL_LENGTH} characters without credentials, fragments, or control characters`,
        ]);
      }
      thumbnailUrl = trimmedThumbnailUrl;
    }
    let durationSec: number | undefined;
    const durationRaw = parsed.searchParams.get('durationSec');
    if (durationRaw !== null) {
      const trimmedDuration = durationRaw.trim();
      const num = trimmedDuration.length > 0 ? Number(trimmedDuration) : Number.NaN;
      if (!Number.isFinite(num) || num <= 0) {
        return fail(['Query parameter "durationSec" must be a finite number > 0']);
      }
      durationSec = num;
    }
    return {
      ok: true,
      value: {
        action: 'queue',
        payload: validated.value,
        ...(resolveWithYtdlp !== undefined ? { resolveWithYtdlp } : {}),
        ...(playNext !== undefined ? { playNext } : {}),
        ...(thumbnailUrl !== undefined ? { thumbnailUrl } : {}),
        ...(durationSec !== undefined ? { durationSec } : {}),
      },
    };
  }

  return {
    ok: true,
    value: {
      action: rawAction,
      payload: validated.value,
    },
  };
}

// ---------------------------------------------------------------------------
// Runtime Validation Helpers & Type Guards
// ---------------------------------------------------------------------------

export type ValidationResult<T> =
  | { ok: true; value: T }
  | { ok: false; errors: string[] };

const ALLOWED_MEDIA_PROTOCOLS = new Set([
  'http:',
  'https:',
  'rtsp:',
  'rtmp:',
  'rtmps:',
  'srt:',
  'udp:',
  'mms:',
  'mmsh:',
  'file:',
]);

const SUBTITLE_SOURCES = new Set([
  'embedded',
  'stremio',
  'opensubtitles',
  'ytdlp',
  'local',
  'external',
]);

const CONTEXT_PROFILE_KEY_TYPES = new Set(['domain', 'imdb', 'preset']);

function fail<T>(errors: string[]): ValidationResult<T> {
  return { ok: false, errors };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isFiniteNumber(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

function isFiniteInRange(value: unknown, min: number, max: number): value is number {
  return isFiniteNumber(value) && value >= min && value <= max;
}

function isNonEmptyString(value: unknown): value is string {
  return typeof value === 'string' && value.trim().length > 0;
}

function isStringEnum<T extends readonly string[]>(
  allowed: T,
  value: unknown,
): value is T[number] {
  return typeof value === 'string' && (allowed as readonly string[]).includes(value);
}

function validateMediaUrl(
  rawUrl: unknown,
  fieldName: string,
  options?: { allowFileUrl?: boolean },
): string | null {
  if (!isNonEmptyString(rawUrl)) {
    return `${fieldName} must be a non-empty string`;
  }

  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return `${fieldName} must be a valid URL`;
  }

  const protocol = parsed.protocol.toLowerCase();
  if (!ALLOWED_MEDIA_PROTOCOLS.has(protocol)) {
    return `${fieldName} uses unsupported protocol "${protocol}"`;
  }

  if (protocol === 'file:' && options?.allowFileUrl === false) {
    return `${fieldName} cannot use file:// for remote or web callers`;
  }

  return null;
}

function validateCropSetting(crop: unknown, errors: string[]): void {
  if (crop === 'auto') {
    return;
  }
  if (!isRecord(crop)) {
    errors.push('crop must be "auto" or { w, h, x, y }');
    return;
  }
  if (!isFiniteNumber(crop.w) || crop.w <= 0) {
    errors.push('crop.w must be a positive finite number');
  }
  if (!isFiniteNumber(crop.h) || crop.h <= 0) {
    errors.push('crop.h must be a positive finite number');
  }
  if (!isFiniteNumber(crop.x) || crop.x < 0) {
    errors.push('crop.x must be a non-negative finite number');
  }
  if (!isFiniteNumber(crop.y) || crop.y < 0) {
    errors.push('crop.y must be a non-negative finite number');
  }
}

function validateColorFields(
  color: unknown,
  partial: boolean,
  errors: string[],
): void {
  if (!isRecord(color)) {
    errors.push('color must be an object');
    return;
  }
  const fields: Array<keyof ColorSettings> = [
    'brightness',
    'contrast',
    'saturation',
    'gamma',
    'hue',
  ];
  for (const field of fields) {
    const val = color[field];
    if (val === undefined) {
      if (!partial) {
        errors.push(`color.${field} is required`);
      }
      continue;
    }
    if (!isFiniteInRange(val, -100, 100)) {
      errors.push(`color.${field} must be between -100 and 100`);
    }
  }
}

function validateSilenceSkipFields(
  silenceSkip: unknown,
  partial: boolean,
  errors: string[],
): void {
  if (!isRecord(silenceSkip)) {
    errors.push('silenceSkip must be an object');
    return;
  }
  if (silenceSkip.enabled === undefined) {
    if (!partial) errors.push('silenceSkip.enabled is required');
  } else if (typeof silenceSkip.enabled !== 'boolean') {
    errors.push('silenceSkip.enabled must be a boolean');
  }

  if (silenceSkip.thresholdDb === undefined) {
    if (!partial) errors.push('silenceSkip.thresholdDb is required');
  } else if (!isFiniteInRange(silenceSkip.thresholdDb, -90, 0)) {
    errors.push('silenceSkip.thresholdDb must be between -90 and 0');
  }

  if (silenceSkip.minSilenceSec === undefined) {
    if (!partial) errors.push('silenceSkip.minSilenceSec is required');
  } else if (!isFiniteNumber(silenceSkip.minSilenceSec) || silenceSkip.minSilenceSec <= 0 || silenceSkip.minSilenceSec > 30) {
    errors.push('silenceSkip.minSilenceSec must be > 0 and <= 30');
  }

  if (silenceSkip.skipSpeed === undefined) {
    if (!partial) errors.push('silenceSkip.skipSpeed is required');
  } else if (!isFiniteInRange(silenceSkip.skipSpeed, 0.5, 16)) {
    errors.push('silenceSkip.skipSpeed must be between 0.5 and 16');
  }
}

function validateAudioFields(
  audio: unknown,
  partial: boolean,
  errors: string[],
): void {
  if (!isRecord(audio)) {
    errors.push('audio must be an object');
    return;
  }
  if (audio.volume === undefined) {
    if (!partial) errors.push('audio.volume is required');
  } else if (!isFiniteInRange(audio.volume, VOLUME_MIN, VOLUME_MAX)) {
    errors.push(`audio.volume must be between ${VOLUME_MIN} and ${VOLUME_MAX}`);
  }

  if (audio.nightMode === undefined) {
    if (!partial) errors.push('audio.nightMode is required');
  } else if (typeof audio.nightMode !== 'boolean') {
    errors.push('audio.nightMode must be a boolean');
  }

  if (audio.eqBandsDb === undefined) {
    if (!partial) errors.push('audio.eqBandsDb is required');
  } else if (
    !Array.isArray(audio.eqBandsDb) ||
    audio.eqBandsDb.length !== 10 ||
    !audio.eqBandsDb.every((band) => isFiniteInRange(band, -24, 24))
  ) {
    errors.push('audio.eqBandsDb must be a 10-element array of numbers between -24 and 24');
  }

  if (audio.delayMs === undefined) {
    if (!partial) errors.push('audio.delayMs is required');
  } else if (!isFiniteInRange(audio.delayMs, -10000, 10000)) {
    errors.push('audio.delayMs must be between -10000 and 10000');
  }
}

function isHexColor(value: unknown): value is string {
  return typeof value === 'string' && /^#(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$/.test(value);
}

function validateSubtitleStyleFields(
  subtitle: unknown,
  errors: string[],
): void {
  if (!isRecord(subtitle)) {
    errors.push('subtitle must be an object');
    return;
  }
  if (
    subtitle.scale !== undefined &&
    !isFiniteInRange(subtitle.scale, SUBTITLE_SCALE_MIN, SUBTITLE_SCALE_MAX)
  ) {
    errors.push(`subtitle.scale must be between ${SUBTITLE_SCALE_MIN} and ${SUBTITLE_SCALE_MAX}`);
  }
  if (
    subtitle.pos !== undefined &&
    !isFiniteInRange(subtitle.pos, SUBTITLE_POS_MIN, SUBTITLE_POS_MAX)
  ) {
    errors.push(`subtitle.pos must be between ${SUBTITLE_POS_MIN} and ${SUBTITLE_POS_MAX}`);
  }
  if (subtitle.bgOpacity !== undefined && !isFiniteInRange(subtitle.bgOpacity, 0, 1)) {
    errors.push('subtitle.bgOpacity must be between 0 and 1');
  }
  if (
    subtitle.outlineSize !== undefined &&
    !isFiniteInRange(subtitle.outlineSize, SUBTITLE_OUTLINE_MIN, SUBTITLE_OUTLINE_MAX)
  ) {
    errors.push(
      `subtitle.outlineSize must be between ${SUBTITLE_OUTLINE_MIN} and ${SUBTITLE_OUTLINE_MAX}`,
    );
  }
  if (subtitle.color !== undefined && !isHexColor(subtitle.color)) {
    errors.push('subtitle.color must be a #RRGGBB or #AARRGGBB hex color');
  }
  if (subtitle.outlineColor !== undefined && !isHexColor(subtitle.outlineColor)) {
    errors.push('subtitle.outlineColor must be a #RRGGBB or #AARRGGBB hex color');
  }
  if (
    subtitle.secondaryPos !== undefined &&
    !isFiniteInRange(subtitle.secondaryPos, SUBTITLE_POS_MIN, SUBTITLE_POS_MAX)
  ) {
    errors.push(
      `subtitle.secondaryPos must be between ${SUBTITLE_POS_MIN} and ${SUBTITLE_POS_MAX}`,
    );
  }
  if (subtitle.autoScalePip !== undefined && typeof subtitle.autoScalePip !== 'boolean') {
    errors.push('subtitle.autoScalePip must be a boolean');
  }
}

function validateModifiersCore(
  value: unknown,
  partial: boolean,
  errors: string[],
): void {
  if (!isRecord(value)) {
    errors.push('VideoModifiers must be an object');
    return;
  }

  if (value.speed === undefined) {
    if (!partial) errors.push('speed is required');
  } else if (!isFiniteInRange(value.speed, SPEED_MIN, SPEED_MAX)) {
    errors.push(`speed must be between ${SPEED_MIN} and ${SPEED_MAX}`);
  }

  if (value.pitchCorrection === undefined) {
    if (!partial) errors.push('pitchCorrection is required');
  } else if (!isPitchCorrectionMode(value.pitchCorrection)) {
    errors.push('pitchCorrection must be "scaletempo2" or "rubberband"');
  }

  if (value.silenceSkip === undefined) {
    if (!partial) errors.push('silenceSkip is required');
  } else {
    validateSilenceSkipFields(value.silenceSkip, partial, errors);
  }

  if (value.zoom === undefined) {
    if (!partial) errors.push('zoom is required');
  } else if (!isFiniteInRange(value.zoom, -5, 5)) {
    errors.push('zoom must be between -5 and 5');
  }

  if (value.panX === undefined) {
    if (!partial) errors.push('panX is required');
  } else if (!isFiniteInRange(value.panX, -5, 5)) {
    errors.push('panX must be between -5 and 5');
  }

  if (value.panY === undefined) {
    if (!partial) errors.push('panY is required');
  } else if (!isFiniteInRange(value.panY, -5, 5)) {
    errors.push('panY must be between -5 and 5');
  }

  if (value.crop !== undefined) {
    validateCropSetting(value.crop, errors);
  }

  if (value.aspectOverride !== undefined && !isNonEmptyString(value.aspectOverride)) {
    errors.push('aspectOverride must be a non-empty string when provided');
  }

  if (value.rotateDeg === undefined) {
    if (!partial) errors.push('rotateDeg is required');
  } else if (!isFiniteNumber(value.rotateDeg) || value.rotateDeg < 0 || value.rotateDeg >= 360) {
    errors.push('rotateDeg must be >= 0 and < 360');
  }

  if (value.flipH === undefined) {
    if (!partial) errors.push('flipH is required');
  } else if (typeof value.flipH !== 'boolean') {
    errors.push('flipH must be a boolean');
  }

  if (value.flipV === undefined) {
    if (!partial) errors.push('flipV is required');
  } else if (typeof value.flipV !== 'boolean') {
    errors.push('flipV must be a boolean');
  }

  if (value.color === undefined) {
    if (!partial) errors.push('color is required');
  } else {
    validateColorFields(value.color, partial, errors);
  }

  if (value.sharpen === undefined) {
    if (!partial) errors.push('sharpen is required');
  } else if (!isFiniteInRange(value.sharpen, 0, 5)) {
    errors.push('sharpen must be between 0 and 5');
  }

  if (value.deband === undefined) {
    if (!partial) errors.push('deband is required');
  } else if (typeof value.deband !== 'boolean') {
    errors.push('deband must be a boolean');
  }

  if (value.shaderPreset === undefined) {
    if (!partial) errors.push('shaderPreset is required');
  } else if (!isShaderPreset(value.shaderPreset)) {
    errors.push('shaderPreset must be a valid preset');
  }

  if (value.audio === undefined) {
    if (!partial) errors.push('audio is required');
  } else {
    validateAudioFields(value.audio, partial, errors);
  }

  if (value.subDelayMs === undefined) {
    if (!partial) errors.push('subDelayMs is required');
  } else if (!isFiniteInRange(value.subDelayMs, -60000, 60000)) {
    errors.push('subDelayMs must be between -60000 and 60000');
  }

  if (value.subtitle !== undefined) {
    validateSubtitleStyleFields(value.subtitle, errors);
  }
}

export function isWindowMode(value: unknown): value is WindowMode {
  return isStringEnum(WINDOW_MODES, value);
}

export function isPitchCorrectionMode(value: unknown): value is PitchCorrectionMode {
  return isStringEnum(PITCH_CORRECTION_MODES, value);
}

export function isShaderPreset(value: unknown): value is ShaderPreset {
  return isStringEnum(SHADER_PRESETS, value);
}

export function isTrackType(value: unknown): value is TrackType {
  return isStringEnum(TRACK_TYPES, value);
}

export function isPlaybackBackend(value: unknown): value is PlaybackBackend {
  return isStringEnum(PLAYBACK_BACKENDS, value);
}

export function isPlatformOs(value: unknown): value is PlatformOs {
  return isStringEnum(PLATFORM_OS_VALUES, value);
}

export function isDisplayServer(value: unknown): value is DisplayServer {
  return isStringEnum(DISPLAY_SERVERS, value);
}

export function isWebviewDrmSupport(value: unknown): value is WebviewDrmSupport {
  return isStringEnum(WEBVIEW_DRM_SUPPORTS, value);
}

export function isBufferPreset(value: unknown): value is BufferPreset {
  return isStringEnum(BUFFER_PRESETS, value);
}

export function isPlatformCapabilities(value: unknown): value is PlatformCapabilities {
  if (!isRecord(value)) return false;
  return (
    isPlatformOs(value.os) &&
    isDisplayServer(value.displayServer) &&
    typeof value.supportsExcludeFromCapture === 'boolean' &&
    typeof value.supportsScreenShareMode === 'boolean' &&
    typeof value.supportsGameHook === 'boolean' &&
    isWebviewDrmSupport(value.webviewDrmSupport) &&
    (value.primaryModifierLabel === 'Ctrl' || value.primaryModifierLabel === 'Cmd')
  );
}

export function isSubtitleInput(
  value: unknown,
  options?: { allowFileUrl?: boolean },
): value is SubtitleInput {
  if (!isRecord(value)) return false;
  if (validateMediaUrl(value.url, 'subtitle.url', options) !== null) return false;
  if (!isNonEmptyString(value.lang) || !isNonEmptyString(value.label)) return false;
  if (value.isDefault !== undefined && typeof value.isDefault !== 'boolean') return false;
  if (value.source !== undefined && (typeof value.source !== 'string' || !SUBTITLE_SOURCES.has(value.source))) {
    return false;
  }
  return true;
}

/** Validates an `OpenMediaPayload` and collects descriptive error messages. */
export function validateOpenMediaPayload(
  value: unknown,
  options?: { allowFileUrl?: boolean },
): ValidationResult<OpenMediaPayload> {
  if (!isRecord(value)) {
    return fail(['OpenMediaPayload must be an object']);
  }

  const errors: string[] = [];
  const urlErr = validateMediaUrl(value.url, 'url', options);
  if (urlErr !== null) {
    errors.push(urlErr);
  }

  if (value.audioUrl !== undefined) {
    const audioErr = validateMediaUrl(value.audioUrl, 'audioUrl', options);
    if (audioErr !== null) {
      errors.push(audioErr);
    }
  }

  if (value.title !== undefined && typeof value.title !== 'string') {
    errors.push('title must be a string');
  }

  if (value.headers !== undefined) {
    if (!isRecord(value.headers)) {
      errors.push('headers must be a string-to-string record');
    } else {
      for (const [k, v] of Object.entries(value.headers)) {
        if (!isNonEmptyString(k) || typeof v !== 'string') {
          errors.push(`headers["${k}"] must map a non-empty header name to a string value`);
        }
      }
    }
  }

  if (value.subtitles !== undefined) {
    if (!Array.isArray(value.subtitles)) {
      errors.push('subtitles must be an array');
    } else {
      value.subtitles.forEach((sub, idx) => {
        if (!isSubtitleInput(sub, options)) {
          errors.push(`subtitles[${idx}] must be a valid SubtitleInput`);
        }
      });
    }
  }

  if (value.imdbId !== undefined && !isNonEmptyString(value.imdbId)) {
    errors.push('imdbId must be a non-empty string');
  }

  if (
    value.mediaType !== undefined &&
    value.mediaType !== 'movie' &&
    value.mediaType !== 'series'
  ) {
    errors.push('mediaType must be "movie" or "series"');
  }

  if (value.season !== undefined && (!Number.isInteger(value.season) || (value.season as number) < 0)) {
    errors.push('season must be a non-negative integer');
  }

  if (value.episode !== undefined && (!Number.isInteger(value.episode) || (value.episode as number) < 0)) {
    errors.push('episode must be a non-negative integer');
  }

  if (
    value.startTimeSec !== undefined &&
    (!isFiniteNumber(value.startTimeSec) || value.startTimeSec < 0)
  ) {
    errors.push('startTimeSec must be a non-negative finite number');
  }

  if (value.isLive !== undefined && typeof value.isLive !== 'boolean') {
    errors.push('isLive must be a boolean');
  }

  if (value.sourceOrigin !== undefined && typeof value.sourceOrigin !== 'string') {
    errors.push('sourceOrigin must be a string');
  }

  if (value.playbackBackend !== undefined && !isPlaybackBackend(value.playbackBackend)) {
    errors.push('playbackBackend must be "mpv" or "webview"');
  }

  return errors.length > 0 ? fail(errors) : { ok: true, value: value as unknown as OpenMediaPayload };
}

export function isOpenMediaPayload(
  value: unknown,
  options?: { allowFileUrl?: boolean },
): value is OpenMediaPayload {
  return validateOpenMediaPayload(value, options).ok;
}

/** Validates a complete `VideoModifiers` object. */
export function validateVideoModifiers(value: unknown): ValidationResult<VideoModifiers> {
  const errors: string[] = [];
  validateModifiersCore(value, false, errors);
  return errors.length > 0 ? fail(errors) : { ok: true, value: value as VideoModifiers };
}

export function isVideoModifiers(value: unknown): value is VideoModifiers {
  return validateVideoModifiers(value).ok;
}

/** Validates a partial `VideoModifiers` patch object. */
export function validatePartialVideoModifiers(
  value: unknown,
): ValidationResult<PartialVideoModifiers> {
  const errors: string[] = [];
  validateModifiersCore(value, true, errors);
  return errors.length > 0 ? fail(errors) : { ok: true, value: value as PartialVideoModifiers };
}

export function isPartialVideoModifiers(value: unknown): value is PartialVideoModifiers {
  return validatePartialVideoModifiers(value).ok;
}

export function isSkipSegment(value: unknown): value is SkipSegment {
  if (!isRecord(value)) return false;
  if (!isNonEmptyString(value.id)) return false;
  if (!isFiniteNumber(value.startSec) || !isFiniteNumber(value.endSec)) return false;
  if (value.startSec < 0 || value.endSec < value.startSec) return false;
  if (!isStringEnum(SKIP_SEGMENT_CATEGORIES, value.category)) return false;
  if (!isStringEnum(SKIP_SEGMENT_SOURCES, value.source)) return false;
  if (value.label !== undefined && typeof value.label !== 'string') return false;
  if (value.autoSkip !== undefined && typeof value.autoSkip !== 'boolean') return false;
  if (
    value.actionType !== undefined &&
    value.actionType !== 'skip' &&
    value.actionType !== 'mute' &&
    value.actionType !== 'poi'
  ) {
    return false;
  }
  return true;
}

export function isTrackInfo(value: unknown): value is TrackInfo {
  if (!isRecord(value)) return false;
  if (!Number.isInteger(value.id) || (value.id as number) < 0) return false;
  if (!isTrackType(value.type)) return false;
  if (typeof value.selected !== 'boolean') return false;
  if (value.title !== undefined && typeof value.title !== 'string') return false;
  if (value.lang !== undefined && typeof value.lang !== 'string') return false;
  if (value.codec !== undefined && typeof value.codec !== 'string') return false;
  return true;
}

export function isChapterInfo(value: unknown): value is ChapterInfo {
  if (!isRecord(value)) return false;
  if (!Number.isInteger(value.index) || (value.index as number) < 0) return false;
  if (typeof value.title !== 'string') return false;
  if (!isFiniteNumber(value.startSec) || value.startSec < 0) return false;
  if (
    value.endSec !== undefined &&
    (!isFiniteNumber(value.endSec) || value.endSec < value.startSec)
  ) {
    return false;
  }
  return true;
}

export function isBookmark(value: unknown): value is Bookmark {
  if (!isRecord(value)) return false;
  if (!isNonEmptyString(value.id) || !isNonEmptyString(value.mediaKey)) return false;
  if (!isFiniteNumber(value.timeSec) || value.timeSec < 0) return false;
  if (!isNonEmptyString(value.label) || !isNonEmptyString(value.createdAt)) return false;
  if (value.note !== undefined && typeof value.note !== 'string') return false;
  return true;
}

export function isContextProfile(value: unknown): value is ContextProfile {
  if (!isRecord(value)) return false;
  if (!isNonEmptyString(value.id) || !isNonEmptyString(value.key) || !isNonEmptyString(value.name)) {
    return false;
  }
  if (typeof value.keyType !== 'string' || !CONTEXT_PROFILE_KEY_TYPES.has(value.keyType)) {
    return false;
  }
  if (!isPartialVideoModifiers(value.modifiers)) return false;
  if (value.autoSkipCategories !== undefined) {
    if (
      !Array.isArray(value.autoSkipCategories) ||
      !value.autoSkipCategories.every((cat) => isStringEnum(SKIP_SEGMENT_CATEGORIES, cat))
    ) {
      return false;
    }
  }
  if (!isNonEmptyString(value.updatedAt)) return false;
  return true;
}

export function isGameProcessInfo(value: unknown): value is GameProcessInfo {
  if (!isRecord(value)) return false;
  if (!Number.isInteger(value.pid) || (value.pid as number) <= 0) return false;
  if (!isNonEmptyString(value.exeName) || typeof value.windowTitle !== 'string') return false;
  if (typeof value.blockedByAntiCheat !== 'boolean') return false;
  if (value.graphicsApi !== undefined && !isStringEnum(GRAPHICS_APIS, value.graphicsApi)) {
    return false;
  }
  if (value.isFullscreen !== undefined && typeof value.isFullscreen !== 'boolean') return false;
  if (value.antiCheatReason !== undefined && typeof value.antiCheatReason !== 'string') return false;
  if (value.attached !== undefined && typeof value.attached !== 'boolean') return false;
  return true;
}

export function isPlaybackState(value: unknown): value is PlaybackState {
  if (!isRecord(value)) return false;
  if (typeof value.idle !== 'boolean') return false;
  if (value.media !== null && !isOpenMediaPayload(value.media)) return false;
  if (!isFiniteNumber(value.timePosSec) || value.timePosSec < 0) return false;
  if (!isFiniteNumber(value.durationSec) || value.durationSec < 0) return false;
  if (
    typeof value.paused !== 'boolean' ||
    typeof value.buffering !== 'boolean' ||
    typeof value.eofReached !== 'boolean' ||
    typeof value.silenceActive !== 'boolean' ||
    typeof value.holdBoostActive !== 'boolean'
  ) {
    return false;
  }
  if (value.loading !== undefined && typeof value.loading !== 'boolean') return false;
  if (value.isLive !== undefined && typeof value.isLive !== 'boolean') return false;
  if (
    value.bufferedSec !== undefined &&
    (!isFiniteNumber(value.bufferedSec) || value.bufferedSec < 0)
  ) {
    return false;
  }
  if (value.bufferingPercent !== undefined && !isFiniteInRange(value.bufferingPercent, 0, 100)) {
    return false;
  }
  if (value.bufferingReason !== undefined && typeof value.bufferingReason !== 'string') {
    return false;
  }
  if (!isWindowMode(value.windowMode)) return false;
  if (!isFiniteInRange(value.opacity, OPACITY_MIN, OPACITY_MAX)) return false;
  if (!isVideoModifiers(value.modifiers)) return false;
  if (!isFiniteNumber(value.effectiveSpeed) || value.effectiveSpeed <= 0) return false;
  if (!Array.isArray(value.tracks) || !value.tracks.every(isTrackInfo)) return false;
  if (!Array.isArray(value.chapters) || !value.chapters.every(isChapterInfo)) return false;
  if (!Array.isArray(value.skipSegments) || !value.skipSegments.every(isSkipSegment)) return false;
  if (!isRecord(value.abLoop) || typeof value.abLoop.enabled !== 'boolean') return false;
  if (value.abLoop.aSec !== null && !isFiniteNumber(value.abLoop.aSec)) return false;
  if (value.abLoop.bSec !== null && !isFiniteNumber(value.abLoop.bSec)) return false;
  if (value.attachedGame !== null && !isGameProcessInfo(value.attachedGame)) return false;
  if (value.playbackBackend !== undefined && !isPlaybackBackend(value.playbackBackend)) {
    return false;
  }
  if (value.excludeFromCapture !== undefined && typeof value.excludeFromCapture !== 'boolean') {
    return false;
  }
  if (value.screenShareMode !== undefined && typeof value.screenShareMode !== 'boolean') {
    return false;
  }
  if (
    value.secondarySubId !== undefined &&
    value.secondarySubId !== null &&
    (!Number.isInteger(value.secondarySubId) || (value.secondarySubId as number) < 0)
  ) {
    return false;
  }
  if (value.error !== undefined && value.error !== null && typeof value.error !== 'string') {
    return false;
  }
  return true;
}

/** Validates an incoming client-to-player `RpcRequest` payload. */
export function validateRpcRequest(
  value: unknown,
  options?: { allowFileUrl?: boolean },
): ValidationResult<RpcRequest> {
  if (!isRecord(value) || !isNonEmptyString(value.type)) {
    return fail(['RpcRequest must be an object with a non-empty string "type"']);
  }

  if (value.requestId !== undefined && !isNonEmptyString(value.requestId)) {
    return fail(['requestId must be a non-empty string when provided']);
  }

  switch (value.type) {
    case 'hello':
      if (!isNonEmptyString(value.clientName)) {
        return fail(['hello.clientName must be a non-empty string']);
      }
      return { ok: true, value: value as unknown as RpcRequest };

    case 'ping':
    case 'getState':
    case 'togglePause':
    case 'resetModifiers':
      return { ok: true, value: value as unknown as RpcRequest };

    case 'closeMedia':
      if (value.exitApp !== undefined && typeof value.exitApp !== 'boolean') {
        return fail(['closeMedia.exitApp must be a boolean']);
      }
      return { ok: true, value: value as unknown as RpcRequest };

    case 'openMedia': {
      const payloadRes = validateOpenMediaPayload(value.payload, options);
      if (!payloadRes.ok) return payloadRes;
      if (value.resolveWithYtdlp !== undefined && typeof value.resolveWithYtdlp !== 'boolean') {
        return fail(['openMedia.resolveWithYtdlp must be a boolean']);
      }
      return { ok: true, value: value as unknown as RpcRequest };
    }

    case 'addToQueue': {
      const payloadRes = validateOpenMediaPayload(value.payload, options);
      if (!payloadRes.ok) return payloadRes;
      if (value.resolveWithYtdlp !== undefined && typeof value.resolveWithYtdlp !== 'boolean') {
        return fail(['addToQueue.resolveWithYtdlp must be a boolean']);
      }
      if (value.playNext !== undefined && typeof value.playNext !== 'boolean') {
        return fail(['addToQueue.playNext must be a boolean']);
      }
      if (value.thumbnailUrl !== undefined && !isValidHttpThumbnailUrl(value.thumbnailUrl)) {
        return fail([
          `addToQueue.thumbnailUrl must be an http:// or https:// URL <= ${MAX_THUMBNAIL_URL_LENGTH} characters without credentials, fragments, or control characters`,
        ]);
      }
      if (
        value.durationSec !== undefined &&
        (!isFiniteNumber(value.durationSec) || value.durationSec <= 0)
      ) {
        return fail(['addToQueue.durationSec must be a finite number > 0']);
      }
      return { ok: true, value: value as unknown as RpcRequest };
    }

    case 'setPaused':
      if (typeof value.paused !== 'boolean') {
        return fail(['setPaused.paused must be a boolean']);
      }
      return { ok: true, value: value as unknown as RpcRequest };

    case 'seek':
      if (!isFiniteNumber(value.timeSec)) {
        return fail(['seek.timeSec must be a finite number']);
      }
      if (!value.relative && value.timeSec < 0) {
        return fail(['seek.timeSec must be >= 0 for absolute seeks']);
      }
      if (value.relative !== undefined && typeof value.relative !== 'boolean') {
        return fail(['seek.relative must be a boolean']);
      }
      return { ok: true, value: value as unknown as RpcRequest };

    case 'frameStep':
      if (value.direction !== 'forward' && value.direction !== 'backward') {
        return fail(['frameStep.direction must be "forward" or "backward"']);
      }
      return { ok: true, value: value as unknown as RpcRequest };

    case 'setModifiers': {
      const modRes = validatePartialVideoModifiers(value.modifiers);
      if (!modRes.ok) return modRes;
      return { ok: true, value: value as unknown as RpcRequest };
    }

    case 'setWindowMode':
      if (!isWindowMode(value.mode)) {
        return fail(['setWindowMode.mode must be a valid WindowMode']);
      }
      return { ok: true, value: value as unknown as RpcRequest };

    case 'setOpacity':
      if (!isFiniteInRange(value.opacity, OPACITY_MIN, OPACITY_MAX)) {
        return fail([`setOpacity.opacity must be between ${OPACITY_MIN} and ${OPACITY_MAX}`]);
      }
      return { ok: true, value: value as unknown as RpcRequest };

    case 'selectTrack':
      if (!isTrackType(value.trackType)) {
        return fail(['selectTrack.trackType must be "video", "audio", or "sub"']);
      }
      if (value.trackId !== null && (!Number.isInteger(value.trackId) || (value.trackId as number) < 0)) {
        return fail(['selectTrack.trackId must be null or a non-negative integer']);
      }
      return { ok: true, value: value as unknown as RpcRequest };

    case 'addSubtitle':
      if (!isSubtitleInput(value.subtitle, options)) {
        return fail(['addSubtitle.subtitle must be a valid SubtitleInput']);
      }
      return { ok: true, value: value as unknown as RpcRequest };

    default:
      return fail([`Unsupported RpcRequest type "${String(value.type)}"`]);
  }
}

export function isRpcRequest(
  value: unknown,
  options?: { allowFileUrl?: boolean },
): value is RpcRequest {
  return validateRpcRequest(value, options).ok;
}

/** Validates an outbound player-to-client `RpcEvent` payload. */
export function validateRpcEvent(value: unknown): ValidationResult<RpcEvent> {
  if (!isRecord(value) || !isNonEmptyString(value.type)) {
    return fail(['RpcEvent must be an object with a non-empty string "type"']);
  }

  switch (value.type) {
    case 'ready':
      if (
        !isNonEmptyString(value.version) ||
        !Number.isInteger(value.rpcPort) ||
        typeof value.authenticated !== 'boolean'
      ) {
        return fail(['ready event requires version, integer rpcPort, and boolean authenticated']);
      }
      return { ok: true, value: value as unknown as RpcEvent };

    case 'pong':
      if (!isFiniteNumber(value.timestampMs)) {
        return fail(['pong.timestampMs must be a finite number']);
      }
      return { ok: true, value: value as unknown as RpcEvent };

    case 'ack':
      if (!isNonEmptyString(value.requestId) || value.ok !== true) {
        return fail(['ack requires non-empty requestId and ok: true']);
      }
      return { ok: true, value: value as unknown as RpcEvent };

    case 'error':
      if (!isNonEmptyString(value.code) || !isNonEmptyString(value.message)) {
        return fail(['error event requires non-empty code and message']);
      }
      return { ok: true, value: value as unknown as RpcEvent };

    case 'authRequired':
      if (!isNonEmptyString(value.origin) || !isNonEmptyString(value.message)) {
        return fail(['authRequired event requires non-empty origin and message']);
      }
      return { ok: true, value: value as unknown as RpcEvent };

    case 'authResult':
      if (!isNonEmptyString(value.origin) || typeof value.approved !== 'boolean') {
        return fail(['authResult event requires non-empty origin and boolean approved']);
      }
      return { ok: true, value: value as unknown as RpcEvent };

    case 'state':
      if (!isPlaybackState(value.state)) {
        return fail(['state event requires a valid PlaybackState']);
      }
      return { ok: true, value: value as unknown as RpcEvent };

    case 'timePos':
      if (!isFiniteNumber(value.timePosSec) || value.timePosSec < 0) {
        return fail(['timePos.timePosSec must be a non-negative finite number']);
      }
      if (
        value.durationSec !== undefined &&
        (!isFiniteNumber(value.durationSec) || value.durationSec < 0)
      ) {
        return fail(['timePos.durationSec must be a non-negative finite number']);
      }
      if (
        value.bufferedSec !== undefined &&
        (!isFiniteNumber(value.bufferedSec) || value.bufferedSec < 0)
      ) {
        return fail(['timePos.bufferedSec must be a non-negative finite number']);
      }
      return { ok: true, value: value as unknown as RpcEvent };

    case 'paused':
      if (typeof value.paused !== 'boolean') {
        return fail(['paused.paused must be a boolean']);
      }
      return { ok: true, value: value as unknown as RpcEvent };

    case 'speed':
      if (!isFiniteNumber(value.speed) || !isFiniteNumber(value.effectiveSpeed)) {
        return fail(['speed event requires finite speed and effectiveSpeed']);
      }
      return { ok: true, value: value as unknown as RpcEvent };

    case 'tracksChanged':
      if (!Array.isArray(value.tracks) || !value.tracks.every(isTrackInfo)) {
        return fail(['tracksChanged.tracks must be an array of TrackInfo']);
      }
      return { ok: true, value: value as unknown as RpcEvent };

    case 'skipSegments':
      if (!Array.isArray(value.segments) || !value.segments.every(isSkipSegment)) {
        return fail(['skipSegments.segments must be an array of SkipSegment']);
      }
      return { ok: true, value: value as unknown as RpcEvent };

    case 'queueChanged':
      if (!Number.isInteger(value.queueLength) || (value.queueLength as number) < 0) {
        return fail(['queueChanged.queueLength must be a non-negative integer']);
      }
      return { ok: true, value: value as unknown as RpcEvent };

    case 'windowModeChanged':
      if (!isWindowMode(value.mode)) {
        return fail(['windowModeChanged.mode must be a valid WindowMode']);
      }
      return { ok: true, value: value as unknown as RpcEvent };

    case 'closed':
      if (!isFiniteNumber(value.lastTimePosSec) || value.lastTimePosSec < 0) {
        return fail(['closed.lastTimePosSec must be a non-negative finite number']);
      }
      return { ok: true, value: value as unknown as RpcEvent };

    default:
      return fail([`Unsupported RpcEvent type "${String(value.type)}"`]);
  }
}

export function isRpcEvent(value: unknown): value is RpcEvent {
  return validateRpcEvent(value).ok;
}

/** Validates a shared `WatchTogetherMedia` descriptor (mirroring Rust `validate_watch_together_media`). */
export function validateWatchTogetherMedia(
  value: unknown,
): ValidationResult<WatchTogetherMedia> {
  if (!isRecord(value) || !isNonEmptyString(value.kind)) {
    return fail(['WatchTogetherMedia must be an object with a valid "kind"']);
  }
  const errors: string[] = [];

  switch (value.kind) {
    case 'stremio': {
      if (!isNonEmptyString(value.imdbId) || value.imdbId.trim().length > 64) {
        errors.push('stremio.imdbId must be a non-empty string up to 64 characters');
      }
      if (
        value.season !== undefined &&
        value.season !== null &&
        (!Number.isInteger(value.season) || (value.season as number) < 0)
      ) {
        errors.push('stremio.season must be a non-negative integer or null');
      }
      if (
        value.episode !== undefined &&
        value.episode !== null &&
        (!Number.isInteger(value.episode) || (value.episode as number) < 0)
      ) {
        errors.push('stremio.episode must be a non-negative integer or null');
      }
      if (value.infoHash !== undefined && value.infoHash !== null) {
        if (
          typeof value.infoHash !== 'string' ||
          !/^[0-9a-fA-F]{1,64}$/.test(value.infoHash.trim())
        ) {
          errors.push('stremio.infoHash must be a 1-64 character hex string or null');
        }
      }
      if (
        value.fileIdx !== undefined &&
        value.fileIdx !== null &&
        (!Number.isInteger(value.fileIdx) || (value.fileIdx as number) < 0)
      ) {
        errors.push('stremio.fileIdx must be a non-negative integer or null');
      }
      if (value.title !== undefined && value.title !== null && typeof value.title !== 'string') {
        errors.push('stremio.title must be a string or null');
      }
      break;
    }
    case 'youtube': {
      if (
        !isNonEmptyString(value.videoId) ||
        value.videoId.trim().length > 32 ||
        !/^[A-Za-z0-9_-]+$/.test(value.videoId.trim())
      ) {
        errors.push('youtube.videoId is invalid');
      }
      if (!isNonEmptyString(value.url)) {
        errors.push('youtube.url must be a non-empty string');
      } else {
        try {
          const parsed = new URL(value.url.trim());
          const host = parsed.hostname.toLowerCase();
          if (
            (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') ||
            !(host === 'youtube.com' || host.endsWith('.youtube.com') || host === 'youtu.be')
          ) {
            errors.push('youtube.url must be a canonical YouTube URL');
          }
        } catch {
          errors.push('youtube.url must be a valid URL');
        }
      }
      if (value.title !== undefined && value.title !== null && typeof value.title !== 'string') {
        errors.push('youtube.title must be a string or null');
      }
      if (value.isLive !== undefined && typeof value.isLive !== 'boolean') {
        errors.push('youtube.isLive must be a boolean');
      }
      break;
    }
    case 'streamUrl': {
      if (!isNonEmptyString(value.url)) {
        errors.push('streamUrl.url must be a non-empty string');
      } else {
        try {
          const parsed = new URL(value.url.trim());
          if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
            errors.push('streamUrl.url must use http:// or https://');
          }
          if (parsed.username !== '' || parsed.password !== '') {
            errors.push('streamUrl.url must not contain embedded credentials');
          }
        } catch {
          errors.push('streamUrl.url must be a valid URL');
        }
      }
      if (value.title !== undefined && value.title !== null && typeof value.title !== 'string') {
        errors.push('streamUrl.title must be a string or null');
      }
      if (value.isLive !== undefined && typeof value.isLive !== 'boolean') {
        errors.push('streamUrl.isLive must be a boolean');
      }
      break;
    }
    case 'localFile': {
      if (!isNonEmptyString(value.fileName) || value.fileName.trim().length > 255) {
        errors.push('localFile.fileName must be a valid basename up to 255 characters');
      }
      if (
        value.durationSec !== undefined &&
        value.durationSec !== null &&
        (!isFiniteNumber(value.durationSec) || value.durationSec < 0)
      ) {
        errors.push('localFile.durationSec must be a non-negative finite number or null');
      }
      if (
        value.fileSizeBytes !== undefined &&
        value.fileSizeBytes !== null &&
        (!Number.isInteger(value.fileSizeBytes) || (value.fileSizeBytes as number) < 0)
      ) {
        errors.push('localFile.fileSizeBytes must be a non-negative integer or null');
      }
      break;
    }
    default:
      errors.push(`Unsupported WatchTogetherMedia kind "${String(value.kind)}"`);
  }

  return errors.length > 0 ? fail(errors) : { ok: true, value: value as unknown as WatchTogetherMedia };
}

export function isWatchTogetherMedia(value: unknown): value is WatchTogetherMedia {
  return validateWatchTogetherMedia(value).ok;
}
