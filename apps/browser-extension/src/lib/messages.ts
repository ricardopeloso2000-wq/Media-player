import type {
  OpenMediaPayload,
  PartialVideoModifiers,
  PlaybackState,
  SubtitleInput,
  WindowMode,
} from '@floatplay/protocol';
import type { SniffedStream } from './sniffer.ts';
import type { StremioParsedState } from './stremio.ts';

export interface ActiveTabVideoState {
  hasVideo: boolean;
  currentTime: number;
  duration: number;
  paused: boolean;
  isLive?: boolean;
  src?: string;
  title?: string;
  thumbnailUrl?: string;
  subtitles: SubtitleInput[];
}

export interface PendingPermissionAction {
  nonce: string;
  action: 'popOut' | 'addToQueue';
  tabId: number;
  originPattern: string;
  preferredStreamUrl?: string;
  expiresAt: number;
}

export interface TabInspectionResponse {
  ok: true;
  extensionEnabled: boolean;
  hostPermissionMissing?: boolean;
  tabOriginPattern?: string;
  available: boolean;
  connected: boolean;
  authRequiredOrigin?: string;
  playbackState: PlaybackState | null;
  tabId: number | null;
  tabUrl: string | null;
  tabTitle: string | null;
  ytdlpPreferred: boolean;
  drmStreamingSite: boolean;
  streams: SniffedStream[];
  bestStream: SniffedStream | null;
  stremio: (StremioParsedState & { payload?: OpenMediaPayload | null }) | null;
  videoState: ActiveTabVideoState | null;
}

export type ControlAction =
  | { kind: 'setModifiers'; modifiers: PartialVideoModifiers }
  | { kind: 'resetModifiers' }
  | { kind: 'setWindowMode'; mode: WindowMode }
  | { kind: 'setOpacity'; opacity: number }
  | { kind: 'togglePause' }
  | { kind: 'seek'; timeSec: number; relative?: boolean }
  | { kind: 'closeMedia' }
  | { kind: 'reconnect' };

export type ExtensionRuntimeMessage =
  | {
      type: 'floatplay:getTabInfo';
      tabId?: number;
    }
  | {
      type: 'floatplay:popOut';
      payload?: Partial<OpenMediaPayload> & { url?: string };
      pageUrl?: string;
      pageTitle?: string;
      videoSrc?: string;
      startTimeSec?: number;
      isLive?: boolean;
      subtitles?: SubtitleInput[];
      resolveWithYtdlp?: boolean;
      preferredStreamUrl?: string;
      ensureScripts?: boolean;
      thumbnailUrl?: string;
      durationSec?: number;
    }
  | {
      type: 'floatplay:addToQueue';
      payload?: Partial<OpenMediaPayload> & { url?: string };
      pageUrl?: string;
      pageTitle?: string;
      videoSrc?: string;
      startTimeSec?: number;
      isLive?: boolean;
      subtitles?: SubtitleInput[];
      resolveWithYtdlp?: boolean;
      preferredStreamUrl?: string;
      playNext?: boolean;
      ensureScripts?: boolean;
      thumbnailUrl?: string;
      durationSec?: number;
    }
  | {
      type: 'floatplay:armPendingPermissionAction';
      pending: PendingPermissionAction;
    }
  | {
      type: 'floatplay:clearPendingPermissionAction';
      nonce: string;
    }
  | {
      type: 'floatplay:stremioState';
      stremio: StremioParsedState;
      payload?: OpenMediaPayload | null;
    }
  | {
      type: 'floatplay:control';
      action: ControlAction;
    }
  | {
      type: 'floatplay:prewarm';
      pageUrl?: string;
    }
  | {
      type: 'floatplay:setExtensionEnabled';
      enabled: boolean;
    }
  | {
      type: 'floatplay:returnToTab';
    }
  | {
      type: 'floatplay:pipHeartbeat';
      pageUrl?: string;
    };

export interface ContextVideoCaptureResponse {
  ok: boolean;
  videoSrc?: string;
  currentTimeSec?: number;
  durationSec?: number;
  isLive?: boolean;
  pageTitle?: string;
  linkTitle?: string;
  thumbnailUrl?: string;
}

export type TabInboundMessage =
  | {
      type: 'floatplay:ping';
    }
  | {
      type: 'floatplay:stremioPing';
    }
  | {
      type: 'floatplay:syncTime';
      timePosSec: number;
      url?: string;
    }
  | {
      type: 'floatplay:getVideoState';
    }
  | {
      type: 'floatplay:pauseVideo';
    }
  | {
      type: 'floatplay:collectStremioMedia';
      startTimeSec?: number;
    }
  | {
      type: 'floatplay:captureContextVideo';
      preservePlayback?: boolean;
      linkUrl?: string;
    }
  | {
      type: 'floatplay:setExtensionEnabled';
      enabled: boolean;
    }
  | {
      type: 'floatplay:pipOverlay';
      active: boolean;
      url?: string;
      timePosSec?: number;
      title?: string;
      resumeInTab?: boolean;
      opening?: boolean;
    };

export interface PopOutResult {
  ok: boolean;
  error?: string;
  launchedUrl?: string;
  resolveWithYtdlp?: boolean;
}

export interface AddToQueueResult {
  ok: boolean;
  error?: string;
  queuedUrl?: string;
  queueLength?: number;
  resolveWithYtdlp?: boolean;
}
