import { FLOATPLAY_RPC_PORT } from '@floatplay/protocol';
import { extractYouTubeVideoId } from './sniffer.ts';

export type RpcMediaMatchResult = 'match' | 'mismatch' | 'unknown';

export interface YouTubePageSyncResult {
  ok: boolean;
  reason?: 'no-player' | 'video-mismatch' | 'ad-showing' | 'already-playing' | 'invalid-time';
  targetTime?: number;
  flushed?: boolean;
}

export interface SessionIdentityLike {
  mediaUrl: string;
  pageUrl?: string;
  youtubeVideoId?: string;
}

/**
 * Returns `true` for short-lived stream URLs (FloatPlay's localhost proxy stream or expiring
 * `googlevideo.com/videoplayback` CDN URLs) that must be treated as identity-unknown rather than
 * definite mismatches against canonical YouTube or page URLs.
 */
export function isEphemeralFloatPlayStreamUrl(rawUrl?: string | null): boolean {
  if (!rawUrl || typeof rawUrl !== 'string') {
    return false;
  }
  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return false;
  }
  const host = parsed.hostname.toLowerCase();
  const path = parsed.pathname.toLowerCase();
  if (
    (host === '127.0.0.1' || host === 'localhost') &&
    parsed.port === String(FLOATPLAY_RPC_PORT) &&
    path.startsWith('/v1/proxy/stream/')
  ) {
    return true;
  }
  if ((host === 'googlevideo.com' || host.endsWith('.googlevideo.com')) && path.includes('/videoplayback')) {
    return true;
  }
  return false;
}

/** Normalizes an HTTP(S) URL to `origin + pathname` (ignoring query params and hash). */
export function normalizeOriginPath(rawUrl?: string | null): string | null {
  if (!rawUrl || typeof rawUrl !== 'string') {
    return null;
  }
  try {
    const parsed = new URL(rawUrl);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
      return null;
    }
    return `${parsed.origin}${parsed.pathname}`;
  } catch {
    return null;
  }
}

/**
 * Compares an expected session URL against the current document/frame URL for fallback DOM sync:
 * - YouTube URLs compare canonical video IDs across `/watch`, `/shorts`, `/embed`, `/live`, `youtu.be`.
 * - Non-YouTube HTTP(S) URLs compare `origin + pathname`.
 * - Returns `true` when `expectedUrl` is omitted or matches an active `<video>` element's `src`.
 */
export function urlsMatchForSync(
  expectedUrl: string | undefined,
  currentUrl: string | undefined,
  activeVideoSrc?: string,
): boolean {
  if (!expectedUrl || !expectedUrl.trim()) {
    return true;
  }
  if (!currentUrl || !currentUrl.trim()) {
    return false;
  }

  const expectedYt = extractYouTubeVideoId(expectedUrl);
  const currentYt = extractYouTubeVideoId(currentUrl);
  if (expectedYt || currentYt) {
    return Boolean(expectedYt && currentYt && expectedYt === currentYt);
  }

  const expectedNorm = normalizeOriginPath(expectedUrl);
  const currentNorm = normalizeOriginPath(currentUrl);
  if (expectedNorm && currentNorm && expectedNorm === currentNorm) {
    return true;
  }
  if (activeVideoSrc) {
    const activeNorm = normalizeOriginPath(activeVideoSrc);
    if (expectedNorm && activeNorm && expectedNorm === activeNorm) {
      return true;
    }
  }
  return false;
}

/**
 * Classifies an RPC `media.url` or `closed.url` against the tracked pop-out session.
 */
export function evaluateRpcMediaAgainstSession(
  session: SessionIdentityLike,
  rpcUrl?: string | null,
): RpcMediaMatchResult {
  if (!rpcUrl || !rpcUrl.trim() || isEphemeralFloatPlayStreamUrl(rpcUrl)) {
    return 'unknown';
  }

  if (session.youtubeVideoId) {
    const rpcYt = extractYouTubeVideoId(rpcUrl);
    if (rpcYt) {
      return rpcYt === session.youtubeVideoId ? 'match' : 'mismatch';
    }
    try {
      const parsed = new URL(rpcUrl);
      if (parsed.protocol === 'http:' || parsed.protocol === 'https:' || parsed.protocol === 'file:') {
        return 'mismatch';
      }
    } catch {
      // Non-URL string; treat as unknown.
    }
    return 'unknown';
  }

  const rpcNorm = normalizeOriginPath(rpcUrl);
  const sessionMediaNorm = normalizeOriginPath(session.mediaUrl);
  const sessionPageNorm = normalizeOriginPath(session.pageUrl);
  if (rpcNorm && (rpcNorm === sessionMediaNorm || (sessionPageNorm && rpcNorm === sessionPageNorm))) {
    return 'match';
  }
  if (rpcNorm && (sessionMediaNorm || sessionPageNorm)) {
    return 'mismatch';
  }
  return rpcUrl === session.mediaUrl ? 'match' : 'unknown';
}

/**
 * Self-contained page-world function executed via `chrome.scripting.executeScript({ world: 'MAIN' })`.
 * Must not reference any module-scope imports or variables so serialization into Chrome/Firefox
 * `MAIN` world always works cleanly.
 */
export function syncYouTubePlayerInPage(
  expectedVideoId: string,
  timePosSec: number,
  flushWatchtime: boolean,
): YouTubePageSyncResult {
  if (!expectedVideoId || !Number.isFinite(timePosSec) || timePosSec < 0) {
    return { ok: false, reason: 'invalid-time' };
  }

  type FlushablePlayer = HTMLElement & {
    __floatplayFlushing?: boolean;
    getVideoData?: () => { video_id?: string | null } | null | undefined;
    getPlayerState?: () => number;
    getDuration?: () => number;
    getCurrentTime?: () => number;
    seekTo?: (seconds: number, allowSeekAhead?: boolean) => void;
    playVideo?: () => void;
    pauseVideo?: () => void;
    isMuted?: () => boolean;
    mute?: () => void;
    unMute?: () => void;
  };

  const isShortsRoute =
    typeof window !== 'undefined' &&
    typeof window.location?.pathname === 'string' &&
    window.location.pathname.toLowerCase().startsWith('/shorts');

  const shortsEl = document.getElementById('shorts-player') as FlushablePlayer | null;
  const movieEl = document.getElementById('movie_player') as FlushablePlayer | null;
  const player = isShortsRoute ? shortsEl ?? movieEl : movieEl ?? shortsEl;
  if (!player) {
    return { ok: false, reason: 'no-player' };
  }

  const extractYtId = (rawUrl: string): string | null => {
    try {
      const u = new URL(rawUrl, window.location.href);
      const host = u.hostname.toLowerCase();
      if (host === 'youtu.be') {
        const seg = u.pathname.split('/').filter(Boolean)[0] ?? '';
        return seg || null;
      }
      if (
        host === 'youtube.com' ||
        host.endsWith('.youtube.com') ||
        host === 'youtube-nocookie.com' ||
        host.endsWith('.youtube-nocookie.com')
      ) {
        if (u.pathname === '/watch' || u.pathname === '/watch/') {
          const v = u.searchParams.get('v')?.trim() ?? '';
          return v || null;
        }
        const m = u.pathname.match(/^\/(?:shorts|live|embed)\/([^/?#]+)/i);
        return m?.[1]?.trim() || null;
      }
    } catch {
      // Ignore invalid URL.
    }
    return null;
  };

  const playerVideoId =
    typeof player.getVideoData === 'function'
      ? player.getVideoData()?.video_id?.trim() || null
      : null;
  const locationVideoId =
    typeof window !== 'undefined' && window.location?.href
      ? extractYtId(window.location.href)
      : null;

  if (playerVideoId && playerVideoId !== expectedVideoId) {
    return { ok: false, reason: 'video-mismatch' };
  }
  if (locationVideoId && locationVideoId !== expectedVideoId) {
    return { ok: false, reason: 'video-mismatch' };
  }
  if (!playerVideoId && !locationVideoId) {
    return { ok: false, reason: 'video-mismatch' };
  }

  if (
    player.classList?.contains('ad-showing') ||
    player.classList?.contains('ad-interrupting')
  ) {
    return { ok: false, reason: 'ad-showing' };
  }

  const video =
    (player.querySelector?.('video') as HTMLVideoElement | null) ??
    (document.querySelector?.('ytd-reel-video-renderer[is-active] video') as HTMLVideoElement | null) ??
    (document.querySelector?.('video') as HTMLVideoElement | null);

  if (
    (typeof player.getPlayerState === 'function' && player.getPlayerState() === 1) ||
    (video && !video.paused && !video.ended)
  ) {
    return { ok: false, reason: 'already-playing' };
  }

  const rawDuration =
    typeof player.getDuration === 'function'
      ? Number(player.getDuration())
      : video
        ? Number(video.duration)
        : NaN;
  let targetTime = Math.max(0, timePosSec);
  if (Number.isFinite(rawDuration) && rawDuration > 1) {
    targetTime = Math.min(targetTime, Math.max(0, rawDuration - 0.5));
  }

  try {
    const currentUrl = new URL(window.location.href);
    const host = currentUrl.hostname.toLowerCase();
    const isYtHost = host === 'youtube.com' || host.endsWith('.youtube.com');
    const floored = Math.floor(targetTime);
    if (
      isYtHost &&
      (currentUrl.pathname === '/watch' || currentUrl.pathname === '/watch/') &&
      currentUrl.searchParams.get('v')?.trim() === expectedVideoId &&
      floored >= 1 &&
      typeof window.history?.replaceState === 'function'
    ) {
      currentUrl.searchParams.set('t', `${floored}s`);
      window.history.replaceState(window.history.state, '', currentUrl.toString());
    }
  } catch {
    // Ignore history API errors in restricted contexts.
  }

  const currentPos =
    typeof player.getCurrentTime === 'function'
      ? Number(player.getCurrentTime())
      : video
        ? Number(video.currentTime)
        : NaN;
  const needsSeek = !Number.isFinite(currentPos) || Math.abs(currentPos - targetTime) >= 1.5;
  if (needsSeek) {
    if (typeof player.seekTo === 'function') {
      player.seekTo(targetTime, true);
    } else if (video && video.readyState !== 0) {
      video.currentTime = targetTime;
    }
  }

  let flushed = false;
  if (
    flushWatchtime &&
    targetTime >= 5 &&
    typeof player.playVideo === 'function' &&
    typeof player.pauseVideo === 'function'
  ) {
    if (!player.__floatplayFlushing) {
      player.__floatplayFlushing = true;
      const wasMuted =
        typeof player.isMuted === 'function'
          ? Boolean(player.isMuted())
          : Boolean(video?.muted);

      const mutePlayer = () => {
        if (typeof player.mute === 'function') {
          player.mute();
        } else if (video) {
          video.muted = true;
        }
      };
      const unmutePlayer = () => {
        if (!wasMuted) {
          if (typeof player.unMute === 'function') {
            player.unMute();
          } else if (video) {
            video.muted = false;
          }
        }
      };

      let cleaned = false;
      let safetyTimer: ReturnType<typeof setTimeout> | null = null;
      const cleanupFlush = (fromUserInteraction: boolean) => {
        if (cleaned) {
          return;
        }
        cleaned = true;
        if (safetyTimer !== null) {
          clearTimeout(safetyTimer);
          safetyTimer = null;
        }
        video?.removeEventListener?.('playing', onPlaying);
        window.removeEventListener?.('pointerdown', onUserInteract, true);
        window.removeEventListener?.('keydown', onUserInteract, true);
        player.__floatplayFlushing = false;

        try {
          if (!fromUserInteraction) {
            try {
              player.pauseVideo?.();
            } catch {
              // Ignore player pause errors so fallback pause and unmute always run.
            }
            if (video && !video.paused && typeof video.pause === 'function') {
              try {
                video.pause();
              } catch {
                // Ignore native video pause errors.
              }
            }
          }
        } finally {
          unmutePlayer();
        }
      };

      const onPlaying = () => {
        cleanupFlush(false);
      };
      const onUserInteract = () => {
        cleanupFlush(true);
      };

      if (!wasMuted) {
        mutePlayer();
      }
      video?.addEventListener?.('playing', onPlaying, { once: true });
      window.addEventListener?.('pointerdown', onUserInteract, { capture: true, once: true });
      window.addEventListener?.('keydown', onUserInteract, { capture: true, once: true });
      safetyTimer = setTimeout(() => {
        cleanupFlush(false);
      }, 500);

      if (
        player.classList?.contains('ad-showing') ||
        player.classList?.contains('ad-interrupting')
      ) {
        cleanupFlush(false);
        return { ok: false, reason: 'ad-showing' };
      }

      try {
        player.playVideo();
        flushed = true;
      } catch {
        cleanupFlush(false);
      }
    }
  } else {
    if (typeof player.pauseVideo === 'function') {
      player.pauseVideo();
    }
    if (video && !video.paused && typeof video.pause === 'function') {
      video.pause();
    }
  }

  return {
    ok: true,
    targetTime,
    flushed,
  };
}
