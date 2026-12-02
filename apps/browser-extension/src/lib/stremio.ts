import type { OpenMediaPayload, SubtitleInput } from '@floatplay/protocol';

export type StremioMediaType = 'movie' | 'series' | 'channel' | 'tv';

export interface StremioParsedState {
  isStremioWeb: boolean;
  route: 'player' | 'detail' | 'other';
  mediaType?: StremioMediaType;
  imdbId?: string;
  season?: number;
  episode?: number;
  title?: string;
  streamUrl?: string;
  headers?: Record<string, string>;
  subtitles: SubtitleInput[];
}

export interface StremioDomSnapshot {
  title?: string;
  imdbId?: string;
  season?: number;
  episode?: number;
  videoSrc?: string;
  subtitles: SubtitleInput[];
}

const STREMIO_WEB_HOSTS = new Set([
  'web.stremio.com',
  'app.stremio.com',
  'strem.io',
]);

/** Returns `true` when `urlOrHostname` belongs to Stremio Web (`web.stremio.com`, `app.stremio.com`, `strem.io`). */
export function isStremioWebUrl(urlOrHostname: string): boolean {
  if (!urlOrHostname) {
    return false;
  }

  let hostname = urlOrHostname.trim().toLowerCase();
  if (hostname.includes('://')) {
    try {
      hostname = new URL(hostname).hostname.toLowerCase();
    } catch {
      return false;
    }
  } else {
    hostname = hostname.split('/')[0]?.split(':')[0] ?? '';
  }

  return STREMIO_WEB_HOSTS.has(hostname) || hostname.endsWith('.strem.io');
}

function safeDecodeMulti(input: string, passes = 2): string {
  let current = input;
  for (let i = 0; i < passes; i++) {
    try {
      const next = decodeURIComponent(current);
      if (next === current) {
        break;
      }
      current = next;
    } catch {
      break;
    }
  }
  return current;
}

function tryDecodeBase64Json(segment: string): Record<string, unknown> | null {
  if (!segment || segment.length < 8) {
    return null;
  }

  const normalized = segment.replace(/-/g, '+').replace(/_/g, '/');
  const padded = normalized + '='.repeat((4 - (normalized.length % 4)) % 4);

  try {
    let text: string;
    if (typeof atob === 'function') {
      const binary = atob(padded);
      const bytes = Uint8Array.from(binary, (c) => c.charCodeAt(0));
      text = new TextDecoder().decode(bytes);
    } else if (typeof Buffer !== 'undefined') {
      text = Buffer.from(padded, 'base64').toString('utf8');
    } else {
      return null;
    }
    const parsed: unknown = JSON.parse(text);
    if (typeof parsed === 'object' && parsed !== null && !Array.isArray(parsed)) {
      return parsed as Record<string, unknown>;
    }
  } catch {
    // Segment was not base64-encoded JSON.
  }
  return null;
}

function parseSubtitlesField(raw: unknown): SubtitleInput[] {
  if (!Array.isArray(raw)) {
    return [];
  }
  const out: SubtitleInput[] = [];
  for (const item of raw) {
    if (typeof item !== 'object' || item === null) {
      continue;
    }
    const rec = item as Record<string, unknown>;
    const url = typeof rec.url === 'string' ? rec.url.trim() : '';
    if (!/^https?:\/\//i.test(url)) {
      continue;
    }
    const lang =
      typeof rec.lang === 'string' && rec.lang.trim()
        ? rec.lang.trim()
        : typeof rec.langCode === 'string' && rec.langCode.trim()
          ? rec.langCode.trim()
          : 'und';
    const label =
      typeof rec.label === 'string' && rec.label.trim()
        ? rec.label.trim()
        : typeof rec.name === 'string' && rec.name.trim()
          ? rec.name.trim()
          : lang.toUpperCase();
    out.push({
      url,
      lang,
      label,
      source: 'stremio',
    });
  }
  return out;
}

function extractHeadersFromStreamObj(obj: Record<string, unknown>): Record<string, string> | undefined {
  const behaviorHints = obj.behaviorHints;
  if (typeof behaviorHints !== 'object' || behaviorHints === null) {
    return undefined;
  }
  const proxyHeaders = (behaviorHints as Record<string, unknown>).proxyHeaders;
  if (typeof proxyHeaders !== 'object' || proxyHeaders === null) {
    return undefined;
  }
  const req = (proxyHeaders as Record<string, unknown>).request;
  if (typeof req !== 'object' || req === null) {
    return undefined;
  }
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(req as Record<string, unknown>)) {
    if (k.trim() && typeof v === 'string' && v.trim()) {
      out[k] = v;
    }
  }
  return Object.keys(out).length > 0 ? out : undefined;
}

/**
 * Parses a Stremio Web URL or hash fragment (`#/detail/...`, `#/player/...`) to extract
 * IMDb `tt...` ID, `season`, `episode`, active stream URL, headers, and subtitles.
 */
export function parseStremioWebHash(urlOrHash: string): StremioParsedState {
  let rawHash = urlOrHash.trim();
  let isStremioWeb = false;

  if (/^https?:\/\//i.test(rawHash)) {
    try {
      const parsed = new URL(rawHash);
      isStremioWeb = isStremioWebUrl(parsed.hostname);
      rawHash = parsed.hash || parsed.pathname + parsed.search;
    } catch {
      return { isStremioWeb: false, route: 'other', subtitles: [] };
    }
  } else {
    isStremioWeb = true;
  }

  const hashWithoutPrefix = rawHash.replace(/^#\/?/, '');
  const [hashPathPart = '', hashQueryPart = ''] = hashWithoutPrefix.split('?');
  const decodedFull = safeDecodeMulti(hashWithoutPrefix);

  let route: StremioParsedState['route'] = 'other';
  if (/^player(?:\/|$)/i.test(hashPathPart)) {
    route = 'player';
  } else if (/^detail(?:\/|$)/i.test(hashPathPart)) {
    route = 'detail';
  }

  let mediaType: StremioMediaType | undefined;
  const typeMatch = decodedFull.match(/(?:^|\/)(movie|series|channel|tv)(?:\/|$)/i);
  if (typeMatch?.[1]) {
    mediaType = typeMatch[1].toLowerCase() as StremioMediaType;
  }

  // Extract canonical IMDb ID (`tt...`) and optional `:season:episode` videoId tuple.
  const episodeTupleMatch = decodedFull.match(/\b(tt\d{6,10}):(\d{1,4}):(\d{1,4})\b/i);
  const imdbOnlyMatch = decodedFull.match(/\b(tt\d{6,10})\b/i);
  let imdbId = (episodeTupleMatch?.[1] ?? imdbOnlyMatch?.[1])?.toLowerCase();

  let season: number | undefined;
  let episode: number | undefined;
  if (episodeTupleMatch?.[2] && episodeTupleMatch?.[3]) {
    season = Number(episodeTupleMatch[2]);
    episode = Number(episodeTupleMatch[3]);
  } else {
    const queryParams = new URLSearchParams(hashQueryPart);
    const qSeason = queryParams.get('season');
    const qEpisode = queryParams.get('episode');
    if (qSeason !== null && /^\d+$/.test(qSeason)) {
      season = Number(qSeason);
    }
    if (qEpisode !== null && /^\d+$/.test(qEpisode)) {
      episode = Number(qEpisode);
    }
    if (season === undefined || episode === undefined) {
      const sxxExx = decodedFull.match(/\bS(\d{1,2})E(\d{1,3})\b/i);
      if (sxxExx?.[1] && sxxExx?.[2]) {
        season = Number(sxxExx[1]);
        episode = Number(sxxExx[2]);
      }
    }
  }

  let streamUrl: string | undefined;
  let headers: Record<string, string> | undefined;
  let title: string | undefined;
  let subtitles: SubtitleInput[] = [];

  if (route === 'player') {
    const segments = hashPathPart.split('/').filter(Boolean);
    // segments[0] === 'player'
    for (let i = 1; i < segments.length; i++) {
      const seg = segments[i]!;
      const decodedSeg = safeDecodeMulti(seg, 2).trim();

      if (/^https?:\/\//i.test(decodedSeg)) {
        streamUrl = decodedSeg;
        break;
      }

      let jsonObj: Record<string, unknown> | null = null;
      if (decodedSeg.startsWith('{')) {
        try {
          const parsed: unknown = JSON.parse(decodedSeg);
          if (typeof parsed === 'object' && parsed !== null && !Array.isArray(parsed)) {
            jsonObj = parsed as Record<string, unknown>;
          }
        } catch {
          jsonObj = null;
        }
      } else {
        jsonObj = tryDecodeBase64Json(seg) ?? tryDecodeBase64Json(decodedSeg);
      }

      if (jsonObj) {
        const innerStream =
          typeof jsonObj.stream === 'object' && jsonObj.stream !== null
            ? (jsonObj.stream as Record<string, unknown>)
            : jsonObj;
        if (
          !streamUrl &&
          typeof innerStream.url === 'string' &&
          /^https?:\/\//i.test(innerStream.url)
        ) {
          streamUrl = innerStream.url;
        } else if (
          !streamUrl &&
          typeof innerStream.infoHash === 'string' &&
          innerStream.infoHash.trim()
        ) {
          const hash = innerStream.infoHash.trim().toLowerCase();
          const idx =
            typeof innerStream.fileIdx === 'number' && Number.isFinite(innerStream.fileIdx)
              ? Math.max(0, Math.floor(innerStream.fileIdx))
              : 0;
          streamUrl = `http://127.0.0.1:11470/${hash}/${idx}`;
        }
        headers = headers ?? extractHeadersFromStreamObj(innerStream);
        if (subtitles.length === 0) {
          subtitles = parseSubtitlesField(innerStream.subtitles ?? jsonObj.subtitles);
        }
        if (!title) {
          if (typeof jsonObj.title === 'string' && jsonObj.title.trim()) {
            title = jsonObj.title.trim();
          } else if (typeof innerStream.title === 'string' && innerStream.title.trim()) {
            title = innerStream.title.trim();
          }
        }
        const metaObj =
          typeof jsonObj.metaItem === 'object' && jsonObj.metaItem !== null
            ? (jsonObj.metaItem as Record<string, unknown>)
            : jsonObj;
        for (const candidate of [
          jsonObj.videoId,
          jsonObj.video_id,
          metaObj.id,
          metaObj.imdb_id,
          innerStream.bingeGroup,
        ]) {
          if (typeof candidate !== 'string') continue;
          const epTuple = candidate.match(/\b(tt\d{6,10}):(\d{1,4}):(\d{1,4})\b/i);
          if (epTuple?.[1] && epTuple[2] && epTuple[3]) {
            imdbId = imdbId ?? epTuple[1].toLowerCase();
            season = season ?? Number(epTuple[2]);
            episode = episode ?? Number(epTuple[3]);
          } else if (!imdbId) {
            const idOnly = candidate.match(/\b(tt\d{6,10})\b/i);
            if (idOnly?.[1]) {
              imdbId = idOnly[1].toLowerCase();
            }
          }
        }
      }
    }

    if (!streamUrl && hashQueryPart) {
      const q = new URLSearchParams(hashQueryPart);
      const qStream = q.get('stream') ?? q.get('url');
      if (qStream && /^https?:\/\//i.test(qStream)) {
        streamUrl = qStream;
      }
    }
  }

  return {
    isStremioWeb,
    route,
    ...(mediaType ? { mediaType } : {}),
    ...(imdbId ? { imdbId } : {}),
    ...(season !== undefined ? { season } : {}),
    ...(episode !== undefined ? { episode } : {}),
    ...(title ? { title } : {}),
    ...(streamUrl ? { streamUrl } : {}),
    ...(headers ? { headers } : {}),
    subtitles,
  };
}

/** Cleans Stremio Web document/DOM titles and merges DOM subtitles + IMDb links. */
export function extractStremioDomSnapshot(doc: Document, baseUrl?: string): StremioDomSnapshot {
  const subtitles: SubtitleInput[] = [];
  const seenUrls = new Set<string>();

  const pushSub = (rawUrl: string | null | undefined, lang?: string | null, label?: string | null): void => {
    if (!rawUrl) {
      return;
    }
    let resolved: string;
    try {
      resolved = new URL(rawUrl, baseUrl ?? doc.URL).href;
    } catch {
      return;
    }
    if (!/^https?:\/\//i.test(resolved) || seenUrls.has(resolved)) {
      return;
    }
    seenUrls.add(resolved);
    const cleanLang = (lang ?? '').trim() || 'und';
    const cleanLabel = (label ?? '').trim() || cleanLang.toUpperCase();
    subtitles.push({
      url: resolved,
      lang: cleanLang,
      label: cleanLabel,
      source: 'stremio',
    });
  };

  const trackElements = doc.querySelectorAll('video track');
  for (const el of trackElements) {
    const track = el as HTMLTrackElement;
    if (!track.kind || track.kind === 'subtitles' || track.kind === 'captions') {
      pushSub(track.getAttribute('src') ?? track.src, track.srclang, track.label);
    }
  }

  const addonSubElements = doc.querySelectorAll(
    '[data-subtitle-url], a[href$=".srt" i], a[href$=".vtt" i], a[href$=".ass" i]',
  );
  for (const el of addonSubElements) {
    const urlAttr = el.getAttribute('data-subtitle-url') ?? el.getAttribute('href');
    const langAttr = el.getAttribute('data-lang') ?? el.getAttribute('hreflang');
    const labelAttr =
      el.getAttribute('data-label') ?? el.textContent?.trim() ?? langAttr;
    pushSub(urlAttr, langAttr, labelAttr);
  }

  let imdbId: string | undefined;
  let season: number | undefined;
  let episode: number | undefined;
  const imdbAnchor = doc.querySelector('a[href*="imdb.com/title/tt"]');
  if (imdbAnchor) {
    const href = imdbAnchor.getAttribute('href') ?? '';
    const match = href.match(/\b(tt\d{6,10})\b/i);
    if (match?.[1]) {
      imdbId = match[1].toLowerCase();
    }
  }

  const titleCandidates = [
    doc.querySelector('[class*="meta-info"] [class*="title"]')?.textContent,
    doc.querySelector('[class*="player"] [class*="title"]')?.textContent,
    doc.querySelector('h1, h2')?.textContent,
    doc.title,
  ];
  let title: string | undefined;
  for (const raw of titleCandidates) {
    const cleaned = raw
      ?.replace(/^Stremio\s*[-–|:]\s*/i, '')
      .replace(/\s*[-–|:]\s*Stremio$/i, '')
      .trim();
    if (cleaned) {
      title = cleaned;
      break;
    }
  }

  if (title) {
    const sxxExx = title.match(/\bS(\d{1,2})E(\d{1,3})\b/i);
    if (sxxExx?.[1] && sxxExx?.[2]) {
      season = Number(sxxExx[1]);
      episode = Number(sxxExx[2]);
    }
  }

  const video = doc.querySelector('video');
  const rawVideoSrc = video?.currentSrc || video?.getAttribute('src') || '';
  const videoSrc = /^https?:\/\//i.test(rawVideoSrc) ? rawVideoSrc : undefined;

  return {
    ...(title ? { title } : {}),
    ...(imdbId ? { imdbId } : {}),
    ...(season !== undefined ? { season } : {}),
    ...(episode !== undefined ? { episode } : {}),
    ...(videoSrc ? { videoSrc } : {}),
    subtitles,
  };
}

/** Merges hash metadata, DOM snapshot, and sniffed stream info into a complete `OpenMediaPayload`. */
export function buildStremioOpenMediaPayload(params: {
  hashState: StremioParsedState;
  dom?: StremioDomSnapshot;
  sniffedUrl?: string;
  sniffedHeaders?: Record<string, string>;
  startTimeSec?: number;
}): OpenMediaPayload | null {
  const url = params.hashState.streamUrl ?? params.dom?.videoSrc ?? params.sniffedUrl;
  if (!url || !/^https?:\/\//i.test(url)) {
    return null;
  }

  const mergedSubtitles: SubtitleInput[] = [];
  const seenSubUrls = new Set<string>();
  for (const sub of [...params.hashState.subtitles, ...(params.dom?.subtitles ?? [])]) {
    if (!seenSubUrls.has(sub.url)) {
      seenSubUrls.add(sub.url);
      mergedSubtitles.push(sub);
    }
  }

  const headers = {
    ...(params.hashState.headers ?? {}),
    ...(params.sniffedHeaders ?? {}),
  };

  const title = params.hashState.title ?? params.dom?.title;
  const imdbId = params.hashState.imdbId ?? params.dom?.imdbId;
  const season = params.hashState.season ?? params.dom?.season;
  const episode = params.hashState.episode ?? params.dom?.episode;

  return {
    url,
    ...(title ? { title } : {}),
    ...(Object.keys(headers).length > 0 ? { headers } : {}),
    ...(mergedSubtitles.length > 0 ? { subtitles: mergedSubtitles } : {}),
    ...(imdbId ? { imdbId } : {}),
    ...(season !== undefined ? { season } : {}),
    ...(episode !== undefined ? { episode } : {}),
    ...(params.startTimeSec !== undefined && params.startTimeSec >= 0
      ? { startTimeSec: params.startTimeSec }
      : {}),
    sourceOrigin: 'stremio-web',
  };
}
