import {
  isValidHttpThumbnailUrl,
  type OpenMediaPayload,
  type SubtitleInput,
} from '@floatplay/protocol';

export type StremioMediaType = 'movie' | 'series' | 'anime' | 'channel' | 'tv';

export interface StremioParsedState {
  isStremioWeb: boolean;
  route: 'player' | 'detail' | 'other';
  mediaType?: StremioMediaType;
  imdbId?: string;
  season?: number;
  episode?: number;
  title?: string;
  thumbnailUrl?: string;
  streamUrl?: string;
  headers?: Record<string, string>;
  subtitles: SubtitleInput[];
}

export interface StremioDomSnapshot {
  title?: string;
  thumbnailUrl?: string;
  imdbId?: string;
  season?: number;
  episode?: number;
  videoSrc?: string;
  subtitles: SubtitleInput[];
}

const STREMIO_PLACEHOLDER_TITLES = new Set([
  'stremio',
  'freedom to stream',
  'stremio - freedom to stream',
  'stremio web',
  'undefined',
  'null',
]);

function cleanStremioTitle(raw: string | null | undefined): string | undefined {
  if (!raw || typeof raw !== 'string') {
    return undefined;
  }
  const cleaned = raw
    .replace(/^\(\d+\+?\)\s*/, '')
    .replace(/^Stremio\s*[-–|:]\s*/i, '')
    .replace(/\s*[-–|:]\s*Stremio$/i, '')
    .trim();
  if (!cleaned || STREMIO_PLACEHOLDER_TITLES.has(cleaned.toLowerCase())) {
    return undefined;
  }
  return cleaned;
}

function formatEpisodeTag(season?: number, episode?: number): string | undefined {
  if (
    season === undefined ||
    episode === undefined ||
    !Number.isInteger(season) ||
    !Number.isInteger(episode) ||
    season < 0 ||
    episode < 0
  ) {
    return undefined;
  }
  return `S${String(season).padStart(2, '0')}E${String(episode).padStart(2, '0')}`;
}

/**
 * Derives a deterministic Metahub thumbnail URL for IMDb (`tt...`) catalog items:
 * episode still for series episodes, or background/backdrop for movies and shows.
 */
export function deriveStremioMetahubThumbnail(
  imdbId?: string,
  season?: number,
  episode?: number,
): string | undefined {
  if (!imdbId) {
    return undefined;
  }
  const normalized = imdbId.trim().toLowerCase();
  if (!/^tt\d{6,10}$/.test(normalized)) {
    return undefined;
  }
  const candidate =
    season !== undefined &&
    episode !== undefined &&
    Number.isInteger(season) &&
    Number.isInteger(episode) &&
    season >= 0 &&
    episode >= 0
      ? `https://episodes.metahub.space/${normalized}/${season}/${episode}/w780.jpg`
      : `https://images.metahub.space/background/medium/${normalized}/img`;
  return isValidHttpThumbnailUrl(candidate) ? candidate : undefined;
}

function pickValidStremioThumbnail(
  candidates: Array<unknown>,
  baseUrl?: string,
): string | undefined {
  for (const raw of candidates) {
    if (typeof raw !== 'string') {
      continue;
    }
    const trimmed = raw.trim();
    if (!trimmed || /^(?:data|blob|javascript):/i.test(trimmed)) {
      continue;
    }
    try {
      const parsed = baseUrl ? new URL(trimmed, baseUrl) : new URL(trimmed);
      parsed.hash = '';
      if (isValidHttpThumbnailUrl(parsed.href)) {
        return parsed.href;
      }
    } catch {
      // Ignore malformed thumbnail candidates.
    }
  }
  return undefined;
}

function cleanTorrentStreamTitle(raw: string | undefined): string | undefined {
  if (!raw) {
    return undefined;
  }
  const lines = raw
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
  if (lines.length === 0) {
    return undefined;
  }
  return cleanStremioTitle(lines[0]);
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

function isAddonManifestUrl(candidate: string): boolean {
  try {
    return /\/manifest\.json$/i.test(new URL(candidate).pathname);
  } catch {
    return /\/manifest\.json(?:[?#]|$)/i.test(candidate);
  }
}

interface ExtractedStremioId {
  imdbId?: string;
  season?: number;
  episode?: number;
}

function extractStremioCatalogId(input: string): ExtractedStremioId {
  // 1. Canonical IMDb ID (`tt...`) with optional `:season:episode` tuple.
  const imdbTuple = input.match(/\b(tt\d{6,10}):(\d{1,4}):(\d{1,4})\b/i);
  if (imdbTuple?.[1] && imdbTuple[2] && imdbTuple[3]) {
    return {
      imdbId: imdbTuple[1].toLowerCase(),
      season: Number(imdbTuple[2]),
      episode: Number(imdbTuple[3]),
    };
  }
  const imdbOnly = input.match(/\b(tt\d{6,10})\b/i);
  if (imdbOnly?.[1]) {
    return { imdbId: imdbOnly[1].toLowerCase() };
  }

  // 2. Kitsu anime catalog ID (`kitsu:<id>`, `kitsu:<id>:<episode>`, or `kitsu:<id>:<season>:<episode>`).
  const kitsuSeasonEp = input.match(/\b(kitsu:\d{1,12}):(\d{1,4}):(\d{1,4})\b/i);
  if (kitsuSeasonEp?.[1] && kitsuSeasonEp[2] && kitsuSeasonEp[3]) {
    return {
      imdbId: kitsuSeasonEp[1].toLowerCase(),
      season: Number(kitsuSeasonEp[2]),
      episode: Number(kitsuSeasonEp[3]),
    };
  }
  const kitsuEp = input.match(/\b(kitsu:\d{1,12}):(\d{1,4})\b/i);
  if (kitsuEp?.[1] && kitsuEp[2]) {
    return {
      imdbId: kitsuEp[1].toLowerCase(),
      season: 1,
      episode: Number(kitsuEp[2]),
    };
  }
  const kitsuOnly = input.match(/\b(kitsu:\d{1,12})\b/i);
  if (kitsuOnly?.[1]) {
    return { imdbId: kitsuOnly[1].toLowerCase() };
  }

  // 3. TMDB catalog ID (`tmdb:<id>` or `tmdb:<id>:<season>:<episode>`).
  const tmdbSeasonEp = input.match(/\b(tmdb:\d{1,12}):(\d{1,4}):(\d{1,4})\b/i);
  if (tmdbSeasonEp?.[1] && tmdbSeasonEp[2] && tmdbSeasonEp[3]) {
    return {
      imdbId: tmdbSeasonEp[1].toLowerCase(),
      season: Number(tmdbSeasonEp[2]),
      episode: Number(tmdbSeasonEp[3]),
    };
  }
  const tmdbOnly = input.match(/\b(tmdb:\d{1,12})\b/i);
  if (tmdbOnly?.[1]) {
    return { imdbId: tmdbOnly[1].toLowerCase() };
  }

  return {};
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
 * IMDb/Kitsu/TMDB ID (`tt...`, `kitsu:...`, `tmdb:...`), `season`, `episode`, active stream URL, headers, and subtitles.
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
  const typeMatch = decodedFull.match(/(?:^|\/)(movie|series|anime|channel|tv)(?:\/|$)/i);
  if (typeMatch?.[1]) {
    mediaType = typeMatch[1].toLowerCase() as StremioMediaType;
  }

  // Extract canonical catalog ID (`tt...`, `kitsu:...`, `tmdb:...`) and optional `:season:episode` videoId tuple.
  const extractedFromHash = extractStremioCatalogId(decodedFull);
  let imdbId = extractedFromHash.imdbId;
  let season = extractedFromHash.season;
  let episode = extractedFromHash.episode;

  if (season === undefined || episode === undefined) {
    const queryParams = new URLSearchParams(hashQueryPart);
    const qSeason = queryParams.get('season');
    const qEpisode = queryParams.get('episode');
    if (qSeason !== null && /^\d+$/.test(qSeason)) {
      season = season ?? Number(qSeason);
    }
    if (qEpisode !== null && /^\d+$/.test(qEpisode)) {
      episode = episode ?? Number(qEpisode);
    }
    if (season === undefined || episode === undefined) {
      const sxxExx = decodedFull.match(/\bS(\d{1,2})E(\d{1,3})\b/i);
      if (sxxExx?.[1] && sxxExx?.[2]) {
        season = season ?? Number(sxxExx[1]);
        episode = episode ?? Number(sxxExx[2]);
      }
    }
  }

  let streamUrl: string | undefined;
  let headers: Record<string, string> | undefined;
  let title: string | undefined;
  let metaName: string | undefined;
  let videoName: string | undefined;
  let jsonTitle: string | undefined;
  let streamTitle: string | undefined;
  let thumbnailUrl: string | undefined;
  let subtitles: SubtitleInput[] = [];

  if (route === 'player') {
    const segments = hashPathPart.split('/').filter(Boolean);
    // segments[0] === 'player'
    for (let i = 1; i < segments.length; i++) {
      const seg = segments[i]!;
      const decodedSeg = safeDecodeMulti(seg, 2).trim();

      if (/^https?:\/\//i.test(decodedSeg)) {
        if (!streamUrl && !isAddonManifestUrl(decodedSeg)) {
          streamUrl = decodedSeg;
        }
        continue;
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
          /^https?:\/\//i.test(innerStream.url) &&
          !isAddonManifestUrl(innerStream.url)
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
        const metaObj =
          typeof jsonObj.metaItem === 'object' && jsonObj.metaItem !== null
            ? (jsonObj.metaItem as Record<string, unknown>)
            : jsonObj;
        const videoObj =
          typeof jsonObj.video === 'object' && jsonObj.video !== null
            ? (jsonObj.video as Record<string, unknown>)
            : typeof metaObj.video === 'object' && metaObj.video !== null
              ? (metaObj.video as Record<string, unknown>)
              : null;
        if (!metaName) {
          const candidateMetaName =
            cleanStremioTitle(typeof metaObj.name === 'string' ? metaObj.name : undefined) ??
            cleanStremioTitle(typeof metaObj.title === 'string' ? metaObj.title : undefined) ??
            cleanStremioTitle(typeof jsonObj.name === 'string' ? jsonObj.name : undefined);
          if (candidateMetaName) {
            metaName = candidateMetaName;
          }
        }
        if (!videoName && videoObj) {
          const candidateVideoName =
            cleanStremioTitle(typeof videoObj.name === 'string' ? videoObj.name : undefined) ??
            cleanStremioTitle(typeof videoObj.title === 'string' ? videoObj.title : undefined);
          if (candidateVideoName) {
            videoName = candidateVideoName;
          }
        }
        if (!jsonTitle && typeof jsonObj.title === 'string') {
          const candidate = jsonObj.title.trim();
          if (candidate && !/\r?\n/.test(candidate)) {
            jsonTitle = cleanStremioTitle(candidate);
          } else if (candidate && !streamTitle) {
            streamTitle = cleanTorrentStreamTitle(candidate);
          }
        }
        if (!streamTitle && typeof innerStream.title === 'string') {
          const candidate = innerStream.title.trim();
          if (candidate) {
            streamTitle = /\r?\n/.test(candidate)
              ? cleanTorrentStreamTitle(candidate)
              : cleanStremioTitle(candidate);
          }
        }
        if (!thumbnailUrl) {
          thumbnailUrl = pickValidStremioThumbnail([
            videoObj?.thumbnail,
            innerStream.thumbnail,
            metaObj.poster,
            metaObj.background,
            jsonObj.thumbnail,
            jsonObj.poster,
          ]);
        }
        for (const candidate of [
          jsonObj.videoId,
          jsonObj.video_id,
          metaObj.id,
          metaObj.imdb_id,
          innerStream.bingeGroup,
        ]) {
          if (typeof candidate !== 'string') continue;
          const extracted = extractStremioCatalogId(candidate);
          if (extracted.imdbId) {
            imdbId = imdbId ?? extracted.imdbId;
          }
          if (extracted.season !== undefined && extracted.episode !== undefined) {
            season = season ?? extracted.season;
            episode = episode ?? extracted.episode;
          }
        }
      }
    }

    if (!streamUrl && hashQueryPart) {
      const q = new URLSearchParams(hashQueryPart);
      const qStream = q.get('stream') ?? q.get('url');
      if (qStream && /^https?:\/\//i.test(qStream) && !isAddonManifestUrl(qStream)) {
        streamUrl = qStream;
      }
    }
  }

  if (!title) {
    if (metaName) {
      const epTag = formatEpisodeTag(season, episode);
      const hasEpTag = epTag ? metaName.toUpperCase().includes(epTag) : false;
      const parts = [metaName];
      if (epTag && !hasEpTag) {
        parts.push(epTag);
      }
      if (videoName && videoName.toLowerCase() !== metaName.toLowerCase()) {
        title = `${parts.join(' ')} - ${videoName}`;
      } else {
        title = parts.join(' ');
      }
    } else if (jsonTitle) {
      title = jsonTitle;
    } else if (videoName) {
      const epTag = formatEpisodeTag(season, episode);
      title = epTag && !videoName.toUpperCase().includes(epTag) ? `${epTag} - ${videoName}` : videoName;
    } else if (streamTitle) {
      title = streamTitle;
    }
  }

  if (!thumbnailUrl) {
    thumbnailUrl = deriveStremioMetahubThumbnail(imdbId, season, episode);
  }

  return {
    isStremioWeb,
    route,
    ...(mediaType ? { mediaType } : {}),
    ...(imdbId ? { imdbId } : {}),
    ...(season !== undefined ? { season } : {}),
    ...(episode !== undefined ? { episode } : {}),
    ...(title ? { title } : {}),
    ...(thumbnailUrl ? { thumbnailUrl } : {}),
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
    const cleaned = cleanStremioTitle(raw);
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

  let thumbnailUrl: string | undefined;
  if (typeof doc.querySelector === 'function') {
    const imgCandidates = [
      doc.querySelector('img[src*="episodes.metahub.space"]'),
      doc.querySelector('img[src*="metahub.space"]'),
      doc.querySelector('[class*="poster"] img'),
      doc.querySelector('[class*="thumbnail"] img'),
    ];
    thumbnailUrl = pickValidStremioThumbnail(
      imgCandidates.map((img) => img?.getAttribute?.('src') ?? (img as HTMLImageElement | null)?.src),
      baseUrl ?? doc.URL,
    );
  }
  if (!thumbnailUrl) {
    thumbnailUrl = deriveStremioMetahubThumbnail(imdbId, season, episode);
  }

  const video = doc.querySelector('video');
  const rawVideoSrc = video?.currentSrc || video?.getAttribute('src') || '';
  const videoSrc = /^https?:\/\//i.test(rawVideoSrc) ? rawVideoSrc : undefined;

  return {
    ...(title ? { title } : {}),
    ...(thumbnailUrl ? { thumbnailUrl } : {}),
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
  const mediaType =
    params.hashState.mediaType === 'movie' || params.hashState.mediaType === 'series'
      ? params.hashState.mediaType
      : undefined;
  const season = params.hashState.season ?? params.dom?.season;
  const episode = params.hashState.episode ?? params.dom?.episode;

  return {
    url,
    ...(title ? { title } : {}),
    ...(Object.keys(headers).length > 0 ? { headers } : {}),
    ...(mergedSubtitles.length > 0 ? { subtitles: mergedSubtitles } : {}),
    ...(imdbId ? { imdbId } : {}),
    ...(mediaType ? { mediaType } : {}),
    ...(season !== undefined ? { season } : {}),
    ...(episode !== undefined ? { episode } : {}),
    ...(params.startTimeSec !== undefined && params.startTimeSec >= 0
      ? { startTimeSec: params.startTimeSec }
      : {}),
    sourceOrigin: 'stremio-web',
  };
}
