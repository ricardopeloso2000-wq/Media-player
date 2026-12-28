import type { OpenMediaPayload, SubtitleInput } from '@floatplay/protocol';
import {
  isDrmStreamingSite,
  isLiveStreamPageUrl,
  isYtdlpPreferredSite,
  type SniffedStream,
  type TabStreamRingBuffer,
} from './sniffer.ts';
import { isStremioWebUrl, type StremioParsedState } from './stremio.ts';

export interface CachedStremioTabState {
  stremio: StremioParsedState;
  payload?: OpenMediaPayload | null;
  updatedAt: number;
}

export interface PopOutResolveInput {
  tabId: number;
  pageUrl?: string;
  pageTitle?: string;
  videoSrc?: string;
  startTimeSec?: number;
  isLive?: boolean;
  subtitles?: SubtitleInput[];
  preferredStreamUrl?: string;
  explicitPayload?: Partial<OpenMediaPayload> & { url?: string };
  resolveWithYtdlp?: boolean;
  ringBuffer: TabStreamRingBuffer;
  stremioState?: CachedStremioTabState;
}

export interface ResolvedPopOutMedia {
  payload: OpenMediaPayload;
  resolveWithYtdlp: boolean;
}

function deriveSourceOrigin(pageUrl?: string): string | undefined {
  if (!pageUrl) {
    return undefined;
  }
  try {
    return new URL(pageUrl).hostname.replace(/^www\./, '');
  } catch {
    return undefined;
  }
}

function mergeSubtitles(
  first?: SubtitleInput[],
  second?: SubtitleInput[],
): SubtitleInput[] | undefined {
  const merged: SubtitleInput[] = [];
  const seen = new Set<string>();
  for (const sub of [...(first ?? []), ...(second ?? [])]) {
    if (!seen.has(sub.url)) {
      seen.add(sub.url);
      merged.push(sub);
    }
  }
  return merged.length > 0 ? merged : undefined;
}

function applyLiveSemantics(
  payload: OpenMediaPayload,
  effectiveIsLive: boolean,
): OpenMediaPayload {
  if (!effectiveIsLive) {
    return payload;
  }
  const { startTimeSec: _omittedStart, ...rest } = payload;
  return {
    ...rest,
    isLive: true,
  };
}

/**
 * Resolves the optimal `OpenMediaPayload` (stream URL vs `yt-dlp` page URL, HTTP headers,
 * Stremio IMDb/episode metadata, subtitles, and `startTimeSec`) for a tab pop-out request.
 */
export function resolvePopOutPayload(input: PopOutResolveInput): ResolvedPopOutMedia | null {
  const {
    tabId,
    pageUrl,
    pageTitle,
    videoSrc,
    startTimeSec,
    subtitles,
    preferredStreamUrl,
    explicitPayload,
    ringBuffer,
    stremioState,
  } = input;

  const effectiveIsLive = Boolean(
    input.isLive || explicitPayload?.isLive || (pageUrl && isLiveStreamPageUrl(pageUrl)),
  );

  const tabStreams = ringBuffer.getStreams(tabId);
  const findStream = (targetUrl?: string): SniffedStream | undefined =>
    targetUrl ? tabStreams.find((s) => s.url === targetUrl) : undefined;

  const isStremio =
    explicitPayload?.sourceOrigin === 'stremio-web' ||
    (pageUrl ? isStremioWebUrl(pageUrl) : Boolean(stremioState?.stremio.isStremioWeb));
  // Never leak the active tab's Stremio metadata onto unrelated non-Stremio links.
  const effectiveStremioState = isStremio ? stremioState : undefined;

  // 1. User explicitly selected a sniffed stream URL (e.g. from Popup stream list).
  if (preferredStreamUrl && /^https?:\/\//i.test(preferredStreamUrl)) {
    const matched = findStream(preferredStreamUrl);
    const headers = {
      ...(matched?.headers ?? {}),
      ...(explicitPayload?.headers ?? {}),
    };
    const mergedSubs = mergeSubtitles(explicitPayload?.subtitles, subtitles);
    const sourceOrigin =
      explicitPayload?.sourceOrigin ?? (isStremio ? 'stremio-web' : deriveSourceOrigin(pageUrl));

    const explicitImdbId = explicitPayload?.imdbId?.trim() || undefined;
    const cachedImdbId = effectiveStremioState?.stremio.imdbId?.trim() || undefined;
    const canFallbackToStremio =
      !explicitImdbId ||
      !cachedImdbId ||
      explicitImdbId.toLowerCase() === cachedImdbId.toLowerCase();
    const canFallbackEpisode =
      canFallbackToStremio && effectiveStremioState?.stremio.mediaType !== 'movie';
    const imdbId = explicitImdbId ?? cachedImdbId;
    const season =
      explicitPayload?.season ??
      (canFallbackEpisode ? effectiveStremioState?.stremio.season : undefined);
    const episode =
      explicitPayload?.episode ??
      (canFallbackEpisode ? effectiveStremioState?.stremio.episode : undefined);

    return {
      payload: applyLiveSemantics(
        {
          url: preferredStreamUrl,
          ...(explicitPayload?.title ?? pageTitle
            ? { title: explicitPayload?.title ?? pageTitle }
            : {}),
          ...(Object.keys(headers).length > 0 ? { headers } : {}),
          ...(mergedSubs ? { subtitles: mergedSubs } : {}),
          ...(imdbId ? { imdbId } : {}),
          ...(season !== undefined ? { season } : {}),
          ...(episode !== undefined ? { episode } : {}),
          ...(startTimeSec !== undefined && startTimeSec >= 0 ? { startTimeSec } : {}),
          ...(sourceOrigin ? { sourceOrigin } : {}),
        },
        effectiveIsLive,
      ),
      resolveWithYtdlp: input.resolveWithYtdlp ?? false,
    };
  }

  // 2. Stremio Web rich adapter metadata + sniffed stream/headers fallback.
  if (isStremio) {
    const basePayload = explicitPayload?.url
      ? explicitPayload
      : effectiveStremioState?.payload ?? undefined;
    const bestStream = ringBuffer.getBestStream(tabId, basePayload?.url ?? videoSrc);
    const resolvedUrl =
      (basePayload?.url && /^https?:\/\//i.test(basePayload.url) ? basePayload.url : undefined) ??
      (videoSrc && /^https?:\/\//i.test(videoSrc) ? videoSrc : undefined) ??
      bestStream?.url;

    if (resolvedUrl) {
      const matchedStream = findStream(resolvedUrl) ?? bestStream ?? undefined;
      const headers = {
        ...(matchedStream?.headers ?? {}),
        ...(basePayload?.headers ?? {}),
      };
      const baseImdbId = basePayload?.imdbId?.trim() || undefined;
      const cachedImdbId = effectiveStremioState?.stremio.imdbId?.trim() || undefined;
      const canFallbackToStremio =
        !baseImdbId ||
        !cachedImdbId ||
        baseImdbId.toLowerCase() === cachedImdbId.toLowerCase();
      const canFallbackEpisode =
        canFallbackToStremio && effectiveStremioState?.stremio.mediaType !== 'movie';
      const mergedSubs = mergeSubtitles(
        basePayload?.subtitles ??
          (canFallbackToStremio ? effectiveStremioState?.stremio.subtitles : undefined),
        subtitles,
      );
      const imdbId = baseImdbId ?? cachedImdbId;
      const season =
        basePayload?.season ??
        (canFallbackEpisode ? effectiveStremioState?.stremio.season : undefined);
      const episode =
        basePayload?.episode ??
        (canFallbackEpisode ? effectiveStremioState?.stremio.episode : undefined);
      const rawBaseTitle = basePayload?.title?.trim();
      const baseTitleLooksNoisy =
        !rawBaseTitle ||
        /\r?\n/.test(rawBaseTitle) ||
        /^(?:stremio|freedom to stream|stremio\s*[-–|:]\s*freedom to stream)$/i.test(rawBaseTitle);
      const cachedStremioTitle = canFallbackToStremio
        ? effectiveStremioState?.stremio.title
        : undefined;
      const title =
        (!baseTitleLooksNoisy ? rawBaseTitle : undefined) ??
        cachedStremioTitle ??
        pageTitle ??
        rawBaseTitle;
      const finalStart =
        startTimeSec !== undefined && startTimeSec >= 0
          ? startTimeSec
          : basePayload?.startTimeSec;

      return {
        payload: applyLiveSemantics(
          {
            url: resolvedUrl,
            ...(title ? { title } : {}),
            ...(Object.keys(headers).length > 0 ? { headers } : {}),
            ...(mergedSubs ? { subtitles: mergedSubs } : {}),
            ...(imdbId ? { imdbId } : {}),
            ...(season !== undefined ? { season } : {}),
            ...(episode !== undefined ? { episode } : {}),
            ...(finalStart !== undefined && finalStart >= 0 ? { startTimeSec: finalStart } : {}),
            sourceOrigin: 'stremio-web',
          },
          effectiveIsLive,
        ),
        resolveWithYtdlp: false,
      };
    }
  }

  // 3. DRM streaming services (Netflix, Disney+, Prime Video, Max, etc.) route to WebView2.
  if (pageUrl && /^https?:\/\//i.test(pageUrl) && isDrmStreamingSite(pageUrl)) {
    const sourceOrigin = explicitPayload?.sourceOrigin ?? deriveSourceOrigin(pageUrl);
    return {
      payload: applyLiveSemantics(
        {
          url: pageUrl,
          ...(explicitPayload?.title ?? pageTitle
            ? { title: explicitPayload?.title ?? pageTitle }
            : {}),
          ...(startTimeSec !== undefined && startTimeSec >= 0 ? { startTimeSec } : {}),
          ...(sourceOrigin ? { sourceOrigin } : {}),
          playbackBackend: 'webview',
        },
        effectiveIsLive,
      ),
      resolveWithYtdlp: false,
    };
  }

  // 4. Sites better extracted via yt-dlp page URL (YouTube, Twitch, Vimeo, etc.).
  if (pageUrl && /^https?:\/\//i.test(pageUrl) && isYtdlpPreferredSite(pageUrl)) {
    const mergedSubs = mergeSubtitles(explicitPayload?.subtitles, subtitles);
    const sourceOrigin = explicitPayload?.sourceOrigin ?? deriveSourceOrigin(pageUrl);
    return {
      payload: applyLiveSemantics(
        {
          url: pageUrl,
          ...(explicitPayload?.title ?? pageTitle
            ? { title: explicitPayload?.title ?? pageTitle }
            : {}),
          ...(explicitPayload?.headers ? { headers: explicitPayload.headers } : {}),
          ...(mergedSubs ? { subtitles: mergedSubs } : {}),
          ...(startTimeSec !== undefined && startTimeSec >= 0 ? { startTimeSec } : {}),
          ...(sourceOrigin ? { sourceOrigin } : {}),
        },
        effectiveIsLive,
      ),
      resolveWithYtdlp: input.resolveWithYtdlp ?? true,
    };
  }

  // 4. Sniffed HLS/DASH/MP4/MKV/WebM stream + captured headers, or direct `<video>` src.
  const bestStream = ringBuffer.getBestStream(tabId, explicitPayload?.url ?? videoSrc);
  const directVideoUrl =
    (explicitPayload?.url && /^https?:\/\//i.test(explicitPayload.url)
      ? explicitPayload.url
      : undefined) ??
    (videoSrc && /^https?:\/\//i.test(videoSrc) ? videoSrc : undefined);

  const chosenUrl = bestStream?.url ?? directVideoUrl;
  if (chosenUrl) {
    const matched = findStream(chosenUrl) ?? (bestStream?.url === chosenUrl ? bestStream : undefined);
    const headers: Record<string, string> = {
      ...(matched?.headers ?? {}),
      ...(explicitPayload?.headers ?? {}),
    };
    if (!headers.Referer && pageUrl && /^https?:\/\//i.test(pageUrl)) {
      headers.Referer = pageUrl;
    }
    const mergedSubs = mergeSubtitles(explicitPayload?.subtitles, subtitles);
    const sourceOrigin = explicitPayload?.sourceOrigin ?? deriveSourceOrigin(pageUrl);

    return {
      payload: applyLiveSemantics(
        {
          url: chosenUrl,
          ...(explicitPayload?.title ?? pageTitle
            ? { title: explicitPayload?.title ?? pageTitle }
            : {}),
          ...(Object.keys(headers).length > 0 ? { headers } : {}),
          ...(mergedSubs ? { subtitles: mergedSubs } : {}),
          ...(startTimeSec !== undefined && startTimeSec >= 0 ? { startTimeSec } : {}),
          ...(sourceOrigin ? { sourceOrigin } : {}),
        },
        effectiveIsLive,
      ),
      resolveWithYtdlp: input.resolveWithYtdlp ?? false,
    };
  }

  // 5. Fallback to page URL for yt-dlp extraction if no direct stream was sniffed.
  if (pageUrl && /^https?:\/\//i.test(pageUrl)) {
    const mergedSubs = mergeSubtitles(explicitPayload?.subtitles, subtitles);
    const sourceOrigin = explicitPayload?.sourceOrigin ?? deriveSourceOrigin(pageUrl);
    return {
      payload: applyLiveSemantics(
        {
          url: pageUrl,
          ...(explicitPayload?.title ?? pageTitle
            ? { title: explicitPayload?.title ?? pageTitle }
            : {}),
          ...(mergedSubs ? { subtitles: mergedSubs } : {}),
          ...(startTimeSec !== undefined && startTimeSec >= 0 ? { startTimeSec } : {}),
          ...(sourceOrigin ? { sourceOrigin } : {}),
        },
        effectiveIsLive,
      ),
      resolveWithYtdlp: input.resolveWithYtdlp ?? true,
    };
  }

  return null;
}
