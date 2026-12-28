import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { registerHooks } from 'node:module';
import { fileURLToPath } from 'node:url';

import {
  createInitialPlaybackState,
  type OpenMediaPayload,
  type PlaybackState,
} from '@floatplay/protocol';
import {
  TabStreamRingBuffer,
  classifyStreamUrl,
  extractPlaybackHeaders,
  extractYouTubeVideoId,
  isDrmStreamingSite,
  isLiveStreamPageUrl,
  isPrefetchableYouTubeUrl,
  isTwitchLiveUrl,
  isYtdlpPreferredSite,
} from '../src/lib/sniffer.ts';
import {
  buildStremioOpenMediaPayload,
  deriveStremioMetahubThumbnail,
  extractStremioDomSnapshot,
  isStremioWebUrl,
  parseStremioWebHash,
} from '../src/lib/stremio.ts';
import { resolvePopOutPayload } from '../src/lib/popoutResolver.ts';
import {
  disableNativePictureInPicture,
  extractBestPageTitle,
  extractPageThumbnail,
  extractThumbnailForUrl,
  extractThumbnailFromLinkElement,
  extractTitleFromLinkElement,
  isEligibleVideoSize,
  isLiveVideoElement,
  isYouTubeLiveBadgeActive,
  restoreNativePictureInPicture,
  sanitizeTabTitleFallback,
} from '../src/lib/videoUtils.ts';
import {
  FIREFOX_AMO_GECKO_ID,
  FIREFOX_MIN_VERSION,
  transformManifestForFirefox,
} from '../src/lib/firefoxManifest.ts';
import type {
  ActivePopOutSession,
  BackgroundRpcClient,
  ChromeApiSubset,
  ScriptingExecuteInjectionLike,
  StorageAreaSubset,
} from '../src/background.ts';
import {
  checkHostPermissionSafe,
  formatPipTimestamp,
  readStorageKeySafe,
  requestHostPermissionDetailed,
  requestHostPermissionSafe,
  sendNativeMessageSafe,
} from '../src/lib/browserApi.ts';
import {
  evaluateRpcMediaAgainstSession,
  isEphemeralFloatPlayStreamUrl,
  syncYouTubePlayerInPage,
  urlsMatchForSync,
} from '../src/lib/youtubeSync.ts';

const sdkDistUrl = new URL('../../../packages/web-sdk/dist/index.js', import.meta.url);
if (!fs.existsSync(sdkDistUrl)) {
  const sdkSrcHref = new URL('../../../packages/web-sdk/src/index.ts', import.meta.url).href;
  registerHooks({
    resolve(specifier, context, nextResolve) {
      if (specifier === '@floatplay/web-sdk') {
        return { url: sdkSrcHref, shortCircuit: true };
      }
      return nextResolve(specifier, context);
    },
  });
}

const {
  createBackgroundController,
  FLOATPLAY_NATIVE_HOST_NAME,
  POPOUT_CONTEXT_MENU_DOCUMENT_URL_PATTERNS,
  POPOUT_CONTEXT_MENU_ID,
  POPOUT_CONTEXT_MENU_TITLE,
  QUEUE_CONTEXT_MENU_DOCUMENT_URL_PATTERNS,
  QUEUE_CONTEXT_MENU_ID,
  QUEUE_CONTEXT_MENU_TITLE,
  STREMIO_CONTEXT_MENU_ID,
  STREMIO_CONTEXT_MENU_TITLE,
} = await import('../src/background.ts');

describe('@floatplay/browser-extension stream sniffer & header extraction', () => {
  it('classifies HLS, DASH, MKV, MP4, WebM, and Stremio local streams while ignoring chunks', () => {
    const masterHls = classifyStreamUrl('https://cdn.example.com/hls/master.m3u8?token=abc');
    assert.equal(masterHls?.kind, 'hls');

    const variantHls = classifyStreamUrl('https://cdn.example.com/hls/720p.m3u8');
    assert.equal(variantHls?.kind, 'hls');
    assert.ok((masterHls?.score ?? 0) > (variantHls?.score ?? 0));

    assert.equal(classifyStreamUrl('https://cdn.example.com/dash/manifest.mpd')?.kind, 'dash');
    assert.equal(classifyStreamUrl('https://cdn.example.com/video/movie.mkv')?.kind, 'mkv');
    assert.equal(classifyStreamUrl('https://cdn.example.com/video/clip.mp4')?.kind, 'mp4');
    assert.equal(classifyStreamUrl('https://cdn.example.com/video/clip.webm')?.kind, 'webm');

    // Extensionless URL detected via Content-Type response header
    assert.equal(
      classifyStreamUrl('https://edge.example.com/stream?id=42', 'application/vnd.apple.mpegurl; charset=utf-8')
        ?.kind,
      'hls',
    );
    assert.equal(
      classifyStreamUrl('https://edge.example.com/stream?id=43', 'application/dash+xml')?.kind,
      'dash',
    );

    // Stremio local torrent HTTP endpoint vs non-media stats endpoint
    assert.equal(
      classifyStreamUrl('http://127.0.0.1:11470/abcdef1234567890/0')?.kind,
      'stremio',
    );
    assert.equal(classifyStreamUrl('http://127.0.0.1:11470/stats.json'), null);

    // Ignore FloatPlay's own local RPC, MSE chunks, subtitles, and blob URLs
    assert.equal(classifyStreamUrl('http://127.0.0.1:21470/v1/health'), null);
    assert.equal(classifyStreamUrl('https://cdn.example.com/hls/seg-0042.m4s'), null);
    assert.equal(classifyStreamUrl('https://cdn.example.com/hls/init.mp4'), null);
    assert.equal(classifyStreamUrl('https://cdn.example.com/hls/chunk_19.ts'), null);
    assert.equal(
      classifyStreamUrl('https://rr3---sn-a5mekn7z.googlevideo.com/videoplayback?itag=248&sq=12&rn=4'),
      null,
    );
    assert.equal(classifyStreamUrl('https://cdn.example.com/subs/en.vtt'), null);
    assert.equal(classifyStreamUrl('blob:https://example.com/1234-5678'), null);
  });

  it('detects yt-dlp preferred video platforms accurately', () => {
    assert.equal(isYtdlpPreferredSite('https://www.youtube.com/watch?v=dQw4w9WgXcQ'), true);
    assert.equal(isYtdlpPreferredSite('https://youtu.be/dQw4w9WgXcQ'), true);
    assert.equal(isYtdlpPreferredSite('https://www.twitch.tv/videos/123456'), true);
    assert.equal(isYtdlpPreferredSite('https://vimeo.com/76979871'), true);
    assert.equal(isYtdlpPreferredSite('https://web.stremio.com/#/detail/movie/tt0133093'), false);
    assert.equal(isYtdlpPreferredSite('https://example.com/player'), false);
  });

  it('extracts Referer, Cookie, User-Agent, and Authorization headers case-insensitively', () => {
    const headers = extractPlaybackHeaders([
      { name: 'accept', value: '*/*' },
      { name: 'referer', value: 'https://player.example.com/embed/1' },
      { name: 'Cookie', value: 'sid=abc' },
      { name: 'cookie', value: 'cf_clearance=xyz' },
      { name: 'user-agent', value: 'Mozilla/5.0 Test' },
      { name: 'AUTHORIZATION', value: 'Bearer secret-jwt' },
      { name: 'x-ignored', value: 'nope' },
      { name: 'referer', value: '   ' },
    ]);

    assert.deepEqual(headers, {
      Referer: 'https://player.example.com/embed/1',
      Cookie: 'sid=abc; cf_clearance=xyz',
      'User-Agent': 'Mozilla/5.0 Test',
      Authorization: 'Bearer secret-jwt',
    });
  });

  it('retains highest-priority streams per tab in TabStreamRingBuffer and merges headers', () => {
    const buffer = new TabStreamRingBuffer(3);

    const hls = classifyStreamUrl('https://cdn.example.com/master.m3u8')!;
    const mp4a = classifyStreamUrl('https://cdn.example.com/preview-1.mp4')!;
    const mp4b = classifyStreamUrl('https://cdn.example.com/preview-2.mp4')!;
    const mp4c = classifyStreamUrl('https://cdn.example.com/preview-3.mp4')!;

    buffer.record(7, hls, { Referer: 'https://site.example/' }, 100);
    buffer.record(7, mp4a, {}, 200);
    buffer.record(7, mp4b, {}, 300);
    // Capacity is 3 -> adding mp4c must evict lowest-scoring oldest preview, keeping master.m3u8!
    buffer.record(7, mp4c, {}, 400);

    // Refresh master.m3u8 with Cookie header
    buffer.record(7, hls, { Cookie: 'auth=1' }, 500);

    const tabStreams = buffer.getStreams(7);
    assert.equal(tabStreams.length, 3);
    assert.equal(tabStreams[0]?.url, 'https://cdn.example.com/master.m3u8');
    assert.deepEqual(tabStreams[0]?.headers, {
      Referer: 'https://site.example/',
      Cookie: 'auth=1',
    });

    assert.equal(
      buffer.getBestStream(7, 'https://cdn.example.com/preview-3.mp4')?.url,
      'https://cdn.example.com/preview-3.mp4',
    );
    assert.equal(
      buffer.getBestStream(7, 'blob:https://site.example/uuid')?.url,
      'https://cdn.example.com/master.m3u8',
    );

    buffer.clearTab(7);
    assert.deepEqual(buffer.getStreams(7), []);
  });

  it('classifies Twitch live channel URLs vs VOD/clip/directory pages and YouTube live routes', () => {
    assert.equal(isTwitchLiveUrl('https://www.twitch.tv/shroud'), true);
    assert.equal(isTwitchLiveUrl('https://twitch.tv/tarik/'), true);
    assert.equal(isTwitchLiveUrl('https://m.twitch.tv/xqc?referrer=raid'), true);

    assert.equal(isTwitchLiveUrl('https://www.twitch.tv/'), false);
    assert.equal(isTwitchLiveUrl('https://www.twitch.tv/videos/123456'), false);
    assert.equal(isTwitchLiveUrl('https://www.twitch.tv/shroud/videos'), false);
    assert.equal(isTwitchLiveUrl('https://www.twitch.tv/shroud/clip/NicePlay'), false);
    assert.equal(isTwitchLiveUrl('https://clips.twitch.tv/NicePlay'), false);
    assert.equal(isTwitchLiveUrl('https://www.twitch.tv/directory/category/just-chatting'), false);
    assert.equal(isTwitchLiveUrl('https://www.twitch.tv/settings/profile'), false);
    assert.equal(isTwitchLiveUrl('https://www.twitch.tv/u/someone'), false);
    assert.equal(isTwitchLiveUrl('https://www.twitch.tv/search?term=valorant'), false);

    assert.equal(isLiveStreamPageUrl('https://www.twitch.tv/shroud'), true);
    assert.equal(isLiveStreamPageUrl('https://www.youtube.com/live/jfKfPfyJRdk'), true);
    assert.equal(isLiveStreamPageUrl('https://www.youtube.com/@LofiGirl/live'), true);
    assert.equal(isLiveStreamPageUrl('https://www.youtube.com/channel/UC12345/live'), true);
    assert.equal(isLiveStreamPageUrl('https://www.youtube.com/c/ChannelName/live'), true);
    assert.equal(isLiveStreamPageUrl('https://www.youtube.com/watch?v=dQw4w9WgXcQ'), false);
    assert.equal(isLiveStreamPageUrl('https://www.twitch.tv/videos/123456'), false);

    // Live URLs are excluded from long-lived YouTube VOD prefetching
    assert.equal(isPrefetchableYouTubeUrl('https://www.youtube.com/live/jfKfPfyJRdk'), false);
    assert.equal(isPrefetchableYouTubeUrl('https://www.youtube.com/@LofiGirl/live'), false);
    assert.equal(isPrefetchableYouTubeUrl('https://www.youtube.com/watch?v=dQw4w9WgXcQ'), true);
  });
});

describe('@floatplay/browser-extension Stremio Web hash & IMDb parser', () => {
  it('identifies Stremio Web domains', () => {
    assert.equal(isStremioWebUrl('https://web.stremio.com/#/detail/movie/tt0133093'), true);
    assert.equal(isStremioWebUrl('https://app.stremio.com/'), true);
    assert.equal(isStremioWebUrl('https://strem.io/#/'), true);
    assert.equal(isStremioWebUrl('https://youtube.com/watch?v=123'), false);
  });

  it('parses IMDb ID, season, and episode from Stremio Web detail & player hashes', () => {
    const detail = parseStremioWebHash(
      'https://web.stremio.com/#/detail/series/tt0944947/tt0944947%3A1%3A2',
    );
    assert.equal(detail.isStremioWeb, true);
    assert.equal(detail.route, 'detail');
    assert.equal(detail.mediaType, 'series');
    assert.equal(detail.imdbId, 'tt0944947');
    assert.equal(detail.season, 1);
    assert.equal(detail.episode, 2);

    const doubleEncodedPlayer = parseStremioWebHash(
      'https://web.stremio.com/#/player/https%3A%2F%2Fdebrid.example%2Fstream.mkv/series/tt1234567/tt1234567%253A3%253A11',
    );
    assert.equal(doubleEncodedPlayer.route, 'player');
    assert.equal(doubleEncodedPlayer.mediaType, 'series');
    assert.equal(doubleEncodedPlayer.imdbId, 'tt1234567');
    assert.equal(doubleEncodedPlayer.season, 3);
    assert.equal(doubleEncodedPlayer.episode, 11);
    assert.equal(doubleEncodedPlayer.streamUrl, 'https://debrid.example/stream.mkv');
  });

  it('extracts base64-encoded Stremio stream JSON with proxy headers and subtitles', () => {
    const streamMeta = {
      title: 'Example Anime S02E04',
      stream: {
        url: 'https://cdn.debrid.example/files/ep4.mkv',
        behaviorHints: {
          proxyHeaders: {
            request: {
              Referer: 'https://addon.example/',
              Authorization: 'Bearer abc',
            },
          },
        },
        subtitles: [
          {
            url: 'https://subs.strem.io/en.srt',
            lang: 'eng',
            label: 'English (OpenSubtitles)',
          },
        ],
      },
    };
    const b64url = Buffer.from(JSON.stringify(streamMeta), 'utf8')
      .toString('base64')
      .replace(/\+/g, '-')
      .replace(/\//g, '_')
      .replace(/=+$/, '');

    const parsed = parseStremioWebHash(
      `https://web.stremio.com/#/player/${b64url}/series/tt2098220/tt2098220%3A2%3A4`,
    );
    assert.equal(parsed.streamUrl, 'https://cdn.debrid.example/files/ep4.mkv');
    assert.equal(parsed.title, 'Example Anime S02E04');
    assert.equal(parsed.imdbId, 'tt2098220');
    assert.equal(parsed.season, 2);
    assert.equal(parsed.episode, 4);
    assert.deepEqual(parsed.headers, {
      Referer: 'https://addon.example/',
      Authorization: 'Bearer abc',
    });
    assert.equal(parsed.subtitles.length, 1);

    const payload = buildStremioOpenMediaPayload({
      hashState: parsed,
      sniffedHeaders: { 'User-Agent': 'Chrome/130' },
      startTimeSec: 318.5,
    });
    assert.ok(payload);
    assert.equal(payload!.url, 'https://cdn.debrid.example/files/ep4.mkv');
    assert.equal(payload!.sourceOrigin, 'stremio-web');
    assert.equal(payload!.startTimeSec, 318.5);
    assert.deepEqual(payload!.headers, {
      Referer: 'https://addon.example/',
      Authorization: 'Bearer abc',
      'User-Agent': 'Chrome/130',
    });
  });

  it('extracts P2P infoHash stream URL and later meta segments from Stremio Web player hashes', () => {
    const streamSeg = Buffer.from(
      JSON.stringify({
        infoHash: '546A34F3D494AA47D5EB7B18806927C250C67862',
        fileIdx: 2,
      }),
      'utf8',
    ).toString('base64url');
    const metaSeg = Buffer.from(
      JSON.stringify({
        title: 'Game of Thrones S01E03',
        videoId: 'tt0944947:1:3',
      }),
      'utf8',
    ).toString('base64url');

    const parsed = parseStremioWebHash(
      `https://web.stremio.com/#/player/${streamSeg}/${metaSeg}`,
    );
    assert.equal(
      parsed.streamUrl,
      'http://127.0.0.1:11470/546a34f3d494aa47d5eb7b18806927c250c67862/2',
    );
    assert.equal(parsed.imdbId, 'tt0944947');
    assert.equal(parsed.season, 1);
    assert.equal(parsed.episode, 3);
    assert.equal(parsed.title, 'Game of Thrones S01E03');
  });

  it('guards #/player/ streamUrl against addon manifest.json transport segments and later HTTP URLs', () => {
    const streamSeg = Buffer.from(
      JSON.stringify({
        url: 'https://cdn.debrid.example/files/s01e02.mkv',
        title: 'Show S01E02',
      }),
      'utf8',
    ).toString('base64url');
    const transportAddon = encodeURIComponent(
      'https://torrentio.strem.fun/providers=yts|sort=qualitysize/manifest.json',
    );
    const metaAddon = encodeURIComponent('https://v3-cinemeta.strem.io/manifest.json');

    const withManifests = parseStremioWebHash(
      `https://web.stremio.com/#/player/${streamSeg}/${transportAddon}/${metaAddon}/series/tt0944947/tt0944947%3A1%3A2`,
    );
    assert.equal(withManifests.streamUrl, 'https://cdn.debrid.example/files/s01e02.mkv');
    assert.equal(withManifests.imdbId, 'tt0944947');
    assert.equal(withManifests.season, 1);
    assert.equal(withManifests.episode, 2);

    // When the first segment lacks a playable URL, manifest.json transport URLs must not be adopted as streamUrl.
    const noUrlSeg = Buffer.from(JSON.stringify({ title: 'External Only' }), 'utf8').toString(
      'base64url',
    );
    const manifestOnly = parseStremioWebHash(
      `https://web.stremio.com/#/player/${noUrlSeg}/${transportAddon}/${metaAddon}/movie/tt0133093/tt0133093`,
    );
    assert.equal(manifestOnly.streamUrl, undefined);
    assert.equal(manifestOnly.imdbId, 'tt0133093');

    // Direct stream URL in segment 1 still allows subsequent metadata segments to be parsed without overwriting streamUrl.
    const metaSeg = Buffer.from(
      JSON.stringify({ title: 'Follow-up Meta', videoId: 'tt0944947:2:5' }),
      'utf8',
    ).toString('base64url');
    const directThenMeta = parseStremioWebHash(
      `https://web.stremio.com/#/player/${encodeURIComponent('https://cdn.debrid.example/direct.mkv')}/${transportAddon}/${metaSeg}`,
    );
    assert.equal(directThenMeta.streamUrl, 'https://cdn.debrid.example/direct.mkv');
    assert.equal(directThenMeta.imdbId, 'tt0944947');
    assert.equal(directThenMeta.season, 2);
    assert.equal(directThenMeta.episode, 5);
  });

  it('parses kitsu:* and tmdb:* series, anime, and movie catalog IDs from hashes and stream JSON', () => {
    const kitsu2Part = parseStremioWebHash(
      'https://web.stremio.com/#/detail/anime/kitsu%3A12345/kitsu%3A12345%3A5',
    );
    assert.equal(kitsu2Part.route, 'detail');
    assert.equal(kitsu2Part.mediaType, 'anime');
    assert.equal(kitsu2Part.imdbId, 'kitsu:12345');
    assert.equal(kitsu2Part.season, 1);
    assert.equal(kitsu2Part.episode, 5);

    const kitsu3Part = parseStremioWebHash(
      'https://web.stremio.com/#/detail/anime/kitsu%3A12345/kitsu%3A12345%3A2%3A4',
    );
    assert.equal(kitsu3Part.imdbId, 'kitsu:12345');
    assert.equal(kitsu3Part.season, 2);
    assert.equal(kitsu3Part.episode, 4);

    const kitsuMovie = parseStremioWebHash(
      'https://web.stremio.com/#/detail/movie/kitsu%3A10381',
    );
    assert.equal(kitsuMovie.mediaType, 'movie');
    assert.equal(kitsuMovie.imdbId, 'kitsu:10381');
    assert.equal(kitsuMovie.season, undefined);
    assert.equal(kitsuMovie.episode, undefined);

    const tmdbSeries = parseStremioWebHash(
      'https://web.stremio.com/#/detail/series/tmdb%3A1396/tmdb%3A1396%3A2%3A7',
    );
    assert.equal(tmdbSeries.mediaType, 'series');
    assert.equal(tmdbSeries.imdbId, 'tmdb:1396');
    assert.equal(tmdbSeries.season, 2);
    assert.equal(tmdbSeries.episode, 7);

    const tmdbMovie = parseStremioWebHash(
      'https://web.stremio.com/#/detail/movie/tmdb%3A603',
    );
    assert.equal(tmdbMovie.mediaType, 'movie');
    assert.equal(tmdbMovie.imdbId, 'tmdb:603');
    assert.equal(tmdbMovie.season, undefined);
    assert.equal(tmdbMovie.episode, undefined);

    const jsonKitsuSeg = Buffer.from(
      JSON.stringify({
        url: 'https://cdn.debrid.example/frieren-ep6.mkv',
        videoId: 'KITSU:12345:6',
      }),
      'utf8',
    ).toString('base64url');
    const jsonKitsuParsed = parseStremioWebHash(
      `https://web.stremio.com/#/player/${jsonKitsuSeg}/${encodeURIComponent('https://anime-kitsu.strem.fun/manifest.json')}`,
    );
    assert.equal(jsonKitsuParsed.streamUrl, 'https://cdn.debrid.example/frieren-ep6.mkv');
    assert.equal(jsonKitsuParsed.imdbId, 'kitsu:12345');
    assert.equal(jsonKitsuParsed.season, 1);
    assert.equal(jsonKitsuParsed.episode, 6);

    const payload = buildStremioOpenMediaPayload({ hashState: jsonKitsuParsed });
    assert.equal(payload?.imdbId, 'kitsu:12345');
    assert.equal(payload?.season, 1);
    assert.equal(payload?.episode, 6);
    assert.equal('mediaType' in (payload ?? {}), false);

    const moviePayload = buildStremioOpenMediaPayload({
      hashState: {
        ...tmdbMovie,
        streamUrl: 'https://cdn.debrid.example/matrix.mkv',
      },
    });
    assert.equal(moviePayload?.mediaType, 'movie');

    const seriesPayload = buildStremioOpenMediaPayload({
      hashState: {
        ...tmdbSeries,
        streamUrl: 'https://cdn.debrid.example/bb-s02e07.mkv',
      },
    });
    assert.equal(seriesPayload?.mediaType, 'series');

    const animePayload = buildStremioOpenMediaPayload({
      hashState: {
        ...kitsu2Part,
        streamUrl: 'https://cdn.debrid.example/ep5.mkv',
      },
    });
    assert.equal('mediaType' in (animePayload ?? {}), false);
  });

  it('preserves explicitPayload imdbId/season/episode fallback while blocking cross-title/movie leakage from stale stremioState', () => {
    const ringBuffer = new TabStreamRingBuffer(10);
    const streamUrl = 'https://cdn.debrid.example/preferred-ep2.mkv';
    const staleSeriesState = {
      stremio: {
        isStremioWeb: true,
        route: 'player' as const,
        mediaType: 'series' as const,
        imdbId: 'tt0944947',
        season: 1,
        episode: 1,
        title: 'Game of Thrones S01E01',
        subtitles: [
          {
            url: 'https://subs.example/got-s01e01.srt',
            lang: 'eng',
            label: 'GoT English',
            source: 'stremio' as const,
          },
        ],
      },
      updatedAt: Date.now(),
    };

    // 1. explicitPayload provides Stremio identity when stremioState is absent
    const fromExplicitOnly = resolvePopOutPayload({
      tabId: 5,
      pageUrl: 'https://web.stremio.com/#/player/series',
      preferredStreamUrl: streamUrl,
      explicitPayload: {
        imdbId: 'tmdb:1396',
        season: 2,
        episode: 7,
        sourceOrigin: 'stremio-web',
      },
      ringBuffer,
    });
    assert.ok(fromExplicitOnly);
    assert.equal(fromExplicitOnly!.payload.url, streamUrl);
    assert.equal(fromExplicitOnly!.payload.imdbId, 'tmdb:1396');
    assert.equal(fromExplicitOnly!.payload.season, 2);
    assert.equal(fromExplicitOnly!.payload.episode, 7);

    // 2. Same catalog ID (case-insensitive) falls back missing season from stremioState
    const sameSeries = resolvePopOutPayload({
      tabId: 5,
      pageUrl: 'https://web.stremio.com/#/player/series',
      preferredStreamUrl: streamUrl,
      explicitPayload: {
        imdbId: 'TT0944947',
        episode: 2,
      },
      stremioState: staleSeriesState,
      ringBuffer,
    });
    assert.ok(sameSeries);
    assert.equal(sameSeries!.payload.imdbId, 'TT0944947');
    assert.equal(sameSeries!.payload.season, 1);
    assert.equal(sameSeries!.payload.episode, 2);

    // 3. Different catalog ID in preferredStreamUrl must NOT inherit stale season/episode
    const differentSeries = resolvePopOutPayload({
      tabId: 5,
      pageUrl: 'https://web.stremio.com/#/player/series',
      preferredStreamUrl: streamUrl,
      explicitPayload: {
        imdbId: 'kitsu:12345',
        episode: 9,
      },
      stremioState: staleSeriesState,
      ringBuffer,
    });
    assert.ok(differentSeries);
    assert.equal(differentSeries!.payload.imdbId, 'kitsu:12345');
    assert.equal(differentSeries!.payload.season, undefined);
    assert.equal(differentSeries!.payload.episode, 9);

    // 4. Movie pop-out in isStremio branch must NOT inherit stale series season/episode/title/subtitles
    const movieOverSeries = resolvePopOutPayload({
      tabId: 5,
      pageUrl: 'https://web.stremio.com/#/detail/movie/tt0133093',
      pageTitle: 'The Matrix',
      explicitPayload: {
        url: 'https://cdn.debrid.example/matrix.mkv',
        imdbId: 'tt0133093',
        sourceOrigin: 'stremio-web',
      },
      stremioState: staleSeriesState,
      ringBuffer,
    });
    assert.ok(movieOverSeries);
    assert.equal(movieOverSeries!.payload.imdbId, 'tt0133093');
    assert.equal(movieOverSeries!.payload.season, undefined);
    assert.equal(movieOverSeries!.payload.episode, undefined);
    assert.equal(movieOverSeries!.payload.title, 'The Matrix');
    assert.equal(movieOverSeries!.payload.subtitles, undefined);
  });
});

describe('@floatplay/browser-extension pop-out resolver & video threshold', () => {
  it('enforces >=160x100 video element eligibility threshold', () => {
    assert.equal(isEligibleVideoSize(160, 100), true);
    assert.equal(isEligibleVideoSize(1280, 720), true);
    assert.equal(isEligibleVideoSize(159, 100), false);
    assert.equal(isEligibleVideoSize(160, 99), false);
    assert.equal(isEligibleVideoSize(0, 0), false);
  });

  it('resolves sniffed HLS stream + headers vs YouTube yt-dlp vs Stremio Web', () => {
    const ringBuffer = new TabStreamRingBuffer(10);
    ringBuffer.record(
      1,
      classifyStreamUrl('https://cdn.site.example/live/master.m3u8')!,
      {
        Referer: 'https://site.example/watch/1',
        Cookie: 'token=xyz',
      },
      1000,
    );

    const hlsPopout = resolvePopOutPayload({
      tabId: 1,
      pageUrl: 'https://site.example/watch/1',
      pageTitle: 'Live Stream',
      startTimeSec: 45.2,
      ringBuffer,
    });
    assert.ok(hlsPopout);
    assert.equal(hlsPopout!.resolveWithYtdlp, false);
    assert.equal(hlsPopout!.payload.url, 'https://cdn.site.example/live/master.m3u8');
    assert.equal(hlsPopout!.payload.startTimeSec, 45.2);
    assert.deepEqual(hlsPopout!.payload.headers, {
      Referer: 'https://site.example/watch/1',
      Cookie: 'token=xyz',
    });

    const ytPopout = resolvePopOutPayload({
      tabId: 2,
      pageUrl: 'https://www.youtube.com/watch?v=abc123',
      pageTitle: 'YouTube Video',
      startTimeSec: 120,
      ringBuffer,
    });
    assert.ok(ytPopout);
    assert.equal(ytPopout!.resolveWithYtdlp, true);
    assert.equal(ytPopout!.payload.url, 'https://www.youtube.com/watch?v=abc123');
    assert.equal(ytPopout!.payload.startTimeSec, 120);
  });

  it('detects DRM streaming sites and routes them to playbackBackend: "webview" without yt-dlp', () => {
    const drmUrls = [
      'https://www.netflix.com/watch/80192098',
      'https://www.disneyplus.com/video/abc',
      'https://app.primevideo.com/detail/xyz',
      'https://play.max.com/video/watch/123',
      'https://play.hbomax.com/episode/1',
      'https://tv.apple.com/us/episode/1',
      'https://www.hulu.com/watch/999',
      'https://www.paramountplus.com/shows/1',
      'https://www.peacocktv.com/watch/playback/1',
      'https://www.crunchyroll.com/watch/G6497Z123',
      'https://globoplay.globo.com/v/123456/',
      'https://www.starplus.com/video/1',
      'https://www.skyshowtime.com/watch/1',
      'https://www.discoveryplus.com/video/1',
      'https://www.dazn.com/en-US/home/1',
      'https://www.amazon.com/gp/video/detail/B08XYZ',
      'https://www.amazon.co.uk/dp/B09VIDEO12',
    ];
    for (const url of drmUrls) {
      assert.equal(isDrmStreamingSite(url), true, `expected DRM match for ${url}`);
    }

    const nonDrmUrls = [
      'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
      'https://web.stremio.com/#/detail/movie/tt0133093',
      'https://www.amazon.com/gp/cart/view.html',
      'https://cdn.example.com/movie.mp4',
      'javascript:alert(1)',
    ];
    for (const url of nonDrmUrls) {
      assert.equal(isDrmStreamingSite(url), false, `expected non-DRM for ${url}`);
    }

    const ringBuffer = new TabStreamRingBuffer(10);
    // Even if a preview/trailer MP4 was sniffed on Netflix, auto pop-out routes to WebView2 DRM player.
    ringBuffer.record(
      11,
      classifyStreamUrl('https://occ-0.nflxvideo.net/preview.mp4')!,
      { Referer: 'https://www.netflix.com/' },
      1000,
    );

    const netflixPopout = resolvePopOutPayload({
      tabId: 11,
      pageUrl: 'https://www.netflix.com/watch/80192098',
      pageTitle: 'Netflix — Episode 1',
      startTimeSec: 215.5,
      ringBuffer,
    });
    assert.ok(netflixPopout);
    assert.equal(netflixPopout!.resolveWithYtdlp, false);
    assert.equal(netflixPopout!.payload.url, 'https://www.netflix.com/watch/80192098');
    assert.equal(netflixPopout!.payload.title, 'Netflix — Episode 1');
    assert.equal(netflixPopout!.payload.startTimeSec, 215.5);
    assert.equal(netflixPopout!.payload.sourceOrigin, 'netflix.com');
    assert.equal(netflixPopout!.payload.playbackBackend, 'webview');

    for (const [pageUrl, expectedOrigin] of [
      ['https://www.disneyplus.com/video/abc', 'disneyplus.com'],
      ['https://app.primevideo.com/detail/xyz', 'app.primevideo.com'],
      ['https://www.amazon.com/gp/video/detail/B08XYZ', 'amazon.com'],
    ] as const) {
      const popout = resolvePopOutPayload({
        tabId: 11,
        pageUrl,
        ringBuffer,
      });
      assert.ok(popout, `expected popout for ${pageUrl}`);
      assert.equal(popout!.resolveWithYtdlp, false);
      assert.equal(popout!.payload.playbackBackend, 'webview');
      assert.equal(popout!.payload.sourceOrigin, expectedOrigin);
    }

    // Explicit manual stream override still takes precedence over DRM host routing.
    const manualOverride = resolvePopOutPayload({
      tabId: 11,
      pageUrl: 'https://www.netflix.com/watch/80192098',
      preferredStreamUrl: 'https://occ-0.nflxvideo.net/preview.mp4',
      ringBuffer,
    });
    assert.equal(manualOverride?.payload.url, 'https://occ-0.nflxvideo.net/preview.mp4');
    assert.equal(manualOverride?.payload.playbackBackend, undefined);
  });

  it('omits startTimeSec and sets isLive: true for Twitch/YouTube live URLs and live video states', () => {
    const ringBuffer = new TabStreamRingBuffer(10);

    const twitchLive = resolvePopOutPayload({
      tabId: 1,
      pageUrl: 'https://www.twitch.tv/shroud',
      pageTitle: 'shroud — Ranked',
      startTimeSec: 512.4,
      ringBuffer,
    });
    assert.ok(twitchLive);
    assert.equal(twitchLive!.resolveWithYtdlp, true);
    assert.equal(twitchLive!.payload.isLive, true);
    assert.equal(twitchLive!.payload.startTimeSec, undefined);

    const ytLiveRoute = resolvePopOutPayload({
      tabId: 2,
      pageUrl: 'https://www.youtube.com/@LofiGirl/live',
      pageTitle: 'lofi hip hop radio',
      startTimeSec: 1200,
      ringBuffer,
    });
    assert.ok(ytLiveRoute);
    assert.equal(ytLiveRoute!.resolveWithYtdlp, true);
    assert.equal(ytLiveRoute!.payload.isLive, true);
    assert.equal(ytLiveRoute!.payload.startTimeSec, undefined);

    // Watch URL flagged live by DOM badge / duration=Infinity
    const ytWatchLive = resolvePopOutPayload({
      tabId: 3,
      pageUrl: 'https://www.youtube.com/watch?v=jfKfPfyJRdk',
      pageTitle: 'Live Radio',
      startTimeSec: 890,
      isLive: true,
      ringBuffer,
    });
    assert.ok(ytWatchLive);
    assert.equal(ytWatchLive!.payload.isLive, true);
    assert.equal(ytWatchLive!.payload.startTimeSec, undefined);

    // Twitch VOD keeps startTimeSec and does not mark isLive
    const twitchVod = resolvePopOutPayload({
      tabId: 4,
      pageUrl: 'https://www.twitch.tv/videos/123456',
      pageTitle: 'VOD Replay',
      startTimeSec: 345,
      ringBuffer,
    });
    assert.ok(twitchVod);
    assert.equal(twitchVod!.payload.isLive, undefined);
    assert.equal(twitchVod!.payload.startTimeSec, 345);
  });

  it('detects live video elements via Infinity duration, YouTube live badge, or Twitch URL and extracts Twitch titles', () => {
    assert.equal(isLiveVideoElement({ duration: Infinity }, 'https://example.com/stream'), true);
    assert.equal(isLiveVideoElement({ duration: 120 }, 'https://www.twitch.tv/shroud'), true);
    assert.equal(isLiveVideoElement({ duration: 120 }, 'https://www.twitch.tv/videos/9876'), false);

    const activeBadgeDoc = {
      querySelectorAll: () => [
        {
          disabled: false,
          hasAttribute: () => false,
          classList: { contains: (cls: string) => cls === 'ytp-live-badge-is-live' },
          style: { display: 'inline-block' },
          getBoundingClientRect: () => ({ width: 44, height: 20 }),
        },
      ],
    };
    assert.equal(isYouTubeLiveBadgeActive(activeBadgeDoc), true);
    assert.equal(
      isLiveVideoElement({ duration: 600 }, 'https://www.youtube.com/watch?v=live123', activeBadgeDoc),
      true,
    );

    const disabledBadgeDoc = {
      querySelectorAll: () => [
        {
          disabled: true,
          hasAttribute: (attr: string) => attr === 'disabled',
          style: { display: 'none' },
          getBoundingClientRect: () => ({ width: 0, height: 0 }),
        },
      ],
    };
    assert.equal(isYouTubeLiveBadgeActive(disabledBadgeDoc), false);
    assert.equal(
      isLiveVideoElement({ duration: 600 }, 'https://www.youtube.com/watch?v=vod123', disabledBadgeDoc),
      false,
    );

    const twitchTitleDoc = {
      title: 'shroud - Twitch',
      querySelector: (selector: string) => {
        if (selector === '[data-a-target="stream-title"]') {
          return { textContent: 'Valorant Ranked Grind' };
        }
        if (selector === 'h1.tw-title, [data-a-target="stream-host-name"]') {
          return { textContent: 'shroud' };
        }
        return null;
      },
    };
    assert.equal(extractBestPageTitle(twitchTitleDoc, 'www.twitch.tv'), 'shroud — Valorant Ranked Grind');

    const twitchFallbackDoc = {
      title: 'tarik - Twitch',
      querySelector: () => null,
    };
    assert.equal(extractBestPageTitle(twitchFallbackDoc, 'www.twitch.tv'), 'tarik');
  });
});

function createMockChromeApi(options?: {
  tabUrl?: string;
  tabTitle?: string;
  videoStateDelayMs?: number;
  stremioDelayMs?: number;
  queryDelayMs?: number;
}) {
  const sentToTab: Array<{ tabId: number; message: unknown }> = [];
  const activeTab = {
    id: 42,
    url: options?.tabUrl ?? 'https://stream.example.com/watch/1',
    title: options?.tabTitle ?? 'Stream Page',
  } as chrome.tabs.Tab;

  const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

  const noopEvent = () => ({
    addListener: () => {},
  });

  const chromeApi: ChromeApiSubset = {
    runtime: {
      onMessage: noopEvent() as unknown as ChromeApiSubset['runtime']['onMessage'],
      onStartup: noopEvent() as unknown as ChromeApiSubset['runtime']['onStartup'],
      onInstalled: noopEvent() as unknown as ChromeApiSubset['runtime']['onInstalled'],
      getURL: (path: string) => `chrome-extension://test-id/${path}`,
    },
    tabs: {
      query: (async () => {
        if (options?.queryDelayMs) await sleep(options.queryDelayMs);
        return [activeTab];
      }) as unknown as ChromeApiSubset['tabs']['query'],
      get: (async () => activeTab) as unknown as ChromeApiSubset['tabs']['get'],
      sendMessage: (async (tabId: number, message: unknown) => {
        sentToTab.push({ tabId, message });
        const typed = message as { type?: string };
        if (typed.type === 'floatplay:getVideoState') {
          if (options?.videoStateDelayMs) await sleep(options.videoStateDelayMs);
          return {
            hasVideo: true,
            currentTime: 88.5,
            duration: 600,
            paused: false,
            src: 'https://cdn.example.com/video.mp4',
            title: 'Stream Page',
            subtitles: [],
          };
        }
        if (typed.type === 'floatplay:collectStremioMedia') {
          if (options?.stremioDelayMs) await sleep(options.stremioDelayMs);
          return null;
        }
        return { ok: true };
      }) as unknown as ChromeApiSubset['tabs']['sendMessage'],
      create: (async () => ({ id: 99 })) as unknown as ChromeApiSubset['tabs']['create'],
      remove: (async () => {}) as unknown as ChromeApiSubset['tabs']['remove'],
      onRemoved: noopEvent() as unknown as ChromeApiSubset['tabs']['onRemoved'],
      onUpdated: noopEvent() as unknown as ChromeApiSubset['tabs']['onUpdated'],
    },
    webRequest: {
      onBeforeSendHeaders: noopEvent() as unknown as ChromeApiSubset['webRequest']['onBeforeSendHeaders'],
      onHeadersReceived: noopEvent() as unknown as ChromeApiSubset['webRequest']['onHeadersReceived'],
      onCompleted: noopEvent() as unknown as ChromeApiSubset['webRequest']['onCompleted'],
      onErrorOccurred: noopEvent() as unknown as ChromeApiSubset['webRequest']['onErrorOccurred'],
    },
  };

  return { chromeApi, sentToTab };
}

function createMockBackgroundRpc(options?: {
  available?: boolean;
  probeDelayMs?: number;
  stateDelayMs?: number;
}) {
  let connected = false;
  let probeCalls = 0;
  let connectCalls = 0;
  let available = options?.available ?? true;
  const opened: Array<{ payload: OpenMediaPayload; resolveWithYtdlp?: boolean }> = [];
  const listeners = new Map<string, Set<(ev: never) => void>>();
  const pbState: PlaybackState = {
    ...createInitialPlaybackState(),
    idle: false,
    timePosSec: 15,
  };

  const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

  const rpcClient: BackgroundRpcClient = {
    isConnected: () => connected,
    isAvailable: async () => {
      probeCalls += 1;
      if (options?.probeDelayMs) await sleep(options.probeDelayMs);
      return available;
    },
    connect: async () => {
      connectCalls += 1;
      connected = true;
    },
    open: async (payload, openOpts) => {
      opened.push({ payload, resolveWithYtdlp: openOpts?.resolveWithYtdlp });
    },
    getState: async () => {
      if (options?.stateDelayMs) await sleep(options.stateDelayMs);
      return pbState;
    },
    getCachedState: () => (connected ? pbState : null),
    setModifiers: async () => {},
    resetModifiers: async () => {},
    setWindowMode: async () => {},
    setOpacity: async () => {},
    togglePause: async () => {},
    seek: async () => {},
    close: async () => {},
    on: (event, cb) => {
      let set = listeners.get(event);
      if (!set) {
        set = new Set();
        listeners.set(event, set);
      }
      set.add(cb as (ev: never) => void);
      return () => set?.delete(cb as (ev: never) => void);
    },
  };

  return {
    rpcClient,
    opened,
    setAvailable: (next: boolean) => {
      available = next;
    },
    getCounts: () => ({ probeCalls, connectCalls, connected }),
    emitClosed: (lastTimePosSec: number, url?: string) => {
      const set = listeners.get('closed');
      if (!set) return;
      for (const cb of set) {
        (cb as (ev: { type: 'closed'; lastTimePosSec: number; url?: string }) => void)({
          type: 'closed',
          lastTimePosSec,
          url,
        });
      }
    },
  };
}

describe('@floatplay/browser-extension background warming & parallel RPC', () => {
  it('throttles warmRpcConnection() on unavailable desktop and preconnects cleanly once available', async () => {
    let clock = 10_000;
    const { chromeApi } = createMockChromeApi();
    const rpc = createMockBackgroundRpc({ available: false });

    const controller = createBackgroundController({
      chromeApi,
      rpcClient: rpc.rpcClient,
      warmCooldownMs: 4000,
      now: () => clock,
    });

    // Repeated warm calls within cooldown window only probe once.
    const results = await Promise.all([
      controller.warmRpcConnection(),
      controller.warmRpcConnection(),
      controller.warmRpcConnection(),
    ]);
    assert.deepEqual(results, [false, false, false]);
    assert.equal(rpc.getCounts().probeCalls, 1);
    assert.equal(rpc.getCounts().connectCalls, 0);

    clock += 1000;
    assert.equal(await controller.warmRpcConnection(), false);
    assert.equal(rpc.getCounts().probeCalls, 1, 'should respect 4000ms cooldown');

    // Once desktop starts and cooldown expires, warmRpcConnection pre-connects.
    rpc.setAvailable(true);
    clock += 4000;
    assert.equal(await controller.warmRpcConnection(), true);
    assert.equal(rpc.getCounts().connected, true);
    assert.equal(rpc.getCounts().connectCalls, 1);

    // Subsequent warm calls and pop-out incur 0 extra probes/handshakes.
    assert.equal(await controller.warmRpcConnection(), true);
    assert.equal(rpc.getCounts().probeCalls, 2);

    const popOutRes = await controller.handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: 'https://stream.example.com/watch/1',
        videoSrc: 'https://cdn.example.com/movie.m3u8',
        startTimeSec: 12,
      },
      { id: 42, url: 'https://stream.example.com/watch/1', title: 'Movie' } as chrome.tabs.Tab,
    );
    assert.equal(popOutRes.ok, true);
    assert.equal(rpc.opened.length, 1);
    assert.equal(rpc.getCounts().connectCalls, 1);
  });

  it('parallelizes handleGetTabInfo() and handlePopOut() and syncs closed timestamp back to tab', async () => {
    const { chromeApi, sentToTab } = createMockChromeApi({
      queryDelayMs: 45,
      videoStateDelayMs: 45,
      stremioDelayMs: 45,
    });
    const rpc = createMockBackgroundRpc({
      available: true,
      probeDelayMs: 45,
      stateDelayMs: 45,
    });

    const controller = createBackgroundController({
      chromeApi,
      rpcClient: rpc.rpcClient,
    });

    const tInfoStart = performance.now();
    const info = await controller.handleGetTabInfo();
    const infoElapsedMs = performance.now() - tInfoStart;

    assert.equal(info.ok, true);
    assert.equal(info.available, true);
    assert.equal(info.connected, true);
    assert.equal(info.drmStreamingSite, false);
    assert.equal(info.videoState?.currentTime, 88.5);
    // Sequential would be 45+45 + 45+45 = 180ms; parallel should finish ~90-120ms.
    assert.ok(infoElapsedMs < 155, `expected parallel handleGetTabInfo < 155ms, got ${infoElapsedMs.toFixed(1)}ms`);

    const tPopStart = performance.now();
    const popRes = await controller.handlePopOut({
      type: 'floatplay:popOut',
    });
    const popElapsedMs = performance.now() - tPopStart;

    assert.equal(popRes.ok, true);
    assert.equal(rpc.opened[0]?.payload.url, 'https://cdn.example.com/video.mp4');
    assert.equal(rpc.opened[0]?.payload.startTimeSec, 88.5);
    assert.ok(
      sentToTab.some(
        (call) =>
          call.tabId === 42 &&
          (call.message as { type?: string }).type === 'floatplay:pauseVideo',
      ),
    );
    // Sequential queryTab + videoState + stremioMedia would be ~135ms+; parallel runs in ~90ms.
    assert.ok(popElapsedMs < 130, `expected parallel handlePopOut < 130ms, got ${popElapsedMs.toFixed(1)}ms`);

    rpc.emitClosed(241.75, 'https://cdn.example.com/video.mp4');
    const syncCall = sentToTab.find(
      (call) => (call.message as { type?: string }).type === 'floatplay:syncTime',
    );
    assert.ok(syncCall);
    assert.equal((syncCall.message as { timePosSec: number }).timePosSec, 241.75);
  });

  it('disables and restores native browser Picture-in-Picture on video elements', () => {
    const attrs = new Map<string, string>();
    const video = {
      disablePictureInPicture: false,
      hasAttribute: (name: string) => attrs.has(name),
      setAttribute: (name: string, value: string) => {
        attrs.set(name, value);
      },
      removeAttribute: (name: string) => {
        attrs.delete(name);
      },
    };
    disableNativePictureInPicture(video);
    assert.equal(video.disablePictureInPicture, true);
    assert.equal(attrs.get('disablepictureinpicture'), '');

    restoreNativePictureInPicture(video);
    assert.equal(video.disablePictureInPicture, false);
    assert.equal(attrs.has('disablepictureinpicture'), false);
  });

  it('exposes drmStreamingSite: true in handleGetTabInfo() for DRM streaming tabs', async () => {
    const { chromeApi } = createMockChromeApi({
      tabUrl: 'https://www.disneyplus.com/video/12345',
      tabTitle: 'Disney+ Movie',
    });
    const rpc = createMockBackgroundRpc({ available: true });
    const controller = createBackgroundController({
      chromeApi,
      rpcClient: rpc.rpcClient,
    });

    const info = await controller.handleGetTabInfo();
    assert.equal(info.drmStreamingSite, true);
    assert.equal(info.ytdlpPreferred, false);
  });

  it('identifies prefetchable YouTube video URLs and skips feeds/search', () => {
    assert.equal(extractYouTubeVideoId('https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42s'), 'dQw4w9WgXcQ');
    assert.equal(extractYouTubeVideoId('https://www.youtube.com/shorts/abcDEF12345'), 'abcDEF12345');
    assert.equal(extractYouTubeVideoId('https://youtu.be/dQw4w9WgXcQ?si=xyz'), 'dQw4w9WgXcQ');
    assert.equal(extractYouTubeVideoId('https://m.youtube.com/live/liveStream99'), 'liveStream99');
    assert.equal(isPrefetchableYouTubeUrl('https://www.youtube.com/'), false);
    assert.equal(isPrefetchableYouTubeUrl('https://www.youtube.com/results?search_query=test'), false);
    assert.equal(isPrefetchableYouTubeUrl('https://vimeo.com/76979871'), false);
  });

  it('proactively prefetches YouTube URLs on tab update/prewarm with deduplication and avoids double-probe on pop-out', async () => {
    const prefetched: string[] = [];
    let isAvailableCalls = 0;
    let fakeNow = 10_000;

    let onUpdatedListener:
      | ((tabId: number, changeInfo: chrome.tabs.TabChangeInfo, tab: chrome.tabs.Tab) => void)
      | undefined;
    let onMessageListener:
      | ((
          msg: unknown,
          sender: chrome.runtime.MessageSender,
          sendResponse: (res?: unknown) => void,
        ) => boolean)
      | undefined;

    const base = createMockChromeApi({
      tabUrl: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
      tabTitle: 'Never Gonna Give You Up',
    });
    const chromeApi: ChromeApiSubset = {
      ...base.chromeApi,
      runtime: {
        ...base.chromeApi.runtime,
        onMessage: {
          addListener: (fn: typeof onMessageListener) => {
            onMessageListener = fn;
          },
        } as unknown as ChromeApiSubset['runtime']['onMessage'],
      },
      tabs: {
        ...base.chromeApi.tabs,
        onUpdated: {
          addListener: (fn: typeof onUpdatedListener) => {
            onUpdatedListener = fn;
          },
        } as unknown as ChromeApiSubset['tabs']['onUpdated'],
      },
    };

    const rpc = createMockBackgroundRpc({ available: true });
    const rpcClient: BackgroundRpcClient = {
      ...rpc.rpcClient,
      isAvailable: async (timeoutMs) => {
        isAvailableCalls += 1;
        return rpc.rpcClient.isAvailable(timeoutMs);
      },
      prefetch: async (url) => {
        prefetched.push(url);
        return { ok: true, cached: false, direct: false };
      },
    };

    const controller = createBackgroundController({
      chromeApi,
      rpcClient,
      prefetchCooldownMs: 60_000,
      now: () => fakeNow,
    });
    controller.registerListeners();

    // Tab navigation to YouTube watch triggers warm + prefetch
    onUpdatedListener?.(
      42,
      { url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ' },
      { id: 42, active: true, url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ' } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 20));
    assert.deepEqual(prefetched, ['https://www.youtube.com/watch?v=dQw4w9WgXcQ']);

    // Hover prewarm for same video ID within cooldown is deduplicated
    onMessageListener?.(
      { type: 'floatplay:prewarm', pageUrl: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=12s' },
      { tab: { id: 42 } as chrome.tabs.Tab },
      () => undefined,
    );
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(prefetched.length, 1);

    // Navigating to a Shorts video prefetches the new video ID
    onUpdatedListener?.(
      42,
      { url: 'https://www.youtube.com/shorts/shortVid123' },
      { id: 42, active: true, url: 'https://www.youtube.com/shorts/shortVid123' } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 20));
    assert.deepEqual(prefetched, [
      'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
      'https://www.youtube.com/shorts/shortVid123',
    ]);

    // When desktop is closed and content script triggers pop-out, background does NOT double-probe isAvailable()
    rpc.setAvailable(false);
    isAvailableCalls = 0;
    const popRes = await controller.handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
        pageTitle: 'Never Gonna Give You Up',
        startTimeSec: 12,
      },
      { id: 42, url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ' } as chrome.tabs.Tab,
    );
    assert.equal(popRes.ok, true);
    assert.equal(isAvailableCalls, 0);
  });

  it('supports extension Power ON/OFF toggle: gates sniffing/shortcuts/prefetch, updates badge, and broadcasts to tabs', async () => {
    const storageData: Record<string, unknown> = { extensionEnabled: false };
    const badgeUpdates: Array<{ text?: string; color?: unknown }> = [];
    const prefetched: string[] = [];

    let beforeSendListener:
      | ((details: chrome.webRequest.WebRequestHeadersDetails) => unknown)
      | undefined;
    let headersReceivedListener:
      | ((details: chrome.webRequest.WebResponseHeadersDetails) => unknown)
      | undefined;
    let onUpdatedListener:
      | ((tabId: number, changeInfo: chrome.tabs.TabChangeInfo, tab: chrome.tabs.Tab) => void)
      | undefined;
    let onActivatedListener: ((activeInfo: { tabId: number }) => void) | undefined;
    let onMessageListener:
      | ((
          msg: unknown,
          sender: chrome.runtime.MessageSender,
          sendResponse: (res?: unknown) => void,
        ) => boolean)
      | undefined;
    let onCommandListener: ((command: string) => void) | undefined;

    const base = createMockChromeApi({
      tabUrl: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
      tabTitle: 'Video',
    });

    const chromeApi: ChromeApiSubset = {
      ...base.chromeApi,
      runtime: {
        ...base.chromeApi.runtime,
        onMessage: {
          addListener: (fn: typeof onMessageListener) => {
            onMessageListener = fn;
          },
        } as unknown as ChromeApiSubset['runtime']['onMessage'],
      },
      tabs: {
        ...base.chromeApi.tabs,
        onUpdated: {
          addListener: (fn: typeof onUpdatedListener) => {
            onUpdatedListener = fn;
          },
        } as unknown as ChromeApiSubset['tabs']['onUpdated'],
        onActivated: {
          addListener: (fn: typeof onActivatedListener) => {
            onActivatedListener = fn;
          },
        } as unknown as ChromeApiSubset['tabs']['onActivated'],
      },
      webRequest: {
        ...base.chromeApi.webRequest,
        onBeforeSendHeaders: {
          addListener: (fn: typeof beforeSendListener) => {
            beforeSendListener = fn;
          },
        } as unknown as ChromeApiSubset['webRequest']['onBeforeSendHeaders'],
        onHeadersReceived: {
          addListener: (fn: typeof headersReceivedListener) => {
            headersReceivedListener = fn;
          },
        } as unknown as ChromeApiSubset['webRequest']['onHeadersReceived'],
      },
      commands: {
        onCommand: {
          addListener: (fn: typeof onCommandListener) => {
            onCommandListener = fn;
          },
        } as unknown as NonNullable<ChromeApiSubset['commands']>['onCommand'],
      },
      storage: {
        local: {
          get: (keys, cb) => {
            const list = Array.isArray(keys) ? keys : [keys];
            const result: Record<string, unknown> = {};
            for (const k of list) {
              result[k] = storageData[k];
            }
            cb?.(result);
            return Promise.resolve(result);
          },
          set: (items) => {
            Object.assign(storageData, items);
            return Promise.resolve();
          },
        },
        onChanged: {
          addListener: () => {},
        },
      },
      action: {
        setBadgeText: (details) => {
          badgeUpdates.push({ text: details.text });
        },
        setBadgeBackgroundColor: (details) => {
          badgeUpdates.push({ color: details.color });
        },
      },
    };

    const rpc = createMockBackgroundRpc({ available: true });
    const rpcClient: BackgroundRpcClient = {
      ...rpc.rpcClient,
      prefetch: async (url) => {
        prefetched.push(url);
        return { ok: true, cached: false, direct: false };
      },
    };

    const controller = createBackgroundController({
      chromeApi,
      rpcClient,
    });
    controller.registerListeners();

    // Hydrated as OFF from storage.local -> handleGetTabInfo reports extensionEnabled: false and skips prefetch
    const initialInfo = await controller.handleGetTabInfo();
    assert.equal(initialInfo.extensionEnabled, false);
    assert.equal(controller.isExtensionEnabled(), false);
    assert.ok(badgeUpdates.some((u) => u.text === 'OFF'));
    assert.equal(prefetched.length, 0);

    // While OFF: webRequest sniffing, prewarm, stremioState, tab events, and shortcut are all ignored
    beforeSendListener?.({
      requestId: 'req-1',
      tabId: 42,
      url: 'https://cdn.example.com/master.m3u8',
      type: 'xmlhttprequest',
      timeStamp: 1000,
      requestHeaders: [{ name: 'Referer', value: 'https://example.com/' }],
    } as chrome.webRequest.WebRequestHeadersDetails);
    headersReceivedListener?.({
      requestId: 'req-1',
      tabId: 42,
      url: 'https://cdn.example.com/master.m3u8',
      responseHeaders: [{ name: 'content-type', value: 'application/vnd.apple.mpegurl' }],
      timeStamp: 1005,
    } as chrome.webRequest.WebResponseHeadersDetails);
    assert.equal(controller.ringBuffer.getStreams(42).length, 0);

    onUpdatedListener?.(
      42,
      { url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ' },
      { id: 42, active: true, url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ' } as chrome.tabs.Tab,
    );
    onActivatedListener?.({ tabId: 42 });
    let prewarmRes: unknown;
    onMessageListener?.(
      { type: 'floatplay:prewarm', pageUrl: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ' },
      { tab: { id: 42 } as chrome.tabs.Tab },
      (res) => {
        prewarmRes = res;
      },
    );
    assert.deepEqual(prewarmRes, { ok: false, disabled: true });

    let stremioRes: unknown;
    onMessageListener?.(
      {
        type: 'floatplay:stremioState',
        stremio: { isStremioWeb: true, route: 'player', subtitles: [] },
        payload: null,
      },
      { tab: { id: 42 } as chrome.tabs.Tab },
      (res) => {
        stremioRes = res;
      },
    );
    assert.deepEqual(stremioRes, { ok: false, disabled: true });
    assert.equal(controller.stremioCache.size, 0);

    onCommandListener?.('popout-floatplay');
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(prefetched.length, 0);
    assert.equal(rpc.opened.length, 0);

    // Toggle Power ON via runtime message -> persists, clears badge, broadcasts to tabs, and re-enables features
    const enablePromise = new Promise<unknown>((resolve) => {
      onMessageListener?.(
        { type: 'floatplay:setExtensionEnabled', enabled: true },
        {},
        resolve,
      );
    });
    const enableRes = await enablePromise;
    assert.deepEqual(enableRes, { ok: true, extensionEnabled: true });
    assert.equal(storageData.extensionEnabled, true);
    assert.equal(badgeUpdates.at(-1)?.text, '');
    assert.ok(
      base.sentToTab.some(
        (call) =>
          call.tabId === 42 &&
          (call.message as { type?: string; enabled?: boolean }).type ===
            'floatplay:setExtensionEnabled' &&
          (call.message as { enabled?: boolean }).enabled === true,
      ),
    );

    // Now webRequest sniffing works again
    beforeSendListener?.({
      requestId: 'req-2',
      tabId: 42,
      url: 'https://cdn.example.com/master.m3u8',
      type: 'xmlhttprequest',
      timeStamp: 2000,
      requestHeaders: [{ name: 'Referer', value: 'https://example.com/' }],
    } as chrome.webRequest.WebRequestHeadersDetails);
    assert.equal(controller.ringBuffer.getStreams(42).length, 1);

    // Toggle Power OFF via runtime message -> persists false, sets OFF badge, broadcasts enabled: false to tabs
    const disablePromise = new Promise<unknown>((resolve) => {
      onMessageListener?.(
        { type: 'floatplay:setExtensionEnabled', enabled: false },
        {},
        resolve,
      );
    });
    const disableRes = await disablePromise;
    assert.deepEqual(disableRes, { ok: true, extensionEnabled: false });
    assert.equal(storageData.extensionEnabled, false);
    assert.ok(badgeUpdates.some((u) => u.text === 'OFF'));
    assert.ok(
      base.sentToTab.some(
        (call) =>
          call.tabId === 42 &&
          (call.message as { type?: string; enabled?: boolean }).type ===
            'floatplay:setExtensionEnabled' &&
          (call.message as { enabled?: boolean }).enabled === false,
      ),
    );
  });

  it('skips floatplay:syncTime on closed event when activeSession is a live stream', async () => {
    const { chromeApi, sentToTab } = createMockChromeApi({
      tabUrl: 'https://www.twitch.tv/shroud',
      tabTitle: 'shroud — Live',
    });
    const rpc = createMockBackgroundRpc({ available: true });
    const controller = createBackgroundController({
      chromeApi,
      rpcClient: rpc.rpcClient,
    });

    const popRes = await controller.handlePopOut({
      type: 'floatplay:popOut',
    });
    assert.equal(popRes.ok, true);
    assert.equal(rpc.opened.length, 1);
    assert.equal(rpc.opened[0]?.payload.url, 'https://www.twitch.tv/shroud');
    assert.equal(rpc.opened[0]?.payload.isLive, true);
    assert.equal(rpc.opened[0]?.payload.startTimeSec, undefined);

    rpc.emitClosed(412.5, 'https://www.twitch.tv/shroud');
    assert.equal(
      sentToTab.some((call) => (call.message as { type?: string }).type === 'floatplay:syncTime'),
      false,
    );
  });

  it('videoDetector keeps native PiP disabled when ON, restores PiP and hides pill when OFF, and flags live videos', async () => {
    const attrs = new Map<string, string>();
    const mockVideo = {
      isConnected: true,
      paused: false,
      currentTime: 321,
      duration: Infinity,
      currentSrc: 'https://cdn.example.com/live.m3u8',
      disablePictureInPicture: false,
      hasAttribute: (name: string) => attrs.has(name),
      setAttribute: (name: string, value: string) => {
        attrs.set(name, value);
      },
      removeAttribute: (name: string) => {
        attrs.delete(name);
      },
      getAttribute: (name: string) => (name === 'src' ? null : attrs.get(name) ?? null),
      querySelectorAll: () => [],
      getBoundingClientRect: () => ({ top: 0, left: 0, right: 640, bottom: 360, width: 640, height: 360 }),
      pause: () => {
        mockVideo.paused = true;
      },
      ownerDocument: { URL: 'https://www.youtube.com/watch?v=liveStream1' },
    };

    class MockHTMLVideoElement {}
    Object.setPrototypeOf(mockVideo, MockHTMLVideoElement.prototype);
    class MockElement {}
    class MockMutationObserver {
      observe() {}
      disconnect() {}
    }

    const docListeners = new Map<string, Array<(ev: unknown) => void>>();
    const runtimeMessageListeners: Array<
      (msg: unknown, sender: unknown, sendResponse: (res?: unknown) => void) => boolean
    > = [];
    const sentRuntimeMessages: unknown[] = [];

    const pillHost = {
      style: { cssText: '', display: 'none', top: '0px', left: '0px' },
      parentElement: null as unknown,
      setAttribute: () => {},
      append: () => {},
      remove: () => {},
      attachShadow: () => ({ append: () => {} }),
    };

    const prevGlobals = {
      window: globalThis.window,
      document: globalThis.document,
      chrome: (globalThis as { chrome?: unknown }).chrome,
      HTMLVideoElement: (globalThis as { HTMLVideoElement?: unknown }).HTMLVideoElement,
      Element: (globalThis as { Element?: unknown }).Element,
      MutationObserver: (globalThis as { MutationObserver?: unknown }).MutationObserver,
    };

    try {
      (globalThis as Record<string, unknown>).HTMLVideoElement = MockHTMLVideoElement;
      (globalThis as Record<string, unknown>).Element = MockElement;
      (globalThis as Record<string, unknown>).MutationObserver = MockMutationObserver;
      (globalThis as Record<string, unknown>).window = {
        location: {
          hostname: 'www.youtube.com',
          href: 'https://www.youtube.com/watch?v=liveStream1',
        },
        innerWidth: 1280,
        innerHeight: 720,
        addEventListener: () => {},
        getComputedStyle: () => ({ display: 'block', visibility: 'visible', opacity: '1' }),
      };
      (globalThis as Record<string, unknown>).document = {
        hidden: false,
        title: 'Live Stream - YouTube',
        URL: 'https://www.youtube.com/watch?v=liveStream1',
        body: { appendChild: () => {} },
        documentElement: { appendChild: () => {} },
        createElement: (tag: string) => {
          if (tag === 'div') return pillHost;
          return {
            type: '',
            className: '',
            textContent: '',
            dataset: {},
            style: {},
            setAttribute: () => {},
            addEventListener: () => {},
            append: () => {},
            offsetWidth: 168,
          };
        },
        createElementNS: () => ({ setAttribute: () => {}, append: () => {} }),
        querySelector: () => null,
        querySelectorAll: (sel: string) => (sel === 'video' ? [mockVideo] : []),
        addEventListener: (name: string, fn: (ev: unknown) => void) => {
          const arr = docListeners.get(name) ?? [];
          arr.push(fn);
          docListeners.set(name, arr);
        },
      };
      (globalThis as Record<string, unknown>).chrome = {
        storage: {
          local: {
            get: (_key: string, cb?: (res: Record<string, unknown>) => void) => {
              cb?.({});
            },
          },
          onChanged: {
            addListener: () => {},
          },
        },
        runtime: {
          onMessage: {
            addListener: (
              fn: (msg: unknown, sender: unknown, sendResponse: (res?: unknown) => void) => boolean,
            ) => {
              runtimeMessageListeners.push(fn);
            },
          },
          sendMessage: (msg: unknown) => {
            sentRuntimeMessages.push(msg);
            return Promise.resolve({ ok: true });
          },
        },
      };

      await import(`../src/content/videoDetector.ts?test=${Date.now()}`);

      // Extension starts ON -> native PiP is disabled automatically
      assert.equal(mockVideo.disablePictureInPicture, true);
      assert.equal(attrs.get('disablepictureinpicture'), '');

      const onMessage = runtimeMessageListeners[0]!;
      assert.ok(onMessage);

      // getVideoState when ON detects duration===Infinity as live and resets currentTime to 0
      let videoStateRes: unknown;
      onMessage({ type: 'floatplay:getVideoState' }, {}, (res) => {
        videoStateRes = res;
      });
      assert.equal((videoStateRes as { isLive?: boolean }).isLive, true);
      assert.equal((videoStateRes as { currentTime?: number }).currentTime, 0);

      // Simulate visible pill then power OFF via floatplay:setExtensionEnabled(false)
      pillHost.style.display = 'block';
      let setEnabledRes: unknown;
      onMessage({ type: 'floatplay:setExtensionEnabled', enabled: false }, {}, (res) => {
        setEnabledRes = res;
      });
      assert.deepEqual(setEnabledRes, { ok: true, enabled: false });
      assert.equal(mockVideo.disablePictureInPicture, false);
      assert.equal(attrs.has('disablepictureinpicture'), false);
      assert.equal(pillHost.style.display, 'none');

      // While OFF: getVideoState and enterpictureinpicture are ignored
      let ignoredState: unknown = 'UNSET';
      const asyncFlag = onMessage({ type: 'floatplay:getVideoState' }, {}, (res) => {
        ignoredState = res;
      });
      assert.equal(asyncFlag, false);
      assert.equal(ignoredState, 'UNSET');

      const pipCountBefore = sentRuntimeMessages.length;
      for (const fn of docListeners.get('enterpictureinpicture') ?? []) {
        fn({ target: mockVideo });
      }
      assert.equal(sentRuntimeMessages.length, pipCountBefore);

      // Power back ON -> native PiP disabled again, enterpictureinpicture redirects with isLive: true and no startTimeSec
      onMessage({ type: 'floatplay:setExtensionEnabled', enabled: true }, {}, () => {});
      assert.equal(mockVideo.disablePictureInPicture, true);
      for (const fn of docListeners.get('enterpictureinpicture') ?? []) {
        fn({ target: mockVideo });
      }
      const popMsg = sentRuntimeMessages.find(
        (m) => (m as { type?: string }).type === 'floatplay:popOut',
      ) as { isLive?: boolean; startTimeSec?: number } | undefined;
      assert.ok(popMsg);
      assert.equal(popMsg!.isLive, true);
      assert.equal(popMsg!.startTimeSec, undefined);
      // Clear the overlay so the 2.5s heartbeat timer does not fire after globals are restored.
      onMessage({ type: 'floatplay:pipOverlay', active: false }, {}, () => {});
    } finally {
      (globalThis as Record<string, unknown>).window = prevGlobals.window;
      (globalThis as Record<string, unknown>).document = prevGlobals.document;
      (globalThis as Record<string, unknown>).chrome = prevGlobals.chrome;
      (globalThis as Record<string, unknown>).HTMLVideoElement = prevGlobals.HTMLVideoElement;
      (globalThis as Record<string, unknown>).Element = prevGlobals.Element;
      (globalThis as Record<string, unknown>).MutationObserver = prevGlobals.MutationObserver;
    }
  });

  it('transformManifestForFirefox preserves AMO gecko ID, data_collection_permissions, and MV3 module scripts', () => {
    const publicManifestPath = fileURLToPath(
      new URL('../public/manifest.json', import.meta.url),
    );
    const packageJsonPath = fileURLToPath(new URL('../package.json', import.meta.url));
    const publicManifest = JSON.parse(fs.readFileSync(publicManifestPath, 'utf8')) as Record<
      string,
      unknown
    >;
    const packageJson = JSON.parse(fs.readFileSync(packageJsonPath, 'utf8')) as {
      version: string;
    };

    const transformed = transformManifestForFirefox(publicManifest);
    const settings = transformed.browser_specific_settings as {
      gecko: {
        id: string;
        strict_min_version: string;
        data_collection_permissions: { required: string[] };
      };
      gecko_android: { strict_min_version: string };
    };
    const bg = transformed.background as Record<string, unknown>;

    assert.equal(settings.gecko.id, FIREFOX_AMO_GECKO_ID);
    assert.equal(settings.gecko.id, 'floatplay@floatplay.app');
    assert.equal(settings.gecko.strict_min_version, FIREFOX_MIN_VERSION);
    assert.deepEqual(settings.gecko.data_collection_permissions.required, ['none']);
    assert.equal(settings.gecko_android.strict_min_version, FIREFOX_MIN_VERSION);
    assert.deepEqual(bg, { scripts: ['background.js'], type: 'module' });
    assert.equal('service_worker' in bg, false);
    assert.equal(transformed.version, packageJson.version);
    assert.ok(
      Array.isArray(publicManifest.permissions) &&
        publicManifest.permissions.includes('contextMenus'),
      'Chrome manifest.json must include contextMenus permission',
    );
    assert.ok(
      Array.isArray(transformed.permissions) &&
        (transformed.permissions as unknown[]).includes('contextMenus'),
      'Firefox manifest must preserve contextMenus permission',
    );
    assert.ok(
      Array.isArray(publicManifest.permissions) &&
        publicManifest.permissions.includes('nativeMessaging'),
      'Chrome manifest.json must include nativeMessaging permission',
    );
    assert.ok(
      Array.isArray(transformed.permissions) &&
        (transformed.permissions as unknown[]).includes('nativeMessaging'),
      'Firefox manifest must preserve nativeMessaging permission',
    );

    const defaulted = transformManifestForFirefox({ manifest_version: 3, name: 'Test' });
    const defaultedSettings = defaulted.browser_specific_settings as typeof settings;
    assert.equal(defaultedSettings.gecko.id, 'floatplay@floatplay.app');
    assert.equal(defaultedSettings.gecko.strict_min_version, '142.0');
    assert.deepEqual(defaultedSettings.gecko.data_collection_permissions.required, ['none']);
    assert.equal(defaultedSettings.gecko_android.strict_min_version, '142.0');
  });
});

describe('@floatplay/browser-extension Stremio Web right-click pop-out', () => {
  it('registers universal Pop out contextMenus item, handles Stremio and non-Stremio tabs, and ignores unrelated IDs', async () => {
    const createdMenus: chrome.contextMenus.CreateProperties[] = [];
    let removeAllCalls = 0;
    let onClickedListener:
      | ((info: chrome.contextMenus.OnClickData, tab?: chrome.tabs.Tab) => void)
      | undefined;
    const sentMessages: Array<{ tabId: number; message: unknown }> = [];

    const base = createMockChromeApi({
      tabUrl: 'https://web.stremio.com/#/player/abc',
      tabTitle: 'Stremio Web',
    });

    const chromeApi: ChromeApiSubset = {
      ...base.chromeApi,
      tabs: {
        ...base.chromeApi.tabs,
        sendMessage: (async (tabId: number, message: unknown) => {
          sentMessages.push({ tabId, message });
          const typed = message as { type?: string };
          if (typed.type === 'floatplay:captureContextVideo' && tabId === 42) {
            return {
              ok: true,
              videoSrc: 'https://cdn.debrid.example/movie.mkv',
              currentTimeSec: 274.5,
              durationSec: 5400,
              isLive: false,
              pageTitle: 'Example Movie (2024)',
            };
          }
          return base.chromeApi.tabs.sendMessage(tabId, message);
        }) as unknown as ChromeApiSubset['tabs']['sendMessage'],
      },
      contextMenus: {
        removeAll: (cb?: () => void) => {
          removeAllCalls += 1;
          createdMenus.length = 0;
          cb?.();
        },
        create: (props, cb) => {
          createdMenus.push(props);
          cb?.();
          return props.id ?? 'mock-id';
        },
        onClicked: {
          addListener: (fn: typeof onClickedListener) => {
            onClickedListener = fn;
          },
        } as unknown as NonNullable<ChromeApiSubset['contextMenus']>['onClicked'],
      },
    };

    const rpc = createMockBackgroundRpc({ available: true });
    const controller = createBackgroundController({
      chromeApi,
      rpcClient: rpc.rpcClient,
    });
    controller.registerListeners();

    assert.equal(removeAllCalls, 1);
    assert.equal(createdMenus.length, 2);
    const menu = createdMenus[0]!;
    assert.equal(menu.id, STREMIO_CONTEXT_MENU_ID);
    assert.equal(menu.id, POPOUT_CONTEXT_MENU_ID);
    assert.equal(menu.id, 'floatplay-stremio-popout');
    assert.equal(menu.title, STREMIO_CONTEXT_MENU_TITLE);
    assert.equal(menu.title, POPOUT_CONTEXT_MENU_TITLE);
    assert.equal(menu.title, 'Pop out to FloatPlay');
    assert.deepEqual(menu.contexts, ['video', 'page', 'link']);
    assert.deepEqual(menu.documentUrlPatterns, [...POPOUT_CONTEXT_MENU_DOCUMENT_URL_PATTERNS]);
    assert.deepEqual(menu.documentUrlPatterns, ['http://*/*', 'https://*/*']);

    const queueMenu = createdMenus[1]!;
    assert.equal(queueMenu.id, QUEUE_CONTEXT_MENU_ID);
    assert.equal(queueMenu.id, 'floatplay-add-to-queue');
    assert.equal(queueMenu.title, QUEUE_CONTEXT_MENU_TITLE);
    assert.deepEqual(queueMenu.contexts, ['video', 'link', 'page']);
    assert.deepEqual(queueMenu.documentUrlPatterns, [...QUEUE_CONTEXT_MENU_DOCUMENT_URL_PATTERNS]);

    // Seed Stremio metadata and sniffed playback headers for tab 42
    controller.stremioCache.set(42, {
      stremio: {
        isStremioWeb: true,
        route: 'player',
        imdbId: 'tt0133093',
        title: 'The Matrix',
        subtitles: [
          { url: 'https://subs.strem.io/en.vtt', lang: 'eng', label: 'English', source: 'stremio' },
        ],
      },
      payload: {
        url: 'https://cdn.debrid.example/movie.mkv',
        title: 'The Matrix',
        imdbId: 'tt0133093',
        sourceOrigin: 'stremio-web',
      },
      updatedAt: Date.now(),
    });
    controller.ringBuffer.record(
      42,
      classifyStreamUrl('https://cdn.debrid.example/movie.mkv')!,
      { Authorization: 'Bearer token-123', Referer: 'https://web.stremio.com/' },
      1000,
    );

    // Unrelated menu IDs must be ignored completely.
    onClickedListener?.(
      {
        menuItemId: 'unrelated-menu-id',
        editable: false,
        pageUrl: 'https://web.stremio.com/#/player/abc',
      },
      {
        id: 42,
        url: 'https://web.stremio.com/#/player/abc',
        title: 'Stremio Web',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(sentMessages.length, 0);
    assert.equal(rpc.opened.length, 0);

    // Non-Stremio HTTP(S) tabs (e.g., YouTube) now also work with the universal "Pop out to FloatPlay" menu.
    onClickedListener?.(
      {
        menuItemId: POPOUT_CONTEXT_MENU_ID,
        editable: false,
        pageUrl: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
      },
      {
        id: 77,
        url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
        title: 'Never Gonna Give You Up - YouTube',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(rpc.opened.length, 1);
    assert.equal(rpc.opened[0]?.payload.url, 'https://www.youtube.com/watch?v=dQw4w9WgXcQ');
    assert.equal(rpc.opened[0]?.payload.title, 'Never Gonna Give You Up');
    assert.equal(rpc.opened[0]?.resolveWithYtdlp, true);
    rpc.opened.length = 0;

    // Valid Stremio Web click captures video, merges Stremio metadata + sniffed headers, and opens FloatPlay
    onClickedListener?.(
      {
        menuItemId: 'floatplay-stremio-popout',
        editable: false,
        pageUrl: 'https://web.stremio.com/#/player/abc',
      },
      {
        id: 42,
        url: 'https://web.stremio.com/#/player/abc',
        title: 'Stremio Web',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 25));

    assert.ok(
      sentMessages.some(
        (m) =>
          m.tabId === 42 &&
          (m.message as { type?: string }).type === 'floatplay:captureContextVideo',
      ),
    );
    assert.equal(rpc.opened.length, 1);
    const opened = rpc.opened[0]!;
    assert.equal(opened.resolveWithYtdlp, false);
    assert.equal(opened.payload.url, 'https://cdn.debrid.example/movie.mkv');
    assert.equal(opened.payload.startTimeSec, 274.5);
    assert.equal(opened.payload.imdbId, 'tt0133093');
    assert.equal(opened.payload.title, 'The Matrix');
    assert.equal(opened.payload.sourceOrigin, 'stremio-web');
    assert.deepEqual(opened.payload.headers, {
      Authorization: 'Bearer token-123',
      Referer: 'https://web.stremio.com/',
    });
    assert.equal(opened.payload.subtitles?.length, 1);
  });

  it('contextMenus.onClicked falls back to stremioCache and sniffed ringBuffer headers if capture throws', async () => {
    let onClickedListener:
      | ((info: chrome.contextMenus.OnClickData, tab?: chrome.tabs.Tab) => void)
      | undefined;

    const base = createMockChromeApi({
      tabUrl: 'https://app.stremio.com/#/player/series',
      tabTitle: 'Stremio App',
    });

    const chromeApi: ChromeApiSubset = {
      ...base.chromeApi,
      tabs: {
        ...base.chromeApi.tabs,
        sendMessage: (async (_tabId: number, message: unknown) => {
          const typed = message as { type?: string };
          if (typed.type === 'floatplay:captureContextVideo') {
            throw new Error('Could not establish connection. Receiving end does not exist.');
          }
          return null;
        }) as unknown as ChromeApiSubset['tabs']['sendMessage'],
      },
      contextMenus: {
        removeAll: (cb?: () => void) => cb?.(),
        create: () => 'floatplay-stremio-popout',
        onClicked: {
          addListener: (fn: typeof onClickedListener) => {
            onClickedListener = fn;
          },
        } as unknown as NonNullable<ChromeApiSubset['contextMenus']>['onClicked'],
      },
    };

    const rpc = createMockBackgroundRpc({ available: true });
    const controller = createBackgroundController({
      chromeApi,
      rpcClient: rpc.rpcClient,
    });
    controller.registerListeners();

    controller.stremioCache.set(55, {
      stremio: {
        isStremioWeb: true,
        route: 'player',
        imdbId: 'tt0944947',
        season: 2,
        episode: 9,
        title: 'Game of Thrones S02E09',
        subtitles: [],
      },
      payload: {
        url: 'http://127.0.0.1:11470/abcdef1234567890/0',
        title: 'Game of Thrones S02E09',
        imdbId: 'tt0944947',
        season: 2,
        episode: 9,
        startTimeSec: 615,
        sourceOrigin: 'stremio-web',
      },
      updatedAt: Date.now(),
    });
    controller.ringBuffer.record(
      55,
      classifyStreamUrl('http://127.0.0.1:11470/abcdef1234567890/0')!,
      { 'User-Agent': 'StremioTest/1.0' },
      2000,
    );

    onClickedListener?.(
      {
        menuItemId: 'floatplay-stremio-popout',
        editable: false,
        pageUrl: 'https://app.stremio.com/#/player/series',
      },
      {
        id: 55,
        url: 'https://app.stremio.com/#/player/series',
        title: 'Stremio App',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 25));

    assert.equal(rpc.opened.length, 1);
    assert.equal(rpc.opened[0]?.payload.url, 'http://127.0.0.1:11470/abcdef1234567890/0');
    assert.equal(rpc.opened[0]?.payload.startTimeSec, 615);
    assert.equal(rpc.opened[0]?.payload.imdbId, 'tt0944947');
    assert.equal(rpc.opened[0]?.payload.season, 2);
    assert.equal(rpc.opened[0]?.payload.episode, 9);
    assert.deepEqual(rpc.opened[0]?.payload.headers, { 'User-Agent': 'StremioTest/1.0' });
  });

  it('contextMenus.onClicked queries collectStremioMedia when stremioCache is empty even if captureContextVideo returns videoSrc', async () => {
    let onClickedListener:
      | ((info: chrome.contextMenus.OnClickData, tab?: chrome.tabs.Tab) => void)
      | undefined;
    const sentMessages: Array<{ tabId: number; message: unknown }> = [];

    const base = createMockChromeApi({
      tabUrl: 'https://web.stremio.com/#/player/series',
      tabTitle: 'Stremio Web',
    });

    const chromeApi: ChromeApiSubset = {
      ...base.chromeApi,
      tabs: {
        ...base.chromeApi.tabs,
        sendMessage: (async (tabId: number, message: unknown) => {
          sentMessages.push({ tabId, message });
          const typed = message as { type?: string; startTimeSec?: number };
          if (typed.type === 'floatplay:captureContextVideo') {
            return {
              ok: true,
              videoSrc: 'https://cdn.debrid.example/s03e05.mkv',
              currentTimeSec: 912.5,
              durationSec: 3200,
              isLive: false,
              pageTitle: 'Stremio Web',
            };
          }
          if (typed.type === 'floatplay:collectStremioMedia') {
            return {
              stremio: {
                isStremioWeb: true,
                route: 'player',
                imdbId: 'tt0944947',
                season: 3,
                episode: 5,
                title: 'The Rains of Castamere',
                subtitles: [
                  {
                    url: 'https://subs.strem.io/en-s03e05.vtt',
                    lang: 'eng',
                    label: 'English',
                    source: 'stremio',
                  },
                ],
              },
              payload: {
                url: 'https://cdn.debrid.example/s03e05.mkv',
                title: 'The Rains of Castamere',
                imdbId: 'tt0944947',
                season: 3,
                episode: 5,
                startTimeSec: typed.startTimeSec,
                sourceOrigin: 'stremio-web',
                subtitles: [
                  {
                    url: 'https://subs.strem.io/en-s03e05.vtt',
                    lang: 'eng',
                    label: 'English',
                    source: 'stremio',
                  },
                ],
              },
            };
          }
          return null;
        }) as unknown as ChromeApiSubset['tabs']['sendMessage'],
      },
      contextMenus: {
        removeAll: (cb?: () => void) => cb?.(),
        create: () => 'floatplay-stremio-popout',
        onClicked: {
          addListener: (fn: typeof onClickedListener) => {
            onClickedListener = fn;
          },
        } as unknown as NonNullable<ChromeApiSubset['contextMenus']>['onClicked'],
      },
    };

    const rpc = createMockBackgroundRpc({ available: true });
    const controller = createBackgroundController({
      chromeApi,
      rpcClient: rpc.rpcClient,
    });
    controller.registerListeners();

    assert.equal(controller.stremioCache.size, 0);

    onClickedListener?.(
      {
        menuItemId: 'floatplay-stremio-popout',
        editable: false,
        pageUrl: 'https://web.stremio.com/#/player/series',
      },
      {
        id: 66,
        url: 'https://web.stremio.com/#/player/series',
        title: 'Stremio Web',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 25));

    assert.ok(
      sentMessages.some(
        (m) =>
          m.tabId === 66 &&
          (m.message as { type?: string }).type === 'floatplay:captureContextVideo',
      ),
    );
    assert.ok(
      sentMessages.some(
        (m) =>
          m.tabId === 66 &&
          (m.message as { type?: string }).type === 'floatplay:collectStremioMedia',
      ),
    );
    assert.equal(rpc.opened.length, 1);
    const opened = rpc.opened[0]!;
    assert.equal(opened.resolveWithYtdlp, false);
    assert.equal(opened.payload.url, 'https://cdn.debrid.example/s03e05.mkv');
    assert.equal(opened.payload.startTimeSec, 912.5);
    assert.equal(opened.payload.imdbId, 'tt0944947');
    assert.equal(opened.payload.season, 3);
    assert.equal(opened.payload.episode, 5);
    assert.equal(opened.payload.title, 'The Rains of Castamere');
    assert.equal(opened.payload.sourceOrigin, 'stremio-web');
    assert.equal(opened.payload.subtitles?.length, 1);
  });

  it('stremioWebAdapter captures/pauses right-clicked video and renders Shadow DOM fallback menu when prevented', async () => {
    class MockHTMLVideoElement {
      tagName = 'VIDEO';
      isConnected = true;
      paused = false;
      currentTime = 142.25;
      duration = 2800;
      currentSrc = '';
      src = 'https://cdn.example.com/episode.mkv';
      disablePictureInPicture = false;
      ownerDocument: { URL: string };
      private readonly rect: {
        top: number;
        left: number;
        right: number;
        bottom: number;
        width: number;
        height: number;
      };
      constructor(
        url: string,
        rect = { top: 0, left: 0, right: 1280, bottom: 720, width: 1280, height: 720 },
      ) {
        this.ownerDocument = { URL: url };
        this.rect = rect;
      }
      getAttribute(name: string) {
        return name === 'src' ? this.src : null;
      }
      hasAttribute() {
        return false;
      }
      setAttribute() {}
      removeAttribute() {}
      querySelectorAll() {
        return [];
      }
      getBoundingClientRect() {
        return this.rect;
      }
      pause() {
        this.paused = true;
      }
    }
    class MockElement {
      tagName = 'DIV';
      closest() {
        return null;
      }
    }
    class MockMutationObserver {
      observe() {}
      disconnect() {}
    }

    const pageUrl = 'https://web.stremio.com/#/player/https%3A%2F%2Fcdn.example.com%2Fepisode.mkv/series/tt0944947/tt0944947%3A1%3A4';
    const smallPreviewVideo = new MockHTMLVideoElement(pageUrl, {
      top: 0,
      left: 0,
      right: 320,
      bottom: 180,
      width: 320,
      height: 180,
    });
    smallPreviewVideo.src = 'https://cdn.example.com/preview.mp4';
    smallPreviewVideo.paused = true;

    const mainVideo = new MockHTMLVideoElement(pageUrl);
    const overlayEl = new MockElement();
    let activeVideos: MockHTMLVideoElement[] = [smallPreviewVideo, mainVideo];

    interface MockNode {
      tagName: string;
      type?: string;
      role?: string;
      className?: string;
      textContent: string;
      dataset: Record<string, string>;
      style: Record<string, string>;
      offsetWidth: number;
      offsetHeight: number;
      parentElement: unknown;
      children: unknown[];
      attrs: Map<string, string>;
      listeners: Map<string, Array<(ev: unknown) => void>>;
      setAttribute: (k: string, v: string) => void;
      getAttribute: (k: string) => string | null;
      addEventListener: (name: string, fn: (ev: unknown) => void) => void;
      append: (...nodes: unknown[]) => void;
      appendChild: (node: unknown) => void;
      attachShadow?: (init: { mode: string }) => { append: (...nodes: unknown[]) => void; children: unknown[] };
    }

    const createdNodes: MockNode[] = [];
    const makeMockNode = (tagName: string): MockNode => {
      const node: MockNode = {
        tagName,
        textContent: '',
        dataset: {},
        style: { cssText: '', display: 'none', top: '0px', left: '0px' },
        offsetWidth: 208,
        offsetHeight: 40,
        parentElement: null,
        children: [],
        attrs: new Map(),
        listeners: new Map(),
        setAttribute(k, v) {
          this.attrs.set(k, v);
        },
        getAttribute(k) {
          return this.attrs.get(k) ?? null;
        },
        addEventListener(name, fn) {
          const list = this.listeners.get(name) ?? [];
          list.push(fn);
          this.listeners.set(name, list);
        },
        append(...items) {
          this.children.push(...items);
        },
        appendChild(child) {
          this.children.push(child);
          if (child && typeof child === 'object') {
            (child as MockNode).parentElement = this;
          }
        },
      };
      if (tagName === 'div') {
        node.attachShadow = () => {
          const shadowRoot = {
            children: [] as unknown[],
            append(...items: unknown[]) {
              shadowRoot.children.push(...items);
            },
          };
          return shadowRoot;
        };
      }
      createdNodes.push(node);
      return node;
    };

    const docListeners = new Map<string, Array<(ev: unknown) => void>>();
    const winListeners = new Map<string, Array<(ev: unknown) => void>>();
    const runtimeMessageListeners: Array<
      (msg: unknown, sender: unknown, sendResponse: (res?: unknown) => void) => boolean
    > = [];
    const sentRuntimeMessages: unknown[] = [];

    const prevGlobals = {
      window: globalThis.window,
      document: globalThis.document,
      chrome: (globalThis as { chrome?: unknown }).chrome,
      HTMLVideoElement: (globalThis as { HTMLVideoElement?: unknown }).HTMLVideoElement,
      Element: (globalThis as { Element?: unknown }).Element,
      MutationObserver: (globalThis as { MutationObserver?: unknown }).MutationObserver,
    };

    try {
      const mockWindow: Record<string, unknown> = {
        location: {
          hostname: 'web.stremio.com',
          href: pageUrl,
        },
        innerWidth: 1280,
        innerHeight: 720,
        addEventListener: (name: string, fn: (ev: unknown) => void) => {
          const arr = winListeners.get(name) ?? [];
          arr.push(fn);
          winListeners.set(name, arr);
        },
        getComputedStyle: () => ({ display: 'block', visibility: 'visible', opacity: '1' }),
      };

      const bodyNode = makeMockNode('body');
      (globalThis as Record<string, unknown>).HTMLVideoElement = MockHTMLVideoElement;
      (globalThis as Record<string, unknown>).Element = MockElement;
      (globalThis as Record<string, unknown>).MutationObserver = MockMutationObserver;
      (globalThis as Record<string, unknown>).window = mockWindow;
      (globalThis as Record<string, unknown>).document = {
        hidden: false,
        title: 'Game of Thrones S01E04 - Stremio',
        URL: pageUrl,
        body: bodyNode,
        documentElement: bodyNode,
        createElement: (tag: string) => makeMockNode(tag),
        createElementNS: (_ns: string, tag: string) => makeMockNode(tag),
        elementsFromPoint: (x: number, y: number) =>
          x === 500 && y === 400 ? [overlayEl, mainVideo] : [],
        querySelector: (sel: string) => (sel === 'video' ? activeVideos[0] ?? null : null),
        querySelectorAll: (sel: string) => (sel === 'video' ? activeVideos : []),
        addEventListener: (name: string, fn: (ev: unknown) => void) => {
          const arr = docListeners.get(name) ?? [];
          arr.push(fn);
          docListeners.set(name, arr);
        },
      };
      (globalThis as Record<string, unknown>).chrome = {
        storage: {
          local: {
            get: (_key: string, cb?: (res: Record<string, unknown>) => void) => cb?.({}),
          },
          onChanged: {
            addListener: () => {},
          },
        },
        runtime: {
          onMessage: {
            addListener: (
              fn: (msg: unknown, sender: unknown, sendResponse: (res?: unknown) => void) => boolean,
            ) => {
              runtimeMessageListeners.push(fn);
            },
          },
          sendMessage: (msg: unknown) => {
            sentRuntimeMessages.push(msg);
            return Promise.resolve({ ok: true });
          },
        },
      };

      const cacheBust = Date.now();
      await import(`../src/content/videoDetector.ts?stremioTest=${cacheBust}`);
      await import(`../src/content/stremioWebAdapter.ts?stremioTest=${cacheBust}`);

      assert.equal(mockWindow.__floatplayStremioAdapterInstalled, true);
      const videoDetectorOnMessage = runtimeMessageListeners[0]!;
      const stremioOnMessage = runtimeMessageListeners[1]!;
      assert.ok(videoDetectorOnMessage);
      assert.ok(stremioOnMessage);

      // videoDetector must yield floatplay:captureContextVideo to stremioWebAdapter on Stremio Web
      let detectorCaptureRes: unknown = 'UNSET';
      const detectorRet = videoDetectorOnMessage(
        { type: 'floatplay:captureContextVideo' },
        {},
        (res) => {
          detectorCaptureRes = res;
        },
      );
      assert.equal(detectorRet, false);
      assert.equal(detectorCaptureRes, 'UNSET');

      // Right-clicking overlay over mainVideo (native context menu NOT prevented) selects mainVideo via elementsFromPoint
      const contextHandlers = docListeners.get('contextmenu') ?? [];
      for (const fn of contextHandlers) {
        fn({
          target: overlayEl,
          clientX: 500,
          clientY: 400,
          defaultPrevented: false,
        });
      }

      const menuHost = createdNodes.find(
        (n) => n.getAttribute('data-floatplay-context-menu-host') === 'true',
      )!;
      assert.ok(menuHost);
      assert.equal(menuHost.style.display, 'none', 'Shadow DOM menu must not open when native menu is allowed');

      // floatplay:captureContextVideo captures mainVideo, pauses it, and responds
      let captureRes: Record<string, unknown> | undefined;
      stremioOnMessage({ type: 'floatplay:captureContextVideo' }, {}, (res) => {
        captureRes = res as Record<string, unknown>;
      });
      assert.ok(captureRes);
      assert.equal(captureRes!.ok, true);
      assert.equal(captureRes!.videoSrc, 'https://cdn.example.com/episode.mkv');
      assert.equal(captureRes!.currentTimeSec, 142.25);
      assert.equal(captureRes!.durationSec, 2800);
      assert.equal(captureRes!.isLive, false);
      assert.equal(captureRes!.pageTitle, 'Game of Thrones S01E04');
      assert.equal(mainVideo.paused, true);

      // videoDetector.syncTime coordinates cleanly with the popped mainVideo
      let syncRes: unknown;
      videoDetectorOnMessage({ type: 'floatplay:syncTime', timePosSec: 512 }, {}, (res) => {
        syncRes = res;
      });
      assert.deepEqual(syncRes, { ok: true, synced: true });
      assert.equal(mainVideo.currentTime, 512);

      // Resume video and simulate Stremio calling event.preventDefault() on #/player/...
      mainVideo.paused = false;
      for (const fn of contextHandlers) {
        fn({
          target: overlayEl,
          clientX: 320,
          clientY: 240,
          defaultPrevented: true,
        });
      }
      assert.equal(menuHost.style.display, 'block');
      assert.equal(menuHost.style.left, '320px');
      assert.equal(menuHost.style.top, '240px');
      assert.equal(mockWindow.__floatplayContextMenuOpen, true);

      // Escape dismisses Shadow DOM menu
      for (const fn of docListeners.get('keydown') ?? []) {
        fn({ key: 'Escape', preventDefault: () => {} });
      }
      assert.equal(menuHost.style.display, 'none');
      assert.equal(mockWindow.__floatplayContextMenuOpen, false);

      // Re-open and verify outside click & scroll dismiss
      for (const fn of contextHandlers) {
        fn({ target: overlayEl, clientX: 350, clientY: 260, defaultPrevented: true });
      }
      assert.equal(menuHost.style.display, 'block');
      for (const fn of docListeners.get('mousedown') ?? []) {
        fn({ target: overlayEl });
      }
      assert.equal(menuHost.style.display, 'none');

      for (const fn of contextHandlers) {
        fn({ target: overlayEl, clientX: 360, clientY: 270, defaultPrevented: true });
      }
      assert.equal(menuHost.style.display, 'block');
      for (const fn of winListeners.get('scroll') ?? []) {
        fn({});
      }
      assert.equal(menuHost.style.display, 'none');

      // Re-open and click the Shadow DOM "Pop out to FloatPlay" button -> pauses video & sends floatplay:popOut
      for (const fn of contextHandlers) {
        fn({ target: overlayEl, clientX: 410, clientY: 290, defaultPrevented: true });
      }
      assert.equal(menuHost.style.display, 'block');

      const menuButton = createdNodes.find(
        (n) => n.tagName === 'button' && n.getAttribute('role') === 'menuitem',
      )!;
      assert.ok(menuButton);
      const clickHandlers = menuButton.listeners.get('click') ?? [];
      assert.ok(clickHandlers.length > 0);

      const sentBefore = sentRuntimeMessages.length;
      for (const fn of clickHandlers) {
        fn({ preventDefault: () => {}, stopPropagation: () => {} });
      }
      assert.equal(menuHost.style.display, 'none');
      assert.equal(mainVideo.paused, true);

      const popMsg = sentRuntimeMessages
        .slice(sentBefore)
        .find((m) => (m as { type?: string }).type === 'floatplay:popOut') as
        | {
            type: string;
            pageUrl: string;
            videoSrc?: string;
            startTimeSec?: number;
            pageTitle?: string;
          }
        | undefined;
      assert.ok(popMsg);
      assert.equal(popMsg!.pageUrl, pageUrl);
      assert.equal(popMsg!.videoSrc, 'https://cdn.example.com/episode.mkv');
      assert.equal(popMsg!.startTimeSec, 512);
      assert.equal(popMsg!.pageTitle, 'Game of Thrones S01E04');

      // Off player route and NOT over a <video>, defaultPrevented must NOT show Shadow DOM menu
      (mockWindow.location as { href: string }).href = 'https://web.stremio.com/#/discover';
      activeVideos = [smallPreviewVideo];
      for (const fn of contextHandlers) {
        fn({ target: overlayEl, clientX: 900, clientY: 600, defaultPrevented: true });
      }
      assert.equal(menuHost.style.display, 'none');

      // Off player route, right-clicking directly over a visible <video> with preventDefault DOES show Shadow DOM menu
      for (const fn of contextHandlers) {
        fn({ target: overlayEl, clientX: 100, clientY: 80, defaultPrevented: true });
      }
      assert.equal(menuHost.style.display, 'block');
      for (const fn of docListeners.get('keydown') ?? []) {
        fn({ key: 'Escape', preventDefault: () => {} });
      }
      assert.equal(menuHost.style.display, 'none');

      // On #/detail/... route, right-clicking a stream card <a href="#/player/..."> with preventDefault
      // DOES show Shadow DOM menu and resolves that exact card's stream payload!
      const detailUrl =
        'https://web.stremio.com/#/detail/series/tt0944947/tt0944947%3A1%3A5';
      const cardStreamB64 = Buffer.from(
        JSON.stringify({
          title: 'The Wolf and the Lion',
          stream: {
            url: 'https://cdn.debrid.example/got-s01e05.mkv',
            behaviorHints: {
              proxyHeaders: {
                request: { Referer: 'https://addon.example/' },
              },
            },
          },
        }),
        'utf8',
      ).toString('base64url');
      const streamCardAnchor = makeMockNode('a');
      streamCardAnchor.className = 'stream-container-xyz';
      streamCardAnchor.attrs.set(
        'href',
        `#/player/${cardStreamB64}/series/tt0944947/tt0944947%3A1%3A5`,
      );
      (mockWindow.location as { href: string }).href = detailUrl;
      activeVideos = [];

      for (const fn of contextHandlers) {
        fn({
          target: streamCardAnchor,
          clientX: 420,
          clientY: 310,
          defaultPrevented: true,
        });
      }
      assert.equal(menuHost.style.display, 'block');

      const detailSentBefore = sentRuntimeMessages.length;
      for (const fn of clickHandlers) {
        fn({ preventDefault: () => {}, stopPropagation: () => {} });
      }
      const detailPopMsg = sentRuntimeMessages
        .slice(detailSentBefore)
        .find((m) => (m as { type?: string }).type === 'floatplay:popOut') as
        | {
            videoSrc?: string;
            payload?: OpenMediaPayload;
          }
        | undefined;
      assert.ok(detailPopMsg);
      assert.equal(detailPopMsg!.videoSrc, 'https://cdn.debrid.example/got-s01e05.mkv');
      assert.equal(detailPopMsg!.payload?.url, 'https://cdn.debrid.example/got-s01e05.mkv');
      assert.equal(detailPopMsg!.payload?.imdbId, 'tt0944947');
      assert.equal(detailPopMsg!.payload?.season, 1);
      assert.equal(detailPopMsg!.payload?.episode, 5);
      assert.deepEqual(detailPopMsg!.payload?.headers, { Referer: 'https://addon.example/' });

      // Failed sendMessage response ({ ok: false, error }) surfaces a Shadow DOM error toast + console.warn
      const warnCalls: unknown[][] = [];
      const prevWarn = console.warn;
      const prevSend = (globalThis.chrome as { runtime: { sendMessage: unknown } }).runtime
        .sendMessage;
      console.warn = (...args: unknown[]) => {
        warnCalls.push(args);
      };
      (globalThis.chrome as { runtime: { sendMessage: unknown } }).runtime.sendMessage = () =>
        Promise.resolve({ ok: false, error: 'FloatPlay desktop is not responding' });
      try {
        for (const fn of contextHandlers) {
          fn({
            target: streamCardAnchor,
            clientX: 430,
            clientY: 320,
            defaultPrevented: true,
          });
        }
        for (const fn of clickHandlers) {
          fn({ preventDefault: () => {}, stopPropagation: () => {} });
        }
        await new Promise((r) => setTimeout(r, 15));
        const toastNode = createdNodes.find(
          (n) => n.getAttribute('role') === 'status' && n.className === 'fp-ctx-toast',
        );
        assert.ok(toastNode);
        assert.equal(toastNode!.style.display, 'block');
        assert.ok(toastNode!.textContent.includes('FloatPlay desktop is not responding'));
        assert.ok(warnCalls.length > 0);
      } finally {
        console.warn = prevWarn;
        (globalThis.chrome as { runtime: { sendMessage: unknown } }).runtime.sendMessage = prevSend;
      }
    } finally {
      (globalThis as Record<string, unknown>).window = prevGlobals.window;
      (globalThis as Record<string, unknown>).document = prevGlobals.document;
      (globalThis as Record<string, unknown>).chrome = prevGlobals.chrome;
      (globalThis as Record<string, unknown>).HTMLVideoElement = prevGlobals.HTMLVideoElement;
      (globalThis as Record<string, unknown>).Element = prevGlobals.Element;
      (globalThis as Record<string, unknown>).MutationObserver = prevGlobals.MutationObserver;
    }
  });

  it('background queries collectStremioMedia for content-script popOut on Stremio tabs when cache is empty and launches Firefox floatplay:// via active tab', async () => {
    const sentToTab: Array<{ tabId: number; message: unknown }> = [];
    const createdTabs: Array<{ url: string; active?: boolean; openerTabId?: number }> = [];
    const removedTabIds: number[] = [];
    let onClickedListener:
      | ((info: chrome.contextMenus.OnClickData, tab?: chrome.tabs.Tab) => void)
      | undefined;

    const base = createMockChromeApi({
      tabUrl: 'https://web.stremio.com/#/player/series',
      tabTitle: 'Stremio Web',
    });

    const chromeApi: ChromeApiSubset = {
      ...base.chromeApi,
      runtime: {
        ...base.chromeApi.runtime,
        getURL: (p: string) => `moz-extension://test-firefox-id/${p}`,
      },
      tabs: {
        ...base.chromeApi.tabs,
        sendMessage: (async (tabId: number, message: unknown) => {
          sentToTab.push({ tabId, message });
          const typed = message as { type?: string };
          if (typed.type === 'floatplay:collectStremioMedia') {
            return {
              stremio: {
                isStremioWeb: true,
                route: 'player',
                imdbId: 'tt2098220',
                season: 1,
                episode: 3,
                title: 'Hunter x Hunter',
                subtitles: [],
              },
              payload: {
                url: 'http://127.0.0.1:11470/0123456789abcdef0123456789abcdef01234567/2',
                title: 'Hunter x Hunter',
                imdbId: 'tt2098220',
                season: 1,
                episode: 3,
                sourceOrigin: 'stremio-web',
              },
            };
          }
          return { ok: true };
        }) as unknown as ChromeApiSubset['tabs']['sendMessage'],
        create: (async (props: chrome.tabs.CreateProperties) => {
          createdTabs.push({
            url: props.url ?? '',
            active: props.active,
            openerTabId: props.openerTabId,
          });
          return { id: 777 } as chrome.tabs.Tab;
        }) as unknown as ChromeApiSubset['tabs']['create'],
        remove: (async (tabId: number) => {
          removedTabIds.push(tabId);
        }) as unknown as ChromeApiSubset['tabs']['remove'],
      },
      contextMenus: {
        removeAll: (cb?: () => void) => cb?.(),
        create: () => 'floatplay-stremio-popout',
        onClicked: {
          addListener: (fn: typeof onClickedListener) => {
            onClickedListener = fn;
          },
        } as unknown as NonNullable<ChromeApiSubset['contextMenus']>['onClicked'],
      },
    };

    const openedPayloads: OpenMediaPayload[] = [];
    const launchedUris: string[] = [];
    const baseRpc = createMockBackgroundRpc({ available: false });
    const rpcClient: BackgroundRpcClient = {
      ...baseRpc.rpcClient,
      open: async (payload, _opts) => {
        openedPayloads.push(payload);
        // Simulate wakeFallback calling launchFloatPlayUri via floatplay:// URI
        // (exposed by FloatPlayClient; verified below through direct background handlePopOut flow).
      },
    };

    // Real FloatPlayClient-style launchUri invocation when desktop is closed in Firefox
    const { FloatPlayClient } = await import('@floatplay/web-sdk');
    let wakeProbeCount = 0;
    const makeWakeRpc = (onOpenWake?: () => void) =>
      new FloatPlayClient({
        fetch: async (url) => {
          if (String(url).endsWith('/v1/health')) {
            wakeProbeCount += 1;
            if (wakeProbeCount >= 2) {
              return new Response(JSON.stringify({ ok: true, rpcPort: 21470 }), { status: 200 });
            }
            throw new Error('ECONNREFUSED');
          }
          return new Response('{}', { status: 200 });
        },
        createWebSocket: () => {
          const ws = {
            readyState: 0,
            onopen: null as ((ev?: unknown) => void) | null,
            onmessage: null as ((ev: { data: string }) => void) | null,
            onerror: null as ((ev?: unknown) => void) | null,
            onclose: null as ((ev?: unknown) => void) | null,
            send: (raw: string) => {
              const msg = JSON.parse(raw) as { requestId?: string; type?: string };
              queueMicrotask(() => {
                ws.onmessage?.({
                  data: JSON.stringify({
                    type: 'ack',
                    requestId: msg.requestId,
                    ok: true,
                  }),
                });
              });
            },
            close: () => {
              ws.readyState = 3;
            },
          };
          queueMicrotask(() => {
            if (wakeProbeCount < 2) {
              ws.readyState = 3;
              ws.onerror?.();
              ws.onclose?.({ reason: 'ECONNREFUSED' });
            } else {
              ws.readyState = 1;
              ws.onopen?.();
            }
          });
          return ws as never;
        },
        wakeRetryIntervalMs: 10,
        wakeTimeoutMs: 500,
        launchUri: async (uri: string) => {
          launchedUris.push(uri);
          onOpenWake?.();
          await chromeApi.tabs.create({ url: uri, active: true });
        },
      }) as unknown as BackgroundRpcClient;

    const firefoxController = createBackgroundController({
      chromeApi,
      rpcClient: makeWakeRpc(),
    });
    firefoxController.registerListeners();

    const pillPop = await firefoxController.handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: 'https://web.stremio.com/#/player/series',
        startTimeSec: 33,
      },
      { id: 42, url: 'https://web.stremio.com/#/player/series', title: 'Stremio Web' } as chrome.tabs.Tab,
    );
    assert.equal(pillPop.ok, true);
    assert.ok(
      sentToTab.some(
        (m) => m.tabId === 42 && (m.message as { type?: string }).type === 'floatplay:collectStremioMedia',
      ),
      'content-script popOut on Stremio tab must query collectStremioMedia when stremioCache is empty',
    );
    assert.equal(
      pillPop.launchedUrl,
      'http://127.0.0.1:11470/0123456789abcdef0123456789abcdef01234567/2',
    );

    // Also verify contextMenus.onClicked parses info.linkUrl on #/detail/... stream cards
    const detailLinkB64 = Buffer.from(
      JSON.stringify({ url: 'https://cdn.debrid.example/detail-link.mkv' }),
      'utf8',
    ).toString('base64url');
    const linkController = createBackgroundController({
      chromeApi,
      rpcClient,
    });
    linkController.registerListeners();
    onClickedListener?.(
      {
        menuItemId: 'floatplay-stremio-popout',
        editable: false,
        pageUrl: 'https://web.stremio.com/#/detail/movie/tt0133093',
        linkUrl: `https://web.stremio.com/#/player/${detailLinkB64}/movie/tt0133093`,
      },
      {
        id: 88,
        url: 'https://web.stremio.com/#/detail/movie/tt0133093',
        title: 'The Matrix',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(openedPayloads.at(-1)?.url, 'https://cdn.debrid.example/detail-link.mkv');
    assert.equal(openedPayloads.at(-1)?.imdbId, 'tt0133093');

    // Verify real FloatPlayClient wakes desktop via Native Messaging (zero tabs, zero floatplay:// iframes).
    sentToTab.length = 0;
    createdTabs.length = 0;
    removedTabIds.length = 0;
    const nativeCalls: Array<{ host: string; message: unknown }> = [];
    const openMediaPayloads: Array<{ payload: OpenMediaPayload; resolveWithYtdlp?: boolean }> = [];
    let desktopListening = false;
    let nativeResponse: { ok: boolean; error?: string } | Error = { ok: true };
    const origFetch = globalThis.fetch;
    const origWs = globalThis.WebSocket;
    const origSendNative = chromeApi.runtime.sendNativeMessage;
    const origSendMessage = chromeApi.tabs.sendMessage;
    chromeApi.runtime.sendNativeMessage = (async (host: string, message: unknown) => {
      nativeCalls.push({ host, message });
      if (nativeResponse instanceof Error) {
        throw nativeResponse;
      }
      if (nativeResponse.ok) {
        desktopListening = true;
      }
      return nativeResponse;
    }) as unknown as ChromeApiSubset['runtime']['sendNativeMessage'];
    chromeApi.tabs.sendMessage = (async (tabId: number, message: unknown) => {
      sentToTab.push({ tabId, message });
      return { ok: true };
    }) as unknown as ChromeApiSubset['tabs']['sendMessage'];
    globalThis.fetch = (async () => {
      if (desktopListening) {
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      }
      throw new Error('ECONNREFUSED');
    }) as typeof fetch;
    (globalThis as Record<string, unknown>).WebSocket = class {
      readyState = 0;
      onopen: ((ev?: unknown) => void) | null = null;
      onmessage: ((ev: { data: string }) => void) | null = null;
      onerror: ((ev?: unknown) => void) | null = null;
      onclose: ((ev?: unknown) => void) | null = null;
      constructor() {
        queueMicrotask(() => {
          if (!desktopListening) {
            this.readyState = 3;
            this.onerror?.();
            this.onclose?.({ reason: 'ECONNREFUSED' });
          } else {
            this.readyState = 1;
            this.onopen?.();
            queueMicrotask(() => {
              this.onmessage?.({
                data: JSON.stringify({
                  type: 'ready',
                  version: '0.7.1',
                  rpcPort: 21470,
                  authenticated: true,
                }),
              });
            });
          }
        });
      }
      send(raw: string) {
        const msg = JSON.parse(raw) as {
          requestId?: string;
          type?: string;
          payload?: OpenMediaPayload;
          resolveWithYtdlp?: boolean;
        };
        if (msg.type === 'openMedia' && msg.payload) {
          openMediaPayloads.push({
            payload: msg.payload,
            resolveWithYtdlp: msg.resolveWithYtdlp,
          });
        }
        queueMicrotask(() => {
          this.onmessage?.({
            data: JSON.stringify({
              type: 'ack',
              requestId: msg.requestId,
              ok: true,
            }),
          });
        });
      }
      close() {
        this.readyState = 3;
      }
    };
    try {
      // Case 1: Desktop closed -> Native Messaging wake spawns FloatPlay, 0 tabs, 0 launchUri, 1 full openMedia.
      const nativeController = createBackgroundController({ chromeApi });
      const res = await nativeController.handlePopOut(
        {
          type: 'floatplay:popOut',
          pageUrl: 'https://www.youtube.com/watch?v=nmWake123',
          startTimeSec: 44,
          subtitles: [
            {
              url: 'https://subs.example.com/en.vtt',
              lang: 'en',
              label: 'English',
              source: 'external',
            },
          ],
        },
        {
          id: 42,
          url: 'https://www.youtube.com/watch?v=nmWake123',
          title: 'NM Wake Test',
        } as chrome.tabs.Tab,
      );
      assert.equal(res.ok, true);
      assert.deepEqual(nativeCalls, [
        { host: FLOATPLAY_NATIVE_HOST_NAME, message: { type: 'wake' } },
      ]);
      assert.equal(createdTabs.length, 0, 'native messaging wake must never create browser tabs');
      assert.equal(
        sentToTab.some((m) => (m.message as { type?: string }).type === 'floatplay:launchUri'),
        false,
        'native messaging wake must never emit floatplay:launchUri',
      );
      assert.equal(openMediaPayloads.length, 1);
      assert.equal(openMediaPayloads[0]?.payload.url, 'https://www.youtube.com/watch?v=nmWake123');
      assert.equal(openMediaPayloads[0]?.payload.startTimeSec, 44);
      assert.equal(openMediaPayloads[0]?.payload.subtitles?.length, 1);
      assert.equal(openMediaPayloads[0]?.resolveWithYtdlp, true);

      // Case 2: Desktop already running -> connects over WS with 0 native host calls and 0 tabs.
      nativeCalls.length = 0;
      openMediaPayloads.length = 0;
      createdTabs.length = 0;
      desktopListening = true;
      const alreadyOpenController = createBackgroundController({ chromeApi });
      const resOpen = await alreadyOpenController.handlePopOut(
        {
          type: 'floatplay:popOut',
          pageUrl: 'https://web.stremio.com/#/player/series',
          payload: {
            url: 'https://cdn.debrid.example/already-open.mkv',
            sourceOrigin: 'stremio-web',
          },
        },
        { id: 42, url: 'https://web.stremio.com/#/player/series', title: 'Stremio' } as chrome.tabs.Tab,
      );
      assert.equal(resOpen.ok, true);
      assert.equal(nativeCalls.length, 0);
      assert.equal(createdTabs.length, 0);
      assert.equal(openMediaPayloads.length, 1);

      // Case 3: Native host missing -> returns actionable error, clears activeSession & overlay, 0 tabs.
      nativeCalls.length = 0;
      openMediaPayloads.length = 0;
      createdTabs.length = 0;
      sentToTab.length = 0;
      desktopListening = false;
      nativeResponse = new Error('No such native application com.floatplay.host');
      const missingHostController = createBackgroundController({ chromeApi });
      const resMissing = await missingHostController.handlePopOut(
        {
          type: 'floatplay:popOut',
          pageUrl: 'https://www.youtube.com/watch?v=nmMissing1',
        },
        { id: 42, url: 'https://www.youtube.com/watch?v=nmMissing1', title: 'Missing Host' } as chrome.tabs.Tab,
      );
      assert.equal(resMissing.ok, false);
      assert.match(resMissing.error ?? '', /Open FloatPlay once/i);
      assert.equal(missingHostController.getActiveSession(), null);
      assert.equal(createdTabs.length, 0);
      assert.ok(
        sentToTab.some(
          (m) =>
            (m.message as { type?: string }).type === 'floatplay:pipOverlay' &&
            (m.message as { active?: boolean }).active === false,
        ),
        'missing native host must dismiss the optimistic PiP overlay',
      );
    } finally {
      chromeApi.runtime.sendNativeMessage = origSendNative;
      chromeApi.tabs.sendMessage = origSendMessage;
      globalThis.fetch = origFetch;
      globalThis.WebSocket = origWs;
    }
  });

  it('sendNativeMessageSafe supports Firefox Promise-native and Chrome callback/lastError invocations', async () => {
    const ffRes = await sendNativeMessageSafe<{ ok: boolean }>(
      {
        runtime: {
          sendNativeMessage: (host, msg) => {
            assert.equal(host, FLOATPLAY_NATIVE_HOST_NAME);
            assert.deepEqual(msg, { type: 'ping' });
            return Promise.resolve({ ok: true });
          },
        },
      },
      FLOATPLAY_NATIVE_HOST_NAME,
      { type: 'ping' },
    );
    assert.deepEqual(ffRes, { ok: true, response: { ok: true } });

    const ffErr = await sendNativeMessageSafe(
      {
        runtime: {
          sendNativeMessage: () => Promise.reject(new Error('No such native application')),
        },
      },
      FLOATPLAY_NATIVE_HOST_NAME,
      { type: 'wake' },
    );
    assert.deepEqual(ffErr, { ok: false, error: 'No such native application' });

    const chromeRuntime = {
      lastError: undefined as { message?: string } | undefined,
      sendNativeMessage: (
        _host: string,
        _msg: unknown,
        cb?: (response: unknown) => void,
      ) => {
        if (!cb) {
          throw new TypeError('Invocation requires at least 3 arguments including callback');
        }
        cb({ ok: true, launched: true });
      },
    };
    const crRes = await sendNativeMessageSafe<{ ok: boolean; launched: boolean }>(
      { runtime: chromeRuntime },
      FLOATPLAY_NATIVE_HOST_NAME,
      { type: 'wake' },
    );
    assert.deepEqual(crRes, { ok: true, response: { ok: true, launched: true } });

    chromeRuntime.lastError = { message: 'Native host has exited.' };
    const crErr = await sendNativeMessageSafe(
      { runtime: chromeRuntime },
      FLOATPLAY_NATIVE_HOST_NAME,
      { type: 'wake' },
    );
    assert.deepEqual(crErr, { ok: false, error: 'Native host has exited.' });

    const unavailable = await sendNativeMessageSafe({ runtime: {} }, FLOATPLAY_NATIVE_HOST_NAME, {
      type: 'ping',
    });
    assert.equal(unavailable.ok, false);
  });
});

describe('@floatplay/browser-extension youtubeSync helpers & page-world script', () => {
  it('classifies ephemeral FloatPlay proxy/googlevideo URLs and matches YouTube & origin URLs accurately', () => {
    assert.equal(
      isEphemeralFloatPlayStreamUrl('http://127.0.0.1:21470/v1/proxy/stream/session-1'),
      true,
    );
    assert.equal(
      isEphemeralFloatPlayStreamUrl('https://rr3---sn-ab5l6n.googlevideo.com/videoplayback?id=1'),
      true,
    );
    assert.equal(
      isEphemeralFloatPlayStreamUrl('https://www.youtube.com/watch?v=dQw4w9WgXcQ'),
      false,
    );

    const ytSession = {
      mediaUrl: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
      pageUrl: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=12s',
      youtubeVideoId: 'dQw4w9WgXcQ',
    };
    assert.equal(
      evaluateRpcMediaAgainstSession(ytSession, 'https://youtu.be/dQw4w9WgXcQ?t=40'),
      'match',
    );
    assert.equal(
      evaluateRpcMediaAgainstSession(ytSession, 'https://www.youtube.com/watch?v=otherVideo99'),
      'mismatch',
    );
    assert.equal(
      evaluateRpcMediaAgainstSession(ytSession, 'http://127.0.0.1:21470/v1/proxy/stream/xyz'),
      'unknown',
    );
    assert.equal(
      evaluateRpcMediaAgainstSession(ytSession, 'https://rr1---sn.googlevideo.com/videoplayback?x=1'),
      'unknown',
    );

    const directSession = {
      mediaUrl: 'https://cdn.example.com/movies/ep01.mp4?token=1',
      pageUrl: 'https://player.example.com/watch/ep01?t=10',
    };
    assert.equal(
      evaluateRpcMediaAgainstSession(directSession, 'https://cdn.example.com/movies/ep01.mp4?token=2'),
      'match',
    );
    assert.equal(
      evaluateRpcMediaAgainstSession(directSession, 'https://cdn.example.com/movies/ep02.mp4'),
      'mismatch',
    );

    assert.equal(
      urlsMatchForSync(
        'https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=10s',
        'https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL123',
      ),
      true,
    );
    assert.equal(
      urlsMatchForSync(
        'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
        'https://www.youtube.com/watch?v=differentId',
      ),
      false,
    );
    assert.equal(
      urlsMatchForSync(
        'https://cdn.example.com/episode.mkv',
        'https://web.stremio.com/#/player/abc',
        'https://cdn.example.com/episode.mkv',
      ),
      true,
    );
  });

  it('syncYouTubePlayerInPage seeks, updates ?t= via replaceState, enforces safety guards, and handles flush + user unmute', async () => {
    const prevWindow = (globalThis as { window?: unknown }).window;
    const prevDocument = (globalThis as { document?: unknown }).document;

    const createMockYtDom = (opts: {
      href: string;
      videoId: string;
      duration?: number;
      currentTime?: number;
      playerState?: number;
      paused?: boolean;
      adClass?: 'ad-showing' | 'ad-interrupting' | null;
      muted?: boolean;
      seeking?: boolean;
      useShortsPlayer?: boolean;
      throwOnPlay?: boolean;
      throwOnPause?: boolean;
    }) => {
      let currentTime = opts.currentTime ?? 0;
      let muted = opts.muted ?? false;
      let paused = opts.paused ?? true;
      let seeking = Boolean(opts.seeking);
      const calls: string[] = [];
      const historyUpdates: Array<{ state: unknown; url: string }> = [];
      const videoListeners = new Map<string, Set<(ev?: Event) => void>>();
      const winListeners = new Map<string, Set<() => void>>();
      const classes = new Set<string>(opts.adClass ? [opts.adClass] : []);
      const historyState = { prev: 'yt-nav' };

      const mockVideo = {
        get paused() {
          return paused;
        },
        set paused(v: boolean) {
          paused = v;
        },
        get seeking() {
          return seeking;
        },
        ended: false,
        duration: opts.duration ?? 600,
        readyState: 4,
        get currentTime() {
          return currentTime;
        },
        set currentTime(v: number) {
          currentTime = v;
        },
        get muted() {
          return muted;
        },
        set muted(v: boolean) {
          muted = v;
        },
        pause() {
          paused = true;
          calls.push('video.pause');
        },
        addEventListener(name: string, fn: () => void) {
          let set = videoListeners.get(name);
          if (!set) {
            set = new Set();
            videoListeners.set(name, set);
          }
          set.add(fn);
        },
        removeEventListener(name: string, fn: () => void) {
          videoListeners.get(name)?.delete(fn);
        },
      };

      const player: Record<string, unknown> & { __floatplayFlushing?: boolean } = {
        classList: { contains: (c: string) => classes.has(c) },
        querySelector: (sel: string) => (sel === 'video' ? mockVideo : null),
        getVideoData: () => ({ video_id: opts.videoId }),
        getPlayerState: () => opts.playerState ?? (paused ? 2 : 1),
        getDuration: () => opts.duration ?? 600,
        getCurrentTime: () => currentTime,
        seekTo: (secs: number) => {
          currentTime = secs;
          calls.push(`seekTo:${secs}`);
        },
        playVideo: () => {
          if (opts.throwOnPlay) {
            calls.push('playVideo:throw');
            throw new Error('playVideo blocked');
          }
          paused = false;
          calls.push('playVideo');
        },
        pauseVideo: () => {
          if (opts.throwOnPause) {
            calls.push('pauseVideo:throw');
            throw new Error('pauseVideo failed');
          }
          paused = true;
          calls.push('pauseVideo');
        },
        isMuted: () => muted,
        mute: () => {
          muted = true;
          calls.push('mute');
        },
        unMute: () => {
          muted = false;
          calls.push('unMute');
        },
      };

      const locationObj = new URL(opts.href);
      const mockWindow = {
        location: {
          get href() {
            return locationObj.toString();
          },
          get pathname() {
            return locationObj.pathname;
          },
          get hostname() {
            return locationObj.hostname;
          },
        },
        history: {
          state: historyState,
          replaceState: (state: unknown, _title: string, url: string) => {
            historyUpdates.push({ state, url });
            const next = new URL(url, locationObj.toString());
            locationObj.href = next.toString();
          },
        },
        addEventListener(name: string, fn: () => void) {
          let set = winListeners.get(name);
          if (!set) {
            set = new Set();
            winListeners.set(name, set);
          }
          set.add(fn);
        },
        removeEventListener(name: string, fn: () => void) {
          winListeners.get(name)?.delete(fn);
        },
      };

      const mockDocument = {
        getElementById: (id: string) => {
          if (opts.useShortsPlayer && id === 'shorts-player') return player;
          if (!opts.useShortsPlayer && id === 'movie_player') return player;
          return null;
        },
        querySelector: (sel: string) => (sel === 'video' ? mockVideo : null),
      };

      (globalThis as Record<string, unknown>).window = mockWindow;
      (globalThis as Record<string, unknown>).document = mockDocument;

      return {
        calls,
        historyUpdates,
        historyState,
        triggerVideoEvent: (name: string) => {
          const ev = { type: name } as Event;
          for (const fn of [...(videoListeners.get(name) ?? [])]) {
            fn(ev);
          }
        },
        setSeeking: (v: boolean) => {
          seeking = v;
        },
        triggerWindowEvent: (name: string) => {
          for (const fn of [...(winListeners.get(name) ?? [])]) {
            fn();
          }
        },
        isMuted: () => muted,
        isPaused: () => paused,
        isFlushing: () => Boolean(player.__floatplayFlushing),
        getCurrentTime: () => currentTime,
      };
    };

    try {
      // 1. Clamps near duration - 0.5, updates ?t= preserving list/index/state, skips flush when false
      const dom1 = createMockYtDom({
        href: 'https://www.youtube.com/watch?v=vidA&list=PL99&index=3',
        videoId: 'vidA',
        duration: 120,
        currentTime: 5,
      });
      const r1 = syncYouTubePlayerInPage('vidA', 140, false);
      assert.deepEqual(r1, { ok: true, targetTime: 119.5, flushed: false });
      assert.equal(dom1.getCurrentTime(), 119.5);
      assert.equal(dom1.historyUpdates.length, 1);
      assert.equal(dom1.historyUpdates[0]?.state, dom1.historyState);
      assert.equal(
        dom1.historyUpdates[0]?.url,
        'https://www.youtube.com/watch?v=vidA&list=PL99&index=3&t=119s',
      );
      assert.deepEqual(dom1.calls, ['seekTo:119.5', 'pauseVideo']);

      // 2. Rejects ad-showing, video-mismatch, and already-playing players without seeking
      createMockYtDom({
        href: 'https://www.youtube.com/watch?v=vidA',
        videoId: 'vidA',
        adClass: 'ad-showing',
      });
      assert.deepEqual(syncYouTubePlayerInPage('vidA', 50, true), {
        ok: false,
        reason: 'ad-showing',
      });

      const domMismatch = createMockYtDom({
        href: 'https://www.youtube.com/watch?v=vidB',
        videoId: 'vidB',
        currentTime: 10,
      });
      assert.deepEqual(syncYouTubePlayerInPage('vidA', 50, true), {
        ok: false,
        reason: 'video-mismatch',
      });
      assert.equal(domMismatch.calls.length, 0);

      const domPlaying = createMockYtDom({
        href: 'https://www.youtube.com/shorts/shortA',
        videoId: 'shortA',
        playerState: 1,
        paused: false,
        useShortsPlayer: true,
      });
      assert.deepEqual(syncYouTubePlayerInPage('shortA', 18, true), {
        ok: false,
        reason: 'already-playing',
      });
      assert.equal(domPlaying.calls.length, 0);

      // 3. Flush triggers muted playVideo -> 'playing' -> holds muted briefly -> pauseVideo + unMute
      const domFlush = createMockYtDom({
        href: 'https://www.youtube.com/watch?v=vidFlush',
        videoId: 'vidFlush',
        duration: 600,
        currentTime: 0,
        muted: false,
      });
      const rFlush = syncYouTubePlayerInPage('vidFlush', 62.4, true, {
        holdMs: 25,
        maxWaitMs: 300,
      });
      assert.deepEqual(rFlush, { ok: true, targetTime: 62.4, flushed: true });
      assert.equal(domFlush.isMuted(), true);
      assert.equal(domFlush.isPaused(), false);
      domFlush.triggerVideoEvent('playing');
      assert.equal(domFlush.isPaused(), false, 'must keep playing muted during holdMs window');
      assert.equal(domFlush.isMuted(), true);
      assert.equal(domFlush.isFlushing(), true);
      await new Promise((r) => setTimeout(r, 55));
      assert.equal(domFlush.isPaused(), true);
      assert.equal(domFlush.isMuted(), false);
      assert.equal(domFlush.isFlushing(), false);
      assert.deepEqual(domFlush.calls, ['seekTo:62.4', 'mute', 'playVideo', 'pauseVideo', 'unMute']);

      // 4. User interaction mid-flush unmutes immediately WITHOUT calling pauseVideo
      const domInteract = createMockYtDom({
        href: 'https://www.youtube.com/watch?v=vidUser',
        videoId: 'vidUser',
        duration: 600,
        currentTime: 0,
        muted: false,
      });
      const rInteract = syncYouTubePlayerInPage('vidUser', 45, true, {
        holdMs: 200,
        maxWaitMs: 500,
      });
      assert.deepEqual(rInteract, { ok: true, targetTime: 45, flushed: true });
      domInteract.triggerWindowEvent('pointerdown');
      assert.equal(domInteract.isMuted(), false);
      assert.equal(domInteract.isPaused(), false);
      assert.deepEqual(domInteract.calls, ['seekTo:45', 'mute', 'playVideo', 'unMute']);

      // 5. pauseVideo throwing during cleanup still unmutes, pauses native <video>, and clears flag
      const domPauseThrow = createMockYtDom({
        href: 'https://www.youtube.com/watch?v=vidPauseErr',
        videoId: 'vidPauseErr',
        duration: 600,
        currentTime: 0,
        muted: false,
        throwOnPause: true,
      });
      const rPauseThrow = syncYouTubePlayerInPage('vidPauseErr', 55, true, {
        holdMs: 25,
        maxWaitMs: 300,
      });
      assert.deepEqual(rPauseThrow, { ok: true, targetTime: 55, flushed: true });
      assert.equal(domPauseThrow.isMuted(), true);
      domPauseThrow.triggerVideoEvent('playing');
      assert.equal(domPauseThrow.isPaused(), false);
      await new Promise((r) => setTimeout(r, 55));
      assert.equal(domPauseThrow.isMuted(), false);
      assert.equal(domPauseThrow.isPaused(), true);
      assert.equal(domPauseThrow.isFlushing(), false);
      assert.deepEqual(domPauseThrow.calls, [
        'seekTo:55',
        'mute',
        'playVideo',
        'pauseVideo:throw',
        'video.pause',
        'unMute',
      ]);

      // 6. playVideo throwing synchronously immediately restores unmute and clears flush flag
      const domPlayThrow = createMockYtDom({
        href: 'https://www.youtube.com/watch?v=vidPlayErr',
        videoId: 'vidPlayErr',
        duration: 600,
        currentTime: 0,
        muted: false,
        throwOnPlay: true,
      });
      const rPlayThrow = syncYouTubePlayerInPage('vidPlayErr', 50, true, {
        holdMs: 25,
        maxWaitMs: 300,
      });
      assert.deepEqual(rPlayThrow, { ok: true, targetTime: 50, flushed: false });
      assert.equal(domPlayThrow.isMuted(), false);
      assert.equal(domPlayThrow.isFlushing(), false);
      assert.deepEqual(domPlayThrow.calls, [
        'seekTo:50',
        'mute',
        'playVideo:throw',
        'pauseVideo',
        'unMute',
      ]);

      // 7. While video.seeking === true, playing does not start holdTimer until seek completes
      const domSeek = createMockYtDom({
        href: 'https://www.youtube.com/watch?v=vidSeek',
        videoId: 'vidSeek',
        duration: 600,
        currentTime: 0,
        muted: false,
        seeking: true,
      });
      const rSeek = syncYouTubePlayerInPage('vidSeek', 120, true, {
        holdMs: 25,
        maxWaitMs: 300,
      });
      assert.deepEqual(rSeek, { ok: true, targetTime: 120, flushed: true });
      domSeek.triggerVideoEvent('playing');
      await new Promise((r) => setTimeout(r, 50));
      assert.equal(domSeek.isPaused(), false, 'must wait for seeking to finish');
      assert.equal(domSeek.isMuted(), true);
      assert.equal(domSeek.isFlushing(), true);
      domSeek.setSeeking(false);
      domSeek.triggerVideoEvent('seeked');
      assert.equal(domSeek.isPaused(), false);
      assert.equal(domSeek.isMuted(), true);
      await new Promise((r) => setTimeout(r, 55));
      assert.equal(domSeek.isPaused(), true);
      assert.equal(domSeek.isMuted(), false);
      assert.equal(domSeek.isFlushing(), false);

      // 8. Re-entrant flush cancels prior flush cleanly instead of returning already-playing
      const domRe = createMockYtDom({
        href: 'https://www.youtube.com/watch?v=vidRe',
        videoId: 'vidRe',
        duration: 600,
        currentTime: 0,
        muted: false,
      });
      const rRe1 = syncYouTubePlayerInPage('vidRe', 40, true, {
        holdMs: 200,
        maxWaitMs: 500,
      });
      assert.deepEqual(rRe1, { ok: true, targetTime: 40, flushed: true });
      const rRe2 = syncYouTubePlayerInPage('vidRe', 90, true, {
        holdMs: 25,
        maxWaitMs: 300,
      });
      assert.deepEqual(rRe2, { ok: true, targetTime: 90, flushed: true });
      domRe.triggerVideoEvent('playing');
      await new Promise((r) => setTimeout(r, 55));
      assert.equal(domRe.isPaused(), true);
      assert.equal(domRe.isMuted(), false);
      assert.equal(domRe.isFlushing(), false);
      assert.deepEqual(domRe.calls, [
        'seekTo:40',
        'mute',
        'playVideo',
        'pauseVideo',
        'unMute',
        'seekTo:90',
        'mute',
        'playVideo',
        'pauseVideo',
        'unMute',
      ]);

      // 9. Buffering safety ceiling (maxWaitMs) pauses and unmutes even if playing never fires
      const domTimeout = createMockYtDom({
        href: 'https://www.youtube.com/watch?v=vidTimeout',
        videoId: 'vidTimeout',
        duration: 600,
        currentTime: 0,
        muted: false,
      });
      const rTimeout = syncYouTubePlayerInPage('vidTimeout', 75, true, {
        holdMs: 25,
        maxWaitMs: 40,
      });
      assert.deepEqual(rTimeout, { ok: true, targetTime: 75, flushed: true });
      assert.equal(domTimeout.isMuted(), true);
      await new Promise((r) => setTimeout(r, 75));
      assert.equal(domTimeout.isPaused(), true);
      assert.equal(domTimeout.isMuted(), false);
      assert.equal(domTimeout.isFlushing(), false);
    } finally {
      (globalThis as Record<string, unknown>).window = prevWindow;
      (globalThis as Record<string, unknown>).document = prevDocument;
    }
  });
});

describe('@floatplay/browser-extension YouTube PiP progress sync', () => {
  const flushAsync = async (ms = 5) => {
    await new Promise((resolve) => setTimeout(resolve, ms));
  };

  function createMemoryStorageArea(initial?: Record<string, unknown>): {
    area: StorageAreaSubset;
    data: Map<string, unknown>;
  } {
    const data = new Map<string, unknown>(Object.entries(initial ?? {}));
    const area: StorageAreaSubset = {
      get: async (keys) => {
        const list = Array.isArray(keys) ? keys : [keys];
        const out: Record<string, unknown> = {};
        for (const k of list) {
          if (data.has(k)) out[k] = data.get(k);
        }
        return out;
      },
      set: async (items) => {
        for (const [k, v] of Object.entries(items)) {
          data.set(k, v);
        }
      },
      remove: async (keys) => {
        const list = Array.isArray(keys) ? keys : [keys];
        for (const k of list) {
          data.delete(k);
        }
      },
    };
    return { area, data };
  }

  function createYouTubeSyncHarness(options?: {
    tabs?: Array<{
      id: number;
      url: string;
      title?: string;
      active?: boolean;
      discarded?: boolean;
      lastAccessed?: number;
    }>;
    sessionInitial?: Record<string, unknown>;
    localInitial?: Record<string, unknown>;
    omitSessionStorage?: boolean;
    omitScripting?: boolean;
    scriptingResult?: { ok: boolean; reason?: string; targetTime?: number; flushed?: boolean };
    scriptingError?: Error;
    initialConnected?: boolean;
    initialAvailable?: boolean;
    connectFailuresRemaining?: number;
    reconnectDelaysMs?: number[];
    maxReconnectWindowMs?: number;
    clockStart?: number;
    onOpen?: (payload: OpenMediaPayload) => Promise<void>;
  }) {
    let clock = options?.clockStart ?? 20_000;
    let connected = options?.initialConnected ?? true;
    let available = options?.initialAvailable ?? true;
    let connectFailuresRemaining = options?.connectFailuresRemaining ?? 0;
    let connectCalls = 0;

    const tabsMap = new Map(
      (options?.tabs ?? []).map((t) => [t.id, { ...t }]),
    );
    const sentMessages: Array<{ tabId: number; message: unknown; frameId?: number }> = [];
    const executeScriptCalls: ScriptingExecuteInjectionLike[] = [];
    const onRemovedListeners: Array<(tabId: number) => void> = [];
    const rpcListeners = new Map<string, Set<(ev: never) => void>>();

    const sessionStorage = createMemoryStorageArea(options?.sessionInitial);
    const localStorage = createMemoryStorageArea(options?.localInitial);

    const pbState: PlaybackState = {
      ...createInitialPlaybackState(),
      idle: false,
    };

    const noopEvent = () => ({ addListener: () => {} });

    const chromeApi: ChromeApiSubset = {
      runtime: {
        onMessage: noopEvent() as unknown as ChromeApiSubset['runtime']['onMessage'],
      },
      tabs: {
        query: (async () => [...tabsMap.values()]) as unknown as ChromeApiSubset['tabs']['query'],
        get: (async (tabId: number) => {
          const t = tabsMap.get(tabId);
          if (!t) throw new Error(`Tab ${tabId} not found`);
          return t;
        }) as unknown as ChromeApiSubset['tabs']['get'],
        sendMessage: (async (tabId: number, message: unknown, msgOpts?: { frameId?: number }) => {
          sentMessages.push({ tabId, message, frameId: msgOpts?.frameId });
          if ((message as { type?: string }).type === 'floatplay:getVideoState') {
            const tab = tabsMap.get(tabId);
            return {
              hasVideo: true,
              src: tab?.url ?? '',
              currentTime: 10,
              duration: 300,
              paused: false,
              muted: false,
              isLive: false,
              title: tab?.title ?? 'YouTube Video',
            };
          }
          return { ok: true };
        }) as unknown as ChromeApiSubset['tabs']['sendMessage'],
        create: (async () => ({ id: 999 })) as unknown as ChromeApiSubset['tabs']['create'],
        remove: (async () => {}) as unknown as ChromeApiSubset['tabs']['remove'],
        onRemoved: {
          addListener: (fn: (tabId: number) => void) => {
            onRemovedListeners.push(fn);
          },
        } as unknown as ChromeApiSubset['tabs']['onRemoved'],
        onUpdated: noopEvent() as unknown as ChromeApiSubset['tabs']['onUpdated'],
      },
      webRequest: {
        onBeforeSendHeaders: noopEvent() as unknown as ChromeApiSubset['webRequest']['onBeforeSendHeaders'],
        onHeadersReceived: noopEvent() as unknown as ChromeApiSubset['webRequest']['onHeadersReceived'],
        onCompleted: noopEvent() as unknown as ChromeApiSubset['webRequest']['onCompleted'],
        onErrorOccurred: noopEvent() as unknown as ChromeApiSubset['webRequest']['onErrorOccurred'],
      },
      ...(options?.omitScripting
        ? {}
        : {
            scripting: {
              executeScript: async (injection: ScriptingExecuteInjectionLike) => {
                executeScriptCalls.push(injection);
                if (options?.scriptingError) {
                  throw options.scriptingError;
                }
                const res = options?.scriptingResult ?? {
                  ok: true,
                  targetTime: Number(injection.args?.[1] ?? 0),
                  flushed: Boolean(injection.args?.[2]),
                };
                return [{ result: res }];
              },
            },
          }),
      storage: {
        ...(options?.omitSessionStorage ? {} : { session: sessionStorage.area }),
        local: localStorage.area,
      },
    };

    const rpcClient: BackgroundRpcClient = {
      isConnected: () => connected,
      isAvailable: async () => available,
      connect: async () => {
        connectCalls += 1;
        if (connectFailuresRemaining > 0) {
          connectFailuresRemaining -= 1;
          throw new Error('RPC unavailable');
        }
        connected = true;
      },
      open: async (payload) => {
        if (options?.onOpen) {
          await options.onOpen(payload);
        }
      },
      getState: async () => ({ ...pbState }),
      getCachedState: () => (connected ? { ...pbState } : null),
      setModifiers: async () => {},
      resetModifiers: async () => {},
      setWindowMode: async () => {},
      setOpacity: async () => {},
      togglePause: async () => {},
      seek: async () => {},
      close: async () => {},
      on: (event, cb) => {
        let set = rpcListeners.get(event);
        if (!set) {
          set = new Set();
          rpcListeners.set(event, set);
        }
        set.add(cb as (ev: never) => void);
        return () => set?.delete(cb as (ev: never) => void);
      },
    };

    const controller = createBackgroundController({
      chromeApi,
      rpcClient,
      reconnectDelaysMs: options?.reconnectDelaysMs,
      maxReconnectWindowMs: options?.maxReconnectWindowMs,
      now: () => clock,
    });
    controller.registerListeners();

    const emitRpc = (event: string, payload: unknown) => {
      for (const cb of rpcListeners.get(event) ?? []) {
        (cb as (ev: unknown) => void)(payload);
      }
    };

    return {
      controller,
      tabsMap,
      sentMessages,
      executeScriptCalls,
      sessionData: sessionStorage.data,
      localData: localStorage.data,
      pbState,
      emitRpc,
      emitTabRemoved: (tabId: number) => {
        for (const fn of onRemovedListeners) fn(tabId);
      },
      advanceClock: (ms: number) => {
        clock += ms;
      },
      setConnected: (next: boolean) => {
        connected = next;
      },
      setAvailable: (next: boolean) => {
        available = next;
      },
      getConnectCalls: () => connectCalls,
    };
  }

  it('persists session in storage.session/local, hydrates across SW restart with 24h expiry, and runs bounded reconnect backoff', async () => {
    const first = createYouTubeSyncHarness({
      tabs: [
        {
          id: 10,
          url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
          title: 'Rick Astley',
          active: true,
        },
      ],
    });
    await first.controller.ready;

    const popRes = await first.controller.handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
        startTimeSec: 42,
      },
      { id: 10, url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ' } as chrome.tabs.Tab,
      0,
    );
    assert.equal(popRes.ok, true);
    const saved = first.sessionData.get('floatplay:activeSession') as ActivePopOutSession;
    assert.equal(saved.youtubeVideoId, 'dQw4w9WgXcQ');
    assert.equal(saved.lastKnownTimePosSec, 42);
    assert.equal(saved.tabId, 10);

    // Simulated SW restart: hydrate from persisted storage.session while RPC starts disconnected
    const restarted = createYouTubeSyncHarness({
      tabs: [
        {
          id: 10,
          url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
          active: true,
        },
      ],
      sessionInitial: { 'floatplay:activeSession': saved },
      initialConnected: false,
      connectFailuresRemaining: 1,
      reconnectDelaysMs: [10, 15],
      maxReconnectWindowMs: 5_000,
    });
    await restarted.controller.ready;
    assert.equal(restarted.controller.getActiveSession()?.youtubeVideoId, 'dQw4w9WgXcQ');

    // First reconnect attempt fails, second succeeds
    await flushAsync(60);
    assert.ok(restarted.getConnectCalls() >= 2);

    // Expired session (>24h old) is discarded on startup
    const expiredSession: ActivePopOutSession = {
      ...saved,
      updatedAtMs: 1_000,
    };
    const expiredHarness = createYouTubeSyncHarness({
      sessionInitial: { 'floatplay:activeSession': expiredSession },
      clockStart: 1_000 + 24 * 60 * 60 * 1000 + 5_000,
      initialConnected: false,
    });
    await expiredHarness.controller.ready;
    assert.equal(expiredHarness.controller.getActiveSession(), null);
    assert.equal(expiredHarness.sessionData.has('floatplay:activeSession'), false);

    // Fallback to storage.local when storage.session is undefined
    const localOnly = createYouTubeSyncHarness({
      tabs: [
        {
          id: 15,
          url: 'https://www.youtube.com/watch?v=localVid1',
          active: true,
        },
      ],
      omitSessionStorage: true,
    });
    await localOnly.controller.ready;
    await localOnly.controller.handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: 'https://www.youtube.com/watch?v=localVid1',
        startTimeSec: 15,
      },
      { id: 15, url: 'https://www.youtube.com/watch?v=localVid1' } as chrome.tabs.Tab,
    );
    const savedLocal = localOnly.localData.get('floatplay:activeSession') as ActivePopOutSession;
    assert.equal(savedLocal.youtubeVideoId, 'localVid1');
  });

  it('tracks timePos without mid-playback or pause syncs, flushes on close/disconnect with dedup, and keeps session alive across disconnect', async () => {
    const h = createYouTubeSyncHarness({
      tabs: [
        {
          id: 10,
          url: 'https://www.youtube.com/watch?v=ytThrottle1',
          active: true,
        },
      ],
      reconnectDelaysMs: [15, 30],
      clockStart: 50_000,
    });
    await h.controller.ready;
    await h.controller.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=ytThrottle1' },
      { id: 10, url: 'https://www.youtube.com/watch?v=ytThrottle1' } as chrome.tabs.Tab,
    );

    // 1. Multiple timePos updates (>10s apart, >5s delta) update lastKnownTimePosSec with zero mid-playback syncs
    h.emitRpc('timePos', { type: 'timePos', timePosSec: 12 });
    await flushAsync();
    assert.equal(h.controller.getActiveSession()?.lastKnownTimePosSec, 12);
    assert.equal(h.executeScriptCalls.length, 0);

    h.advanceClock(3_000);
    h.emitRpc('timePos', { type: 'timePos', timePosSec: 25 });
    await flushAsync();
    assert.equal(h.controller.getActiveSession()?.lastKnownTimePosSec, 25);
    assert.equal(h.executeScriptCalls.length, 0);

    h.advanceClock(15_000);
    h.emitRpc('timePos', { type: 'timePos', timePosSec: 36 });
    await flushAsync();
    assert.equal(h.controller.getActiveSession()?.lastKnownTimePosSec, 36);
    assert.equal(h.executeScriptCalls.length, 0);

    // 2. paused: true does NOT trigger a mid-playback sync/flush
    h.advanceClock(2_000);
    h.emitRpc('paused', { type: 'paused', paused: true });
    await flushAsync();
    assert.equal(h.executeScriptCalls.length, 0);

    // 3. disconnected flushes the exact latest lastKnownTimePosSec (36) and retains activeSession
    h.setConnected(false);
    h.emitRpc('disconnected', { type: 'disconnected', code: 1006 });
    await flushAsync();
    assert.equal(h.executeScriptCalls.length, 1);
    assert.deepEqual(h.executeScriptCalls[0]?.args, ['ytThrottle1', 36, true]);
    assert.equal(h.controller.getActiveSession()?.youtubeVideoId, 'ytThrottle1');

    // 4. Second disconnect within < 2s delta of lastFlushedTimePosSec dedups redundant flush
    h.emitRpc('timePos', { type: 'timePos', timePosSec: 36.8 });
    h.emitRpc('disconnected', { type: 'disconnected', code: 1006 });
    await flushAsync();
    assert.equal(h.executeScriptCalls.length, 1);

    // 5. Reconnects, receives new timePos >= 2s away, then disconnects -> flushes again
    await flushAsync(40);
    assert.ok(h.getConnectCalls() >= 1);
    h.emitRpc('timePos', { type: 'timePos', timePosSec: 52 });
    await flushAsync();
    assert.equal(h.executeScriptCalls.length, 1);
    h.setConnected(false);
    h.emitRpc('disconnected', { type: 'disconnected', code: 1006 });
    await flushAsync();
    const lastCall = h.executeScriptCalls[h.executeScriptCalls.length - 1];
    assert.deepEqual(lastCall?.args, ['ytThrottle1', 52, true]);
  });

  it('tolerates proxy/googlevideo RPC URLs, flushes on state idle or media switch, and skips closed mismatch', async () => {
    const h = createYouTubeSyncHarness({
      tabs: [
        { id: 10, url: 'https://www.youtube.com/watch?v=ytVidA', active: true },
        { id: 20, url: 'https://www.youtube.com/watch?v=ytVidB', active: false },
      ],
    });
    await h.controller.ready;

    // 1. Ephemeral proxy state + googlevideo closed URL + closed(0.0) fallback to lastKnownTimePosSec
    await h.controller.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=ytVidA' },
      { id: 10, url: 'https://www.youtube.com/watch?v=ytVidA' } as chrome.tabs.Tab,
    );
    h.emitRpc('state', {
      type: 'state',
      state: {
        ...createInitialPlaybackState(),
        idle: false,
        timePosSec: 95,
        media: { url: 'http://127.0.0.1:21470/v1/proxy/stream/abc' },
      },
    });
    h.emitRpc('closed', {
      type: 'closed',
      lastTimePosSec: 0,
      url: 'https://rr1---sn.googlevideo.com/videoplayback?expire=999',
    });
    await flushAsync();
    assert.equal(h.executeScriptCalls.length, 1);
    assert.deepEqual(h.executeScriptCalls[0]?.args, ['ytVidA', 95, true]);
    assert.equal(h.controller.getActiveSession(), null);

    // 2. Media switch via state -> flushes old session and clears it
    await h.controller.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=ytVidA', startTimeSec: 10 },
      { id: 10, url: 'https://www.youtube.com/watch?v=ytVidA' } as chrome.tabs.Tab,
    );
    h.emitRpc('timePos', { type: 'timePos', timePosSec: 140 });
    await flushAsync();
    h.emitRpc('state', {
      type: 'state',
      state: {
        ...createInitialPlaybackState(),
        idle: false,
        timePosSec: 3,
        media: { url: 'https://www.youtube.com/watch?v=ytVidB' },
      },
    });
    await flushAsync();
    const switchFlush = h.executeScriptCalls[h.executeScriptCalls.length - 1];
    assert.deepEqual(switchFlush?.args, ['ytVidA', 140, true]);
    assert.equal(h.controller.getActiveSession(), null);

    // 3. closed carrying a mismatched YouTube video ID skips sync and leaves activeSession intact
    const callsBeforeMismatch = h.executeScriptCalls.length;
    await h.controller.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=ytVidA', startTimeSec: 20 },
      { id: 10, url: 'https://www.youtube.com/watch?v=ytVidA' } as chrome.tabs.Tab,
    );
    h.emitRpc('closed', {
      type: 'closed',
      lastTimePosSec: 88,
      url: 'https://www.youtube.com/watch?v=ytVidB',
    });
    await flushAsync();
    assert.equal(h.executeScriptCalls.length, callsBeforeMismatch);
    assert.equal(h.controller.getActiveSession()?.youtubeVideoId, 'ytVidA');
  });

  it('recovers across YouTube SPA navigation/closed source tab, preserves frameId, and falls back to tabs.sendMessage', async () => {
    // 1. Source tab 10 navigates SPA to vidBravo2, while active tab 20 still holds /shorts/vidAlpha1
    const h = createYouTubeSyncHarness({
      tabs: [
        { id: 10, url: 'https://www.youtube.com/watch?v=vidAlpha1', active: false, lastAccessed: 100 },
        { id: 20, url: 'https://www.youtube.com/shorts/vidAlpha1', active: true, lastAccessed: 200 },
      ],
    });
    await h.controller.ready;
    await h.controller.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=vidAlpha1' },
      { id: 10, url: 'https://www.youtube.com/watch?v=vidAlpha1' } as chrome.tabs.Tab,
      0,
    );
    // Simulate in-tab SPA navigation away from vidAlpha1 before closing PiP
    h.tabsMap.set(10, { id: 10, url: 'https://www.youtube.com/watch?v=vidBravo2' });

    h.emitRpc('closed', {
      type: 'closed',
      lastTimePosSec: 77,
      url: 'https://www.youtube.com/watch?v=vidAlpha1',
    });
    await flushAsync();
    assert.equal(h.executeScriptCalls.length, 1);
    assert.equal(h.executeScriptCalls[0]?.target.tabId, 20);
    assert.deepEqual(h.executeScriptCalls[0]?.args, ['vidAlpha1', 77, true]);

    // If no open tab has vidAlpha1, sync does not seek tab 10 (vidBravo2)
    h.tabsMap.delete(20);
    await h.controller.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=vidAlpha1' },
      { id: 10, url: 'https://www.youtube.com/watch?v=vidAlpha1' } as chrome.tabs.Tab,
      0,
    );
    h.tabsMap.set(10, { id: 10, url: 'https://www.youtube.com/watch?v=vidBravo2' });
    const countBeforeMissing = h.executeScriptCalls.length;
    h.emitRpc('closed', {
      type: 'closed',
      lastTimePosSec: 89,
      url: 'https://www.youtube.com/watch?v=vidAlpha1',
    });
    await flushAsync();
    assert.equal(h.executeScriptCalls.length, countBeforeMissing);

    // 2. When source tab closes, YouTube session stays alive until user reopens matching tab
    const closedTabHarness = createYouTubeSyncHarness({
      tabs: [{ id: 10, url: 'https://www.youtube.com/watch?v=vidReopen', active: true }],
    });
    await closedTabHarness.controller.ready;
    await closedTabHarness.controller.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=vidReopen' },
      { id: 10, url: 'https://www.youtube.com/watch?v=vidReopen' } as chrome.tabs.Tab,
    );
    closedTabHarness.tabsMap.delete(10);
    closedTabHarness.emitTabRemoved(10);
    await flushAsync();
    assert.equal(closedTabHarness.controller.getActiveSession()?.youtubeVideoId, 'vidReopen');
    assert.equal(closedTabHarness.controller.getActiveSession()?.tabId, undefined);

    closedTabHarness.tabsMap.set(33, {
      id: 33,
      url: 'https://www.youtube.com/watch?v=vidReopen',
      active: true,
    });
    closedTabHarness.emitRpc('closed', {
      type: 'closed',
      lastTimePosSec: 123,
      url: 'https://www.youtube.com/watch?v=vidReopen',
    });
    await flushAsync();
    assert.equal(closedTabHarness.executeScriptCalls.length, 1);
    assert.equal(closedTabHarness.executeScriptCalls[0]?.target.tabId, 33);

    // 3. Embed subframe preserves frameId and falls back to tabs.sendMessage if executeScript fails
    const fallbackHarness = createYouTubeSyncHarness({
      tabs: [{ id: 44, url: 'https://docs.example.com/lesson', active: true }],
      scriptingError: new Error('MAIN world blocked'),
    });
    await fallbackHarness.controller.ready;
    await fallbackHarness.controller.handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: 'https://www.youtube.com/embed/embedVid9',
      },
      { id: 44, url: 'https://docs.example.com/lesson' } as chrome.tabs.Tab,
      7,
    );
    fallbackHarness.emitRpc('closed', {
      type: 'closed',
      lastTimePosSec: 55,
      url: 'https://www.youtube.com/watch?v=embedVid9',
    });
    await flushAsync();
    assert.equal(fallbackHarness.executeScriptCalls.length, 1);
    assert.deepEqual(fallbackHarness.executeScriptCalls[0]?.target, { tabId: 44, frameIds: [7] });
    const syncMsg = fallbackHarness.sentMessages.find(
      (m) => (m.message as { type?: string }).type === 'floatplay:syncTime',
    );
    assert.ok(syncMsg);
    assert.equal(syncMsg.frameId, 7);
    assert.equal((syncMsg.message as { timePosSec: number }).timePosSec, 55);
  });

  it('videoDetector floatplay:syncTime guards against URL mismatch, active ads, playing video, and unready elements', async () => {
    const prevGlobals = {
      window: globalThis.window,
      document: globalThis.document,
      chrome: (globalThis as { chrome?: unknown }).chrome,
      HTMLVideoElement: (globalThis as { HTMLVideoElement?: unknown }).HTMLVideoElement,
      Element: (globalThis as { Element?: unknown }).Element,
      MutationObserver: (globalThis as { MutationObserver?: unknown }).MutationObserver,
    };

    class MockElement {}
    class MockHTMLVideoElement extends MockElement {}
    class MockMutationObserver {
      observe() {}
      disconnect() {}
    }

    const listeners: Array<
      (msg: unknown, sender: unknown, sendResponse: (res?: unknown) => void) => boolean
    > = [];
    let adShowing = false;
    const mockPlayer = {
      classList: { contains: (c: string) => adShowing && c === 'ad-showing' },
    };
    const videoEl = Object.assign(new MockHTMLVideoElement(), {
      isConnected: true,
      currentSrc: 'https://www.youtube.com/watch?v=ytDet1',
      src: 'https://www.youtube.com/watch?v=ytDet1',
      currentTime: 5,
      duration: 100,
      readyState: 4,
      paused: true,
      ended: false,
      videoWidth: 1280,
      videoHeight: 720,
      ownerDocument: { URL: 'https://www.youtube.com/watch?v=ytDet1' },
      getAttribute: () => null,
      querySelectorAll: () => [],
      setAttribute() {},
      removeAttribute() {},
      pause() {
        this.paused = true;
      },
      getBoundingClientRect: () => ({ left: 0, top: 0, width: 800, height: 450, right: 800, bottom: 450 }),
    });

    const makeNode = () => {
      const node: Record<string, unknown> = {
        style: {} as Record<string, unknown>,
        children: [] as unknown[],
        setAttribute() {},
        addEventListener() {},
        appendChild(child: unknown) {
          (this.children as unknown[]).push(child);
        },
        append(...items: unknown[]) {
          (this.children as unknown[]).push(...items);
        },
        attachShadow() {
          return {
            children: [] as unknown[],
            append(...items: unknown[]) {
              this.children.push(...items);
            },
          };
        },
      };
      return node;
    };
    const bodyNode = makeNode();

    try {
      (globalThis as Record<string, unknown>).Element = MockElement;
      (globalThis as Record<string, unknown>).HTMLVideoElement = MockHTMLVideoElement;
      (globalThis as Record<string, unknown>).MutationObserver = MockMutationObserver;
      (globalThis as Record<string, unknown>).window = {
        location: {
          hostname: 'www.youtube.com',
          href: 'https://www.youtube.com/watch?v=ytDet1',
        },
        innerWidth: 1280,
        innerHeight: 720,
        addEventListener: () => {},
        getComputedStyle: () => ({ display: 'block', visibility: 'visible', opacity: '1' }),
      };
      (globalThis as Record<string, unknown>).document = {
        hidden: false,
        title: 'YouTube Guard Test',
        URL: 'https://www.youtube.com/watch?v=ytDet1',
        body: bodyNode,
        documentElement: bodyNode,
        createElement: () => makeNode(),
        createElementNS: () => makeNode(),
        getElementById: (id: string) => (id === 'movie_player' ? mockPlayer : null),
        querySelector: (sel: string) => (sel === 'video' ? videoEl : null),
        querySelectorAll: (sel: string) => (sel === 'video' ? [videoEl] : []),
        addEventListener: () => {},
      };
      (globalThis as Record<string, unknown>).chrome = {
        runtime: {
          onMessage: {
            addListener: (fn: (typeof listeners)[number]) => listeners.push(fn),
          },
          sendMessage: async () => ({}),
        },
        storage: {
          local: { get: async () => ({ extensionEnabled: true }) },
          onChanged: { addListener: () => {} },
        },
      };

      const suffix = `?detectorSyncGuard=${Date.now()}`;
      await import(`../src/content/videoDetector.ts${suffix}`);
      const onMessage = listeners[listeners.length - 1]!;

      const callSync = (msg: Record<string, unknown>) => {
        let result: unknown;
        onMessage({ type: 'floatplay:syncTime', ...msg }, {}, (res) => {
          result = res;
        });
        return result;
      };

      // Rejects URL mismatch
      assert.deepEqual(
        callSync({ timePosSec: 40, url: 'https://www.youtube.com/watch?v=otherVid' }),
        { ok: true, synced: false },
      );
      assert.equal(videoEl.currentTime, 5);

      // Rejects active ad
      adShowing = true;
      assert.deepEqual(
        callSync({ timePosSec: 40, url: 'https://www.youtube.com/watch?v=ytDet1' }),
        { ok: true, synced: false },
      );
      adShowing = false;

      // Rejects actively playing video
      videoEl.paused = false;
      assert.deepEqual(
        callSync({ timePosSec: 40, url: 'https://www.youtube.com/watch?v=ytDet1' }),
        { ok: true, synced: false },
      );
      videoEl.paused = true;

      // Rejects readyState === 0
      videoEl.readyState = 0;
      assert.deepEqual(
        callSync({ timePosSec: 40, url: 'https://www.youtube.com/watch?v=ytDet1' }),
        { ok: true, synced: false },
      );
      videoEl.readyState = 4;

      // Clamps to duration - 0.5 when synced validly
      assert.deepEqual(
        callSync({ timePosSec: 150, url: 'https://www.youtube.com/watch?v=ytDet1' }),
        { ok: true, synced: true },
      );
      assert.equal(videoEl.currentTime, 99.5);
    } finally {
      (globalThis as Record<string, unknown>).window = prevGlobals.window;
      (globalThis as Record<string, unknown>).document = prevGlobals.document;
      (globalThis as Record<string, unknown>).chrome = prevGlobals.chrome;
      (globalThis as Record<string, unknown>).HTMLVideoElement = prevGlobals.HTMLVideoElement;
      (globalThis as Record<string, unknown>).Element = prevGlobals.Element;
      (globalThis as Record<string, unknown>).MutationObserver = prevGlobals.MutationObserver;
    }
  });

  it('preserves new activeSession during A -> B pop-out switch against closed(A), stale state(idle/A), and non-wake open failures', async () => {
    const openResolvers: Array<() => void> = [];
    let openShouldReject = false;
    const h = createYouTubeSyncHarness({
      tabs: [
        { id: 10, url: 'https://www.youtube.com/watch?v=vidSwitchA', active: false },
        { id: 20, url: 'https://www.youtube.com/watch?v=vidSwitchB', active: true },
        { id: 30, url: 'https://cdn.example.com/movie-a.mkv', active: false },
        { id: 40, url: 'https://cdn.example.com/movie-b.mkv', active: true },
      ],
      onOpen: async (payload) => {
        if (openShouldReject) {
          throw new Error('Rejected by RPC');
        }
        if (payload.url.includes('vidSwitchB')) {
          await new Promise<void>((resolve) => {
            openResolvers.push(resolve);
          });
        }
      },
    });
    await h.controller.ready;

    // 1. Start playing YouTube A with stored progress 42s
    await h.controller.handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: 'https://www.youtube.com/watch?v=vidSwitchA',
        startTimeSec: 42,
      },
      { id: 10, url: 'https://www.youtube.com/watch?v=vidSwitchA' } as chrome.tabs.Tab,
    );

    // 2. Begin switching to YouTube B (startTimeSec: 10) while open(B) stays in-flight
    const popBPromise = h.controller.handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: 'https://www.youtube.com/watch?v=vidSwitchB',
        startTimeSec: 10,
      },
      { id: 20, url: 'https://www.youtube.com/watch?v=vidSwitchB' } as chrome.tabs.Tab,
    );
    await flushAsync();
    assert.equal(openResolvers.length, 1, 'open(B) should be in-flight');

    // Emit stale closed(A) with newer time 50s, stale state(idle), stale state(A), and stale timePos(A)
    h.emitRpc('closed', {
      type: 'closed',
      lastTimePosSec: 50,
      url: 'https://www.youtube.com/watch?v=vidSwitchA',
    });
    h.emitRpc('state', {
      type: 'state',
      state: { ...createInitialPlaybackState(), idle: true },
    });
    h.emitRpc('state', {
      type: 'state',
      state: {
        ...createInitialPlaybackState(),
        idle: false,
        timePosSec: 50,
        media: { url: 'https://www.youtube.com/watch?v=vidSwitchA' },
      },
    });
    h.emitRpc('timePos', { type: 'timePos', timePosSec: 50 });

    openResolvers.shift()!();
    const popBRes = await popBPromise;
    assert.equal(popBRes.ok, true);
    await flushAsync();

    // Verify B was preserved (never cleared or overwritten with A's 50s) and B was not flushed during switch
    const activeAfterSwitch = h.controller.getActiveSession();
    assert.equal(activeAfterSwitch?.youtubeVideoId, 'vidSwitchB');
    assert.equal(activeAfterSwitch?.lastKnownTimePosSec, 10);
    assert.equal(
      h.executeScriptCalls.some((c) => c.args?.[0] === 'vidSwitchB'),
      false,
      'target B must not be spuriously flushed by stale switch events',
    );
    assert.equal(
      h.executeScriptCalls.some((c) => c.args?.[0] === 'vidSwitchA' && c.args?.[1] === 50),
      true,
      'replaced session A should receive updated closed(A) timestamp without clearing B',
    );

    // Subsequent progress + close for B syncs cleanly onto tab 20
    h.emitRpc('timePos', { type: 'timePos', timePosSec: 75 });
    await flushAsync();
    h.emitRpc('closed', {
      type: 'closed',
      lastTimePosSec: 78,
      url: 'https://www.youtube.com/watch?v=vidSwitchB',
    });
    await flushAsync();
    const finalB = h.executeScriptCalls[h.executeScriptCalls.length - 1];
    assert.equal(finalB?.target.tabId, 20);
    assert.deepEqual(finalB?.args, ['vidSwitchB', 78, true]);
    assert.equal(h.controller.getActiveSession(), null);

    // 3. Non-YouTube fast-path closed(A) while activeSession is non-YouTube B leaves B intact
    await h.controller.handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: 'https://cdn.example.com/movie-a.mkv',
        videoSrc: 'https://cdn.example.com/movie-a.mkv',
        startTimeSec: 25,
      },
      { id: 30, url: 'https://cdn.example.com/movie-a.mkv' } as chrome.tabs.Tab,
    );
    await h.controller.handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: 'https://cdn.example.com/movie-b.mkv',
        videoSrc: 'https://cdn.example.com/movie-b.mkv',
        startTimeSec: 5,
      },
      { id: 40, url: 'https://cdn.example.com/movie-b.mkv' } as chrome.tabs.Tab,
    );
    h.emitRpc('closed', {
      type: 'closed',
      lastTimePosSec: 32,
      url: 'https://cdn.example.com/movie-a.mkv',
    });
    await flushAsync();
    assert.equal(h.controller.getActiveSession()?.mediaUrl, 'https://cdn.example.com/movie-b.mkv');
    assert.equal(
      h.sentMessages.some(
        (m) =>
          m.tabId === 30 &&
          (m.message as { type?: string; timePosSec?: number }).type === 'floatplay:syncTime' &&
          (m.message as { timePosSec?: number }).timePosSec === 32,
      ),
      true,
      'non-YouTube prevSession A should receive closed(A) sync without clearing B',
    );
    assert.equal(
      h.sentMessages.some(
        (m) => m.tabId === 40 && (m.message as { type?: string }).type === 'floatplay:syncTime',
      ),
      false,
    );

    // 4. Non-wake open error clears unstarted nextSession instead of stranding it
    openShouldReject = true;
    const failedPop = await h.controller.handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: 'https://www.youtube.com/watch?v=vidFailed1',
        startTimeSec: 99,
      },
      { id: 20, url: 'https://www.youtube.com/watch?v=vidFailed1' } as chrome.tabs.Tab,
    );
    assert.equal(failedPop.ok, false);
    assert.equal(h.controller.getActiveSession(), null);
  });

  it('browserApi readStorageKeySafe supports Firefox Promise-only and Chrome callback-only storage and formatPipTimestamp formats times', async () => {
    const firefoxOnlyArea = {
      get: (keys: string | string[], cb?: (items: Record<string, unknown>) => void) => {
        if (cb !== undefined) {
          throw new Error('Firefox browser.storage.get rejects callback argument');
        }
        assert.equal(keys, 'extensionEnabled');
        return Promise.resolve({ extensionEnabled: false });
      },
    };
    assert.deepEqual(await readStorageKeySafe(firefoxOnlyArea, 'extensionEnabled'), {
      extensionEnabled: false,
    });

    const chromeCallbackArea = {
      get: (keys: string | string[], cb?: (items: Record<string, unknown>) => void) => {
        assert.equal(keys, 'extensionEnabled');
        cb?.({ extensionEnabled: true });
      },
    };
    assert.deepEqual(await readStorageKeySafe(chromeCallbackArea, 'extensionEnabled'), {
      extensionEnabled: true,
    });

    assert.equal(formatPipTimestamp(undefined), null);
    assert.equal(formatPipTimestamp(0), null);
    assert.equal(formatPipTimestamp(-5), null);
    assert.equal(formatPipTimestamp(65.9), '1:05');
    assert.equal(formatPipTimestamp(1099.4), '18:19');
    assert.equal(formatPipTimestamp(3723), '1:02:03');
  });

  it('background drives floatplay:pipOverlay across pop-out, timePos, close, idle, switch, disconnect, and returnToTab', async () => {
    let closeCalls = 0;
    const closeOptions: Array<{ exitApp?: boolean } | undefined> = [];
    const h = createYouTubeSyncHarness({
      tabs: [
        { id: 10, url: 'https://www.youtube.com/watch?v=pipVidA', active: true },
        { id: 20, url: 'https://www.youtube.com/watch?v=pipVidB', active: false },
      ],
    });
    const origClose = (h.controller as unknown as Record<string, unknown>);
    void origClose;
    // Spy on rpcClient.close using a custom harness with close counter.
    const sent: Array<{ tabId: number; message: Record<string, unknown> }> = [];
    const callOrder: string[] = [];
    const rpcListeners = new Map<string, Array<(ev: unknown) => void>>();
    const emit = (type: string, ev: unknown) => {
      for (const fn of rpcListeners.get(type) ?? []) fn(ev);
    };
    const memTabs = new Map<number, chrome.tabs.Tab>([
      [10, { id: 10, url: 'https://www.youtube.com/watch?v=pipVidA', active: true } as chrome.tabs.Tab],
      [20, { id: 20, url: 'https://www.youtube.com/watch?v=pipVidB', active: false } as chrome.tabs.Tab],
    ]);
    const base = createMockChromeApi({
      tabUrl: 'https://www.youtube.com/watch?v=pipVidA',
      tabTitle: 'PiP Video A',
    });
    let currentState: PlaybackState = {
      ...createInitialPlaybackState(),
      idle: false,
      media: { url: 'https://www.youtube.com/watch?v=pipVidA', sourceOrigin: 'youtube.com' },
      timePosSec: 145,
    };
    const sendMessageArgs: Array<unknown[]> = [];
    let failFrameIdOverlayOffOnce = false;
    const api: ChromeApiSubset = {
      ...base.chromeApi,
      tabs: {
        ...base.chromeApi.tabs,
        get: (async (id: number) => {
          const t = memTabs.get(id);
          if (!t) throw new Error('missing tab');
          return t;
        }) as unknown as ChromeApiSubset['tabs']['get'],
        query: (async () => [...memTabs.values()]) as unknown as ChromeApiSubset['tabs']['query'],
        sendMessage: (async (...args: unknown[]) => {
          sendMessageArgs.push(args);
          const [tabId, message, opts] = args as [number, unknown, { frameId?: number } | undefined];
          if (args.length >= 3 && opts === undefined) {
            throw new TypeError('Firefox rejects explicit undefined 3rd argument');
          }
          const rec = message as Record<string, unknown>;
          if (
            failFrameIdOverlayOffOnce &&
            rec.type === 'floatplay:pipOverlay' &&
            rec.active === false &&
            opts?.frameId !== undefined
          ) {
            failFrameIdOverlayOffOnce = false;
            throw new Error('Could not establish connection for frameId');
          }
          sent.push({ tabId, message: rec });
          if (rec.type === 'floatplay:pipOverlay') {
            callOrder.push(`overlay:${String(rec.active)}`);
          }
          return { ok: true };
        }) as unknown as ChromeApiSubset['tabs']['sendMessage'],
      },
      scripting: {
        executeScript: async () => {
          callOrder.push('syncScript');
          return [{ result: { ok: true, targetTime: 145, flushed: false } }];
        },
      },
    };
    let openGate: Promise<void> | null = null;
    let openError: Error | null = null;
    let rpcConnected = true;
    let rpcAvailable = true;
    const rpc: BackgroundRpcClient = {
      isConnected: () => rpcConnected,
      isAvailable: async () => rpcAvailable,
      connect: async () => {
        if (!rpcAvailable) {
          throw new Error('ECONNREFUSED');
        }
        rpcConnected = true;
      },
      getCachedState: () => currentState,
      getState: async () => currentState,
      open: async () => {
        if (openGate) {
          await openGate;
        }
        if (openError) {
          throw openError;
        }
      },
      close: async (opts) => {
        closeCalls += 1;
        closeOptions.push(opts);
        emit('closed', {
          type: 'closed',
          lastTimePosSec: currentState.timePosSec,
          url: currentState.media?.url,
        });
      },
      setModifiers: async () => {},
      resetModifiers: async () => {},
      setWindowMode: async () => {},
      setOpacity: async () => {},
      togglePause: async () => {},
      seek: async () => {},
      on: ((event: string, fn: (ev: unknown) => void) => {
        const list = rpcListeners.get(event) ?? [];
        list.push(fn);
        rpcListeners.set(event, list);
      }) as BackgroundRpcClient['on'],
    };
    const ctrl = createBackgroundController({
      chromeApi: api,
      rpcClient: rpc,
      now: (() => {
        let t = 1_000_000;
        return () => (t += 15_000);
      })(),
    });
    await ctrl.ready;

    // 1. Pop-out activates overlay immediately with opening: true before open() settles,
    //    then transitions to non-opening active: true once open() resolves.
    let releaseOpen!: () => void;
    openGate = new Promise<void>((resolve) => {
      releaseOpen = resolve;
    });
    const pendingPop = ctrl.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=pipVidA', startTimeSec: 10 },
      memTabs.get(10),
    );
    await flushAsync();
    assert.ok(
      sent.some(
        (m) =>
          m.tabId === 10 &&
          m.message.type === 'floatplay:pipOverlay' &&
          m.message.active === true &&
          m.message.opening === true,
      ),
      'popOut must immediately show opening overlay before open() settles',
    );
    sent.length = 0;
    releaseOpen();
    openGate = null;
    await pendingPop;
    await flushAsync();
    assert.ok(
      sent.some(
        (m) =>
          m.tabId === 10 &&
          m.message.type === 'floatplay:pipOverlay' &&
          m.message.active === true &&
          !m.message.opening,
      ),
      'popOut must update overlay to non-opening once open() resolves',
    );

    // 1b. Non-wake open() rejection clears the optimistic overlay immediately.
    sent.length = 0;
    openError = new Error('Stream unavailable');
    const rejectedPop = await ctrl.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=pipVidA', startTimeSec: 10 },
      memTabs.get(10),
    );
    openError = null;
    assert.equal(rejectedPop.ok, false);
    assert.ok(
      sent.some(
        (m) => m.tabId === 10 && m.message.type === 'floatplay:pipOverlay' && m.message.active === false,
      ),
      'failed popOut must clear optimistic overlay',
    );

    // 2. Re-pop and verify timePos updates lastKnownTimePosSec without mid-playback syncScript
    await ctrl.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=pipVidA', startTimeSec: 10 },
      memTabs.get(10),
    );
    await flushAsync();
    sent.length = 0;
    callOrder.length = 0;
    emit('timePos', { type: 'timePos', timePosSec: 42 });
    await flushAsync();
    assert.equal(ctrl.getActiveSession()?.lastKnownTimePosSec, 42);
    assert.equal(callOrder.includes('syncScript'), false, 'timePos must not trigger mid-playback syncScript');

    // 3. closed clears overlay BEFORE running syncYouTubePlayerInPage
    sent.length = 0;
    callOrder.length = 0;
    emit('closed', { type: 'closed', lastTimePosSec: 45, url: 'https://www.youtube.com/watch?v=pipVidA' });
    await flushAsync();
    assert.ok(
      sent.some((m) => m.tabId === 10 && m.message.type === 'floatplay:pipOverlay' && m.message.active === false),
      'closed must clear overlay',
    );
    const overlayOffIdx = callOrder.indexOf('overlay:false');
    const syncIdx = callOrder.indexOf('syncScript');
    assert.ok(overlayOffIdx >= 0 && syncIdx >= 0 && overlayOffIdx < syncIdx, 'overlay must clear before syncScript runs');

    // 3b. WAKE_TIMEOUT clears session & overlay cleanly (no floatplay:// dialog swallow),
    //     while ephemeral googlevideo.com state and first timePos tick confirm overlay during open().
    openError = Object.assign(new Error('Wake timeout'), { code: 'WAKE_TIMEOUT' });
    const wakeTimeoutRes = await ctrl.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=pipVidA', startTimeSec: 12 },
      memTabs.get(10),
    );
    openError = null;
    await flushAsync();
    assert.equal(wakeTimeoutRes.ok, false, 'WAKE_TIMEOUT must report failure without floatplay:// dialog workaround');
    assert.equal(ctrl.getActiveSession(), null, 'WAKE_TIMEOUT must clear activeSession');

    let releaseOpen3b!: () => void;
    openGate = new Promise<void>((resolve) => {
      releaseOpen3b = resolve;
    });
    const inFlight3b = ctrl.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=pipVidA', startTimeSec: 12 },
      memTabs.get(10),
    );
    await flushAsync();
    sent.length = 0;
    emit('state', {
      type: 'state',
      state: {
        ...createInitialPlaybackState(),
        idle: false,
        loading: false,
        media: { url: 'https://rr2---sn-abc.googlevideo.com/videoplayback?expire=9999' },
        timePosSec: 14,
      },
    });
    await flushAsync();
    assert.ok(
      sent.some(
        (m) =>
          m.tabId === 10 &&
          m.message.type === 'floatplay:pipOverlay' &&
          m.message.active === true &&
          !m.message.opening,
      ),
      'ephemeral googlevideo.com non-loading state must clear opening subtitle',
    );
    openGate = null;
    releaseOpen3b();
    await inFlight3b;

    let releaseOpen3bTime!: () => void;
    openGate = new Promise<void>((resolve) => {
      releaseOpen3bTime = resolve;
    });
    const inFlight3bTime = ctrl.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=pipVidA', startTimeSec: 15 },
      memTabs.get(10),
    );
    await flushAsync();
    sent.length = 0;
    emit('timePos', { type: 'timePos', timePosSec: 16 });
    await flushAsync();
    assert.ok(
      sent.some(
        (m) =>
          m.tabId === 10 &&
          m.message.type === 'floatplay:pipOverlay' &&
          m.message.active === true &&
          !m.message.opening &&
          m.message.timePosSec === undefined,
      ),
      'first timePos tick must confirm overlay out of opening state without a stale timestamp',
    );
    openGate = null;
    releaseOpen3bTime();
    await inFlight3bTime;

    // 3c. handlePipHeartbeat clears confirmed overlay immediately (staleGraceMs = 0) when FloatPlay is gone
    sent.length = 0;
    callOrder.length = 0;
    rpcConnected = false;
    rpcAvailable = false;
    const hbRes = await ctrl.handlePipHeartbeat(10);
    await flushAsync();
    assert.deepEqual(hbRes, { ok: true, active: false });
    assert.equal(ctrl.getActiveSession(), null);
    assert.ok(
      sent.some((m) => m.tabId === 10 && m.message.type === 'floatplay:pipOverlay' && m.message.active === false),
      'heartbeat must clear stale overlay when FloatPlay is gone',
    );
    assert.ok(callOrder.includes('syncScript'), 'heartbeat must flush lastKnownTimePosSec');
    rpcConnected = true;
    rpcAvailable = true;

    // 3d. handlePipHeartbeat clears overlay when connected with idle: true cached state
    await ctrl.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=pipVidA', startTimeSec: 30 },
      memTabs.get(10),
    );
    await flushAsync();
    sent.length = 0;
    currentState = createInitialPlaybackState();
    const hbIdleRes = await ctrl.handlePipHeartbeat(10);
    await flushAsync();
    assert.deepEqual(hbIdleRes, { ok: true, active: false });
    assert.equal(ctrl.getActiveSession(), null);
    assert.ok(
      sent.some((m) => m.tabId === 10 && m.message.type === 'floatplay:pipOverlay' && m.message.active === false),
      'heartbeat must clear overlay when cached RPC state is idle',
    );

    // 3e. sendPipOverlayToSession uses 2-arg sendMessage when frameId is undefined and falls back
    //     to tab-wide 2-arg send when frameId-targeted active: false throws.
    sendMessageArgs.length = 0;
    await ctrl.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=pipVidA', startTimeSec: 35 },
      memTabs.get(10),
      5,
    );
    await flushAsync();
    sent.length = 0;
    failFrameIdOverlayOffOnce = true;
    emit('closed', { type: 'closed', lastTimePosSec: 38, url: 'https://www.youtube.com/watch?v=pipVidA' });
    await flushAsync();
    assert.ok(
      sent.some((m) => m.tabId === 10 && m.message.type === 'floatplay:pipOverlay' && m.message.active === false),
      'overlay close must fall back to tab-wide 2-arg sendMessage when frameId send fails',
    );
    assert.ok(
      sendMessageArgs.every((a) => a.length === 2 || a[2] !== undefined),
      'tabs.sendMessage must never pass explicit undefined as 3rd argument',
    );

    // 4. idle clears overlay
    await ctrl.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=pipVidA', startTimeSec: 50 },
      memTabs.get(10),
    );
    sent.length = 0;
    emit('state', { type: 'state', state: createInitialPlaybackState() });
    await flushAsync();
    assert.ok(
      sent.some((m) => m.tabId === 10 && m.message.type === 'floatplay:pipOverlay' && m.message.active === false),
      'idle state must clear overlay',
    );

    // 5. switching video (state mismatch) clears overlay
    await ctrl.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=pipVidA', startTimeSec: 60 },
      memTabs.get(10),
    );
    sent.length = 0;
    emit('state', {
      type: 'state',
      state: {
        ...createInitialPlaybackState(),
        idle: false,
        media: { url: 'https://www.youtube.com/watch?v=pipVidB', sourceOrigin: 'youtube.com' },
        timePosSec: 3,
      },
    });
    await flushAsync();
    assert.ok(
      sent.some((m) => m.tabId === 10 && m.message.type === 'floatplay:pipOverlay' && m.message.active === false),
      'mismatched media state must clear overlay',
    );

    // 6. disconnected clears overlay
    await ctrl.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=pipVidA', startTimeSec: 70 },
      memTabs.get(10),
    );
    sent.length = 0;
    emit('disconnected', { type: 'disconnected' });
    await flushAsync();
    assert.ok(
      sent.some((m) => m.tabId === 10 && m.message.type === 'floatplay:pipOverlay' && m.message.active === false),
      'disconnected must clear overlay',
    );

    // 7. handleReturnToTab reconnects if disconnected, unloads media without exitApp, avoids
    //    racing muted watchtime flush from closed event, clears overlay with resumeInTab: true & freshest time
    await ctrl.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=pipVidA', startTimeSec: 80 },
      memTabs.get(10),
    );
    sent.length = 0;
    callOrder.length = 0;
    closeCalls = 0;
    closeOptions.length = 0;
    rpcConnected = false;
    rpcAvailable = true;
    currentState = {
      ...createInitialPlaybackState(),
      idle: false,
      media: { url: 'https://www.youtube.com/watch?v=pipVidA', sourceOrigin: 'youtube.com' },
      timePosSec: 145,
    };
    const ret = await ctrl.handleReturnToTab(memTabs.get(10));
    await flushAsync();
    assert.equal(ret.ok, true);
    assert.equal(rpcConnected, true, 'returnToTab must reconnect when disconnected');
    assert.equal(closeCalls, 1);
    assert.equal(closeOptions[0], undefined);
    assert.equal(
      callOrder.filter((e) => e === 'syncScript').length,
      1,
      'returnToTab must not trigger a duplicate syncScript from closed event during media close',
    );
    assert.equal(ctrl.getActiveSession(), null);
    assert.ok(
      sent.some(
        (m) =>
          m.tabId === 10 &&
          m.message.type === 'floatplay:pipOverlay' &&
          m.message.active === false &&
          m.message.resumeInTab === true &&
          m.message.timePosSec === 145,
      ),
      'returnToTab must clear overlay with resumeInTab and freshest timestamp',
    );

    // 8. Popping out Video B restores Video A's tab even if A had no flush needed
    sent.length = 0;
    await ctrl.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=pipVidA', startTimeSec: 20 },
      memTabs.get(10),
    );
    await ctrl.handlePopOut(
      { type: 'floatplay:popOut', pageUrl: 'https://www.youtube.com/watch?v=pipVidB', startTimeSec: 0 },
      memTabs.get(20),
    );
    await flushAsync();
    assert.ok(
      sent.some((m) => m.tabId === 10 && m.message.type === 'floatplay:pipOverlay' && m.message.active === false),
      'switching pop-out A -> B must restore tab A overlay',
    );
    void h;
  });

  it('videoDetector shows Playing in FloatPlay overlay, updates time, ignores mismatch, restores on inactive/resumeInTab, and handles Return to tab click', async () => {
    const prevGlobals = {
      window: globalThis.window,
      document: globalThis.document,
      chrome: (globalThis as { chrome?: unknown }).chrome,
      browser: (globalThis as { browser?: unknown }).browser,
      HTMLVideoElement: (globalThis as { HTMLVideoElement?: unknown }).HTMLVideoElement,
      Element: (globalThis as { Element?: unknown }).Element,
      MutationObserver: (globalThis as { MutationObserver?: unknown }).MutationObserver,
    };
    const origNavDescriptor = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
    const docListeners = new Map<string, Array<(ev: unknown) => void>>();

    class MockElement {}
    class MockHTMLVideoElement extends MockElement {}
    class MockMutationObserver {
      observe() {}
      disconnect() {}
    }

    const listeners: Array<
      (msg: unknown, sender: unknown, sendResponse: (res?: unknown) => void) => boolean
    > = [];
    const sentRuntime: unknown[] = [];
    let playCalls = 0;
    const popOutReply: Record<string, unknown> = { ok: true };
    let popOutGate: Promise<Record<string, unknown>> | null = null;

    interface MockNode {
      tagName: string;
      href?: string;
      src?: string;
      style: Record<string, unknown>;
      dataset: Record<string, string>;
      attrs: Record<string, string>;
      children: MockNode[];
      parentElement: MockNode | null;
      textContent: string;
      className: string;
      classList: { contains: (c: string) => boolean };
      listeners: Map<string, Array<(ev?: unknown) => void>>;
      shadowRoot?: { children: MockNode[]; append: (...items: MockNode[]) => void };
      setAttribute: (k: string, v: string) => void;
      getAttribute: (k: string) => string | null;
      addEventListener: (name: string, fn: (ev?: unknown) => void) => void;
      dispatch: (name: string) => void;
      click: () => void;
      appendChild: (child: MockNode) => MockNode;
      append: (...items: MockNode[]) => void;
      removeChild: (child: MockNode) => void;
      remove: () => void;
      contains: (node: unknown) => boolean;
      attachShadow: () => { children: MockNode[]; append: (...items: MockNode[]) => void };
    }

    const createdNodes: MockNode[] = [];
    const makeNode = (tagName = 'div'): MockNode => {
      const node: MockNode = {
        tagName,
        style: { cssText: '', display: '', visibility: '' },
        dataset: {},
        attrs: {},
        children: [],
        parentElement: null,
        textContent: '',
        className: '',
        classList: { contains: () => false },
        listeners: new Map(),
        setAttribute(k, v) {
          this.attrs[k] = v;
        },
        getAttribute(k) {
          return this.attrs[k] ?? null;
        },
        addEventListener(name, fn) {
          const list = this.listeners.get(name) ?? [];
          list.push(fn);
          this.listeners.set(name, list);
        },
        dispatch(name) {
          for (const fn of this.listeners.get(name) ?? []) {
            fn({ preventDefault() {}, stopPropagation() {} });
          }
        },
        click() {
          this.dispatch('click');
        },
        appendChild(child) {
          child.parentElement = this;
          this.children.push(child);
          return child;
        },
        append(...items) {
          for (const item of items) {
            item.parentElement = this;
            this.children.push(item);
          }
        },
        removeChild(child) {
          this.children = this.children.filter((c) => c !== child);
          child.parentElement = null;
        },
        remove() {
          this.parentElement?.removeChild(this);
        },
        contains(target) {
          if (target === this) return true;
          return this.children.some((c) => c.contains(target));
        },
        attachShadow() {
          const shadow = {
            children: [] as MockNode[],
            append: (...items: MockNode[]) => {
              shadow.children.push(...items);
            },
          };
          this.shadowRoot = shadow;
          return shadow;
        },
      };
      createdNodes.push(node);
      return node;
    };

    const docHead = makeNode('head');
    const docRoot = makeNode('body');
    const moviePlayer = makeNode('div');
    docRoot.appendChild(moviePlayer);
    const videoEl = Object.assign(new MockHTMLVideoElement(), {
      isConnected: true,
      parentElement: moviePlayer,
      style: { visibility: 'visible' } as Record<string, string>,
      currentSrc: 'https://www.youtube.com/watch?v=ovVid1',
      src: 'https://www.youtube.com/watch?v=ovVid1',
      currentTime: 5,
      duration: 240,
      readyState: 4,
      paused: false,
      ended: false,
      videoWidth: 1280,
      videoHeight: 720,
      ownerDocument: { URL: 'https://www.youtube.com/watch?v=ovVid1' },
      getAttribute: () => null,
      querySelectorAll: () => [],
      setAttribute() {},
      removeAttribute() {},
      pause() {
        this.paused = true;
      },
      play() {
        this.paused = false;
        playCalls += 1;
        return Promise.resolve();
      },
      getBoundingClientRect: () => ({ left: 0, top: 0, width: 800, height: 450, right: 800, bottom: 450 }),
    });
    moviePlayer.children.push(videoEl as unknown as MockNode);

    const findByAttr = (root: MockNode, attr: string, val: string): MockNode | null => {
      if (root.attrs[attr] === val) return root;
      for (const child of root.children) {
        if (child && typeof child === 'object' && 'attrs' in child) {
          const hit = findByAttr(child, attr, val);
          if (hit) return hit;
        }
      }
      return null;
    };
    const findByClass = (root: MockNode, cls: string): MockNode | null => {
      if (root.className === cls) return root;
      for (const child of root.children) {
        if (child && typeof child === 'object' && 'className' in child) {
          const hit = findByClass(child, cls);
          if (hit) return hit;
        }
      }
      return null;
    };

    try {
      (globalThis as Record<string, unknown>).Element = MockElement;
      (globalThis as Record<string, unknown>).HTMLVideoElement = MockHTMLVideoElement;
      (globalThis as Record<string, unknown>).MutationObserver = MockMutationObserver;
      (globalThis as Record<string, unknown>).window = {
        location: {
          hostname: 'www.youtube.com',
          href: 'https://www.youtube.com/watch?v=ovVid1',
        },
        innerWidth: 1280,
        innerHeight: 720,
        addEventListener: () => {},
        getComputedStyle: () => ({ display: 'block', visibility: 'visible', opacity: '1', position: 'relative' }),
      };
      Object.defineProperty(globalThis, 'navigator', {
        configurable: true,
        value: { userActivation: { isActive: true } },
      });
      (globalThis as Record<string, unknown>).document = {
        hidden: false,
        title: 'Overlay Test',
        URL: 'https://www.youtube.com/watch?v=ovVid1',
        head: docHead,
        body: docRoot,
        documentElement: docRoot,
        createElement: (tag: string) => makeNode(tag),
        createElementNS: (_ns: string, tag: string) => makeNode(tag),
        getElementById: (id: string) => (id === 'movie_player' ? moviePlayer : null),
        querySelector: (sel: string) => (sel === 'video' ? videoEl : null),
        querySelectorAll: (sel: string) => (sel === 'video' ? [videoEl] : []),
        addEventListener: (name: string, fn: (ev: unknown) => void) => {
          const list = docListeners.get(name) ?? [];
          list.push(fn);
          docListeners.set(name, list);
        },
        removeEventListener: (name: string, fn: (ev: unknown) => void) => {
          const list = docListeners.get(name);
          if (!list) return;
          docListeners.set(
            name,
            list.filter((item) => item !== fn),
          );
        },
      };
      const portEvents: string[] = [];
      const portMessageListeners: Array<(raw: unknown) => void> = [];
      (globalThis as Record<string, unknown>).browser = {
        runtime: {
          getURL: (p: string) => `moz-extension://test-firefox-id/${p}`,
          onMessage: { addListener: (fn: (typeof listeners)[number]) => listeners.push(fn) },
          connect: (info?: { name?: string }) => {
            portEvents.push(`connect:${info?.name ?? ''}`);
            return {
              name: info?.name ?? '',
              onMessage: {
                addListener: (fn: (raw: unknown) => void) => {
                  portMessageListeners.push(fn);
                },
              },
              onDisconnect: { addListener: () => {} },
              postMessage: (msg: unknown) => {
                portEvents.push(`post:${(msg as { type?: string }).type ?? ''}`);
              },
              disconnect: () => {
                portEvents.push('disconnect');
              },
            };
          },
          sendMessage: async (msg: unknown) => {
            sentRuntime.push(msg);
            const typed = msg as { type?: string };
            if (typed.type === 'floatplay:popOut' && popOutGate) {
              return popOutGate;
            }
            return popOutReply;
          },
        },
        storage: {
          local: {
            get: (_k: string, cb?: unknown) => {
              if (cb !== undefined) throw new Error('Firefox rejects callback');
              return Promise.resolve({ extensionEnabled: true });
            },
          },
          onChanged: { addListener: () => {} },
        },
      };
      (globalThis as Record<string, unknown>).chrome = undefined;

      const suffix = `?detectorPipOverlay=${Date.now()}`;
      await import(`../src/content/videoDetector.ts${suffix}`);
      const onMessage = listeners[listeners.length - 1]!;
      const send = (msg: Record<string, unknown>) => {
        let out: unknown;
        onMessage(msg, {}, (res) => {
          out = res;
        });
        return out;
      };

      // Toggleable .ytp-pip-button CSS rule is mounted while enabled and removed when disabled.
      const pipStyle = findByAttr(docHead, 'data-floatplay-pip-block', 'true');
      assert.ok(pipStyle, 'PiP block <style> must be mounted when enabled');
      assert.ok(pipStyle!.textContent.includes('.ytp-pip-button'));
      send({ type: 'floatplay:setExtensionEnabled', enabled: false });
      assert.equal(findByAttr(docHead, 'data-floatplay-pip-block', 'true'), null);
      send({ type: 'floatplay:setExtensionEnabled', enabled: true });
      assert.ok(findByAttr(docHead, 'data-floatplay-pip-block', 'true'));

      // Mismatched URL is rejected
      assert.deepEqual(
        send({
          type: 'floatplay:pipOverlay',
          active: true,
          url: 'https://www.youtube.com/watch?v=other',
          timePosSec: 20,
        }),
        { ok: true, shown: false },
      );
      assert.equal(findByAttr(docRoot, 'data-floatplay-pip-overlay', 'true'), null);

      // Matching URL mounts overlay, pauses video, hides video visibility, and displays formatted timestamp
      assert.deepEqual(
        send({
          type: 'floatplay:pipOverlay',
          active: true,
          url: 'https://www.youtube.com/watch?v=ovVid1',
          timePosSec: 125,
        }),
        { ok: true, shown: true },
      );
      assert.equal(videoEl.paused, true);
      assert.equal(videoEl.style.visibility, 'hidden');
      // Auto-resume 'play' events on pipVideo while overlay is active must immediately re-pause.
      videoEl.paused = false;
      for (const fn of docListeners.get('play') ?? []) {
        fn({ target: videoEl });
      }
      assert.equal(videoEl.paused, true, 'background pipVideo must stay paused while overlay is active');
      assert.ok(
        portEvents.includes('connect:floatplay:pipSession'),
        'showing overlay must open floatplay:pipSession keepalive port',
      );
      const overlayHost = findByAttr(docRoot, 'data-floatplay-pip-overlay', 'true');
      assert.ok(overlayHost, 'overlay host must be mounted inside #movie_player');
      const backdrop = overlayHost.shadowRoot?.children.find((c) => c.className === 'fp-pip-backdrop');
      assert.ok(backdrop);
      assert.equal(findByClass(backdrop, 'fp-pip-title')?.textContent, 'Playing in FloatPlay');
      assert.equal(findByClass(backdrop, 'fp-pip-subtitle')?.textContent, 'Synced at 2:05');

      // active: true without timePosSec displays clean open message (no stale timestamp)
      assert.deepEqual(
        send({
          type: 'floatplay:pipOverlay',
          active: true,
          url: 'https://www.youtube.com/watch?v=ovVid1',
        }),
        { ok: true, shown: true },
      );
      assert.equal(
        findByClass(backdrop, 'fp-pip-subtitle')?.textContent,
        'This video is open in FloatPlay',
      );

      // active: false with resumeInTab seeks & plays, restores visibility, and removes overlay
      assert.deepEqual(
        send({
          type: 'floatplay:pipOverlay',
          active: false,
          url: 'https://www.youtube.com/watch?v=ovVid1',
          timePosSec: 210,
          resumeInTab: true,
        }),
        { ok: true, shown: false },
      );
      assert.equal(findByAttr(docRoot, 'data-floatplay-pip-overlay', 'true'), null);
      assert.equal(videoEl.style.visibility, 'visible');
      assert.ok(
        portEvents.includes('disconnect'),
        'clearing overlay must disconnect floatplay:pipSession keepalive port',
      );
      assert.equal(videoEl.currentTime, 210);
      assert.equal(videoEl.paused, false);
      assert.equal(playCalls, 1);

      // Re-open overlay and click "Return to tab" button -> hides overlay & sends floatplay:returnToTab
      send({
        type: 'floatplay:pipOverlay',
        active: true,
        url: 'https://www.youtube.com/watch?v=ovVid1',
        timePosSec: 30,
      });
      const overlay2 = findByAttr(docRoot, 'data-floatplay-pip-overlay', 'true');
      const backdrop2 = overlay2?.shadowRoot?.children.find((c) => c.className === 'fp-pip-backdrop');
      const btn = backdrop2 ? findByClass(backdrop2, 'fp-pip-btn') : null;
      assert.ok(btn);
      btn.dispatch('click');
      await flushAsync();
      assert.equal(findByAttr(docRoot, 'data-floatplay-pip-overlay', 'true'), null);
      assert.equal(videoEl.style.visibility, 'visible');
      assert.deepEqual(sentRuntime, [{ type: 'floatplay:returnToTab' }]);

      // Clicking pill immediately shows "Opening in FloatPlay...", hides video, and clears overlay if popOut fails.
      sentRuntime.length = 0;
      const pillHost = createdNodes.find((n) => n.attrs['data-floatplay-pill-host'] === 'true');
      const pillBtn = pillHost?.shadowRoot?.children.find((c) => c.className === 'fp-pill');
      assert.ok(pillBtn);

      let resolvePop!: (val: Record<string, unknown>) => void;
      popOutGate = new Promise((resolve) => {
        resolvePop = resolve;
      });
      pillBtn!.dispatch('click');
      const openingOverlay = findByAttr(docRoot, 'data-floatplay-pip-overlay', 'true');
      assert.ok(openingOverlay, 'overlay must appear synchronously on pill click');
      const openingBackdrop = openingOverlay!.shadowRoot?.children.find(
        (c) => c.className === 'fp-pip-backdrop',
      );
      assert.equal(
        findByClass(openingBackdrop!, 'fp-pip-subtitle')?.textContent,
        'Opening in FloatPlay...',
      );
      assert.equal(videoEl.style.visibility, 'hidden');
      const popMsg = sentRuntime.find(
        (m) => (m as { type?: string }).type === 'floatplay:popOut',
      );
      assert.ok(popMsg, 'pill click must dispatch floatplay:popOut');

      resolvePop({ ok: false, error: 'Failed' });
      popOutGate = null;
      await flushAsync();
      assert.equal(
        findByAttr(docRoot, 'data-floatplay-pip-overlay', 'true'),
        null,
        'failed popOut must clear optimistic overlay',
      );
      assert.equal(videoEl.style.visibility, 'visible');

      // Clicking pill and getting ok: true transitions "Opening in FloatPlay..." -> "This video is open in FloatPlay".
      sentRuntime.length = 0;
      popOutGate = new Promise((resolve) => {
        resolvePop = resolve;
      });
      pillBtn!.dispatch('click');
      assert.equal(
        findByClass(
          findByAttr(docRoot, 'data-floatplay-pip-overlay', 'true')!.shadowRoot!.children.find(
            (c) => c.className === 'fp-pip-backdrop',
          )!,
          'fp-pip-subtitle',
        )?.textContent,
        'Opening in FloatPlay...',
      );
      resolvePop({ ok: true });
      popOutGate = null;
      await flushAsync();
      assert.equal(
        findByClass(
          findByAttr(docRoot, 'data-floatplay-pip-overlay', 'true')!.shadowRoot!.children.find(
            (c) => c.className === 'fp-pip-backdrop',
          )!,
          'fp-pip-subtitle',
        )?.textContent,
        'This video is open in FloatPlay',
      );

      // Heartbeat { active: false } clears the overlay automatically.
      const portListener = portMessageListeners.at(-1);
      assert.ok(portListener);
      portListener({ ok: true, active: false });
      assert.equal(findByAttr(docRoot, 'data-floatplay-pip-overlay', 'true'), null);
      assert.equal(videoEl.style.visibility, 'visible');

      // Re-open in opening state and confirm heartbeat { active: true, opening: false } clears "Opening...".
      send({
        type: 'floatplay:pipOverlay',
        active: true,
        url: 'https://www.youtube.com/watch?v=ovVid1',
        opening: true,
      });
      assert.equal(
        findByClass(
          findByAttr(docRoot, 'data-floatplay-pip-overlay', 'true')!.shadowRoot!.children.find(
            (c) => c.className === 'fp-pip-backdrop',
          )!,
          'fp-pip-subtitle',
        )?.textContent,
        'Opening in FloatPlay...',
      );
      const openingPortListener = portMessageListeners.at(-1);
      assert.ok(openingPortListener);
      openingPortListener({ ok: true, active: true, opening: false });
      assert.equal(
        findByClass(
          findByAttr(docRoot, 'data-floatplay-pip-overlay', 'true')!.shadowRoot!.children.find(
            (c) => c.className === 'fp-pip-backdrop',
          )!,
          'fp-pip-subtitle',
        )?.textContent,
        'This video is open in FloatPlay',
      );
      openingPortListener({ ok: true, active: false });
      assert.equal(findByAttr(docRoot, 'data-floatplay-pip-overlay', 'true'), null);
    } finally {
      if (origNavDescriptor) {
        Object.defineProperty(globalThis, 'navigator', origNavDescriptor);
      } else {
        delete (globalThis as { navigator?: unknown }).navigator;
      }
      (globalThis as Record<string, unknown>).window = prevGlobals.window;
      (globalThis as Record<string, unknown>).document = prevGlobals.document;
      (globalThis as Record<string, unknown>).chrome = prevGlobals.chrome;
      (globalThis as Record<string, unknown>).browser = prevGlobals.browser;
      (globalThis as Record<string, unknown>).HTMLVideoElement = prevGlobals.HTMLVideoElement;
      (globalThis as Record<string, unknown>).Element = prevGlobals.Element;
      (globalThis as Record<string, unknown>).MutationObserver = prevGlobals.MutationObserver;
    }
  });

  it('gates WS on /v1/health, falls back to HTTP /v1/open on WS backoff, bounds getState(), warms on focus, and deduplicates native wakes', async () => {
    const origFetch = globalThis.fetch;
    const origWs = globalThis.WebSocket;
    const base = createMockChromeApi({
      tabUrl: 'https://www.youtube.com/watch?v=fastDetect1',
      tabTitle: 'Fast Detect',
    });
    let focusListener: ((windowId: number) => void) | undefined;
    const createdTabs: Array<{ url?: string; active?: boolean }> = [];
    const nativeCalls: Array<{ host: string; message: unknown }> = [];
    let openMediaCalls = 0;
    let healthUp = true;
    let wsShouldAccept = true;
    const chromeApi: ChromeApiSubset = {
      ...base.chromeApi,
      runtime: {
        ...base.chromeApi.runtime,
        getURL: (p: string) => `moz-extension://test-fast-detect/${p}`,
        sendNativeMessage: (async (host: string, message: unknown) => {
          nativeCalls.push({ host, message });
          setTimeout(() => {
            healthUp = true;
            wsShouldAccept = true;
          }, 50);
          return { ok: true, launched: true };
        }) as unknown as ChromeApiSubset['runtime']['sendNativeMessage'],
      },
      windows: {
        WINDOW_ID_NONE: -1,
        onFocusChanged: {
          addListener: (cb) => {
            focusListener = cb;
          },
        },
      },
      tabs: {
        ...base.chromeApi.tabs,
        sendMessage: (async () => ({ ok: true })) as unknown as ChromeApiSubset['tabs']['sendMessage'],
        create: (async (props: chrome.tabs.CreateProperties) => {
          createdTabs.push({ url: props.url, active: props.active });
          return { id: 999 } as chrome.tabs.Tab;
        }) as unknown as ChromeApiSubset['tabs']['create'],
      },
    };

    let fetchCalls = 0;
    let httpOpenCalls = 0;
    let wsConstructs = 0;
    let wsBeforeHealthy = 0;
    globalThis.fetch = (async (input: RequestInfo | URL) => {
      const url = String(input);
      fetchCalls += 1;
      if (url.endsWith('/v1/health')) {
        if (!healthUp) {
          throw new Error('ECONNREFUSED');
        }
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      }
      if (url.endsWith('/v1/open')) {
        httpOpenCalls += 1;
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      }
      throw new Error(`unexpected fetch: ${url}`);
    }) as typeof fetch;
    (globalThis as Record<string, unknown>).WebSocket = class {
      readyState = 0;
      onopen: ((ev?: unknown) => void) | null = null;
      onmessage: ((ev: { data: string }) => void) | null = null;
      onerror: ((ev?: unknown) => void) | null = null;
      onclose: ((ev?: unknown) => void) | null = null;
      constructor() {
        wsConstructs += 1;
        if (!healthUp) {
          wsBeforeHealthy += 1;
        }
        queueMicrotask(() => {
          if (!wsShouldAccept) {
            this.readyState = 3;
            this.onerror?.();
            this.onclose?.({ reason: 'ECONNREFUSED' });
            return;
          }
          this.readyState = 1;
          this.onopen?.();
          queueMicrotask(() => {
            this.onmessage?.({
              data: JSON.stringify({
                type: 'ready',
                version: '0.7.1',
                rpcPort: 21470,
                authenticated: true,
              }),
            });
          });
        });
      }
      send(raw: string) {
        const msg = JSON.parse(raw) as { type?: string; requestId?: string };
        if (msg.type === 'openMedia' && msg.requestId) {
          openMediaCalls += 1;
          queueMicrotask(() => {
            this.onmessage?.({
              data: JSON.stringify({ type: 'ack', requestId: msg.requestId, ok: true }),
            });
          });
        }
      }
      close() {
        this.readyState = 3;
      }
    };

    try {
      // 1. warmRpcConnection() avoids WS attempts when /v1/health is closed, then connects cleanly once up.
      healthUp = false;
      wsShouldAccept = false;
      fetchCalls = 0;
      wsConstructs = 0;
      const controller = createBackgroundController({
        chromeApi,
        warmProbeTimeoutMs: 250,
        warmCooldownMs: 0,
      });
      controller.registerListeners();
      assert.equal(await controller.warmRpcConnection(), false);
      assert.ok(fetchCalls >= 1, 'warmRpcConnection must probe /v1/health first');
      assert.equal(wsConstructs, 0, 'warmRpcConnection must not open WS when /v1/health is down');

      healthUp = true;
      wsShouldAccept = true;
      assert.equal(await controller.warmRpcConnection(), true);
      assert.equal(wsConstructs, 1);

      // 2. windows.onFocusChanged warms immediately when /v1/health is 200 OK.
      const focusController = createBackgroundController({
        chromeApi,
        warmProbeTimeoutMs: 250,
      });
      focusController.registerListeners();
      assert.ok(focusListener, 'expected windows.onFocusChanged listener to be registered');
      wsConstructs = 0;
      focusListener!(1);
      await flushAsync(30);
      assert.equal(wsConstructs, 1, 'regaining browser focus must trigger warm WS connect when healthy');

      // 3. Concurrent duplicate handlePopOut calls send 1 native wake, 0 WS before healthy, 1 openMedia, and 0 tabs.
      healthUp = false;
      wsShouldAccept = false;
      wsBeforeHealthy = 0;
      nativeCalls.length = 0;
      openMediaCalls = 0;
      httpOpenCalls = 0;
      createdTabs.length = 0;
      const dedupeController = createBackgroundController({
        chromeApi,
        warmProbeTimeoutMs: 200,
      });
      const tab = {
        id: 1,
        url: 'https://www.youtube.com/watch?v=fastDetect1',
        title: 'Fast Detect',
      } as chrome.tabs.Tab;
      const [dupA, dupB] = await Promise.all([
        dedupeController.handlePopOut(
          {
            type: 'floatplay:popOut',
            pageUrl: 'https://www.youtube.com/watch?v=fastDetect1',
            payload: {
              url: 'https://www.youtube.com/watch?v=fastDetect1',
              sourceOrigin: 'youtube.com',
            },
          },
          tab,
        ),
        dedupeController.handlePopOut(
          {
            type: 'floatplay:popOut',
            pageUrl: 'https://www.youtube.com/watch?v=fastDetect1',
            payload: {
              url: 'https://www.youtube.com/watch?v=fastDetect1',
              sourceOrigin: 'youtube.com',
            },
          },
          tab,
        ),
      ]);
      assert.equal(dupA.ok, true);
      assert.equal(dupB.ok, true);
      assert.equal(nativeCalls.length, 1, 'concurrent duplicate pop-outs must only wake once');
      assert.equal(wsBeforeHealthy, 0, 'must not open WS before /v1/health responds 200 OK');
      assert.equal(openMediaCalls, 1, 'concurrent duplicate pop-outs must only send one openMedia');
      assert.equal(createdTabs.length, 0);

      // 4. When /v1/health becomes 200 OK after native wake while WS fails (Firefox backoff),
      //    handlePopOut delivers the video via HTTP POST /v1/open and returns { ok: true }.
      healthUp = false;
      wsShouldAccept = false;
      wsBeforeHealthy = 0;
      nativeCalls.length = 0;
      openMediaCalls = 0;
      httpOpenCalls = 0;
      const backoffApi: ChromeApiSubset = {
        ...chromeApi,
        runtime: {
          ...chromeApi.runtime,
          sendNativeMessage: (async (host: string, message: unknown) => {
            nativeCalls.push({ host, message });
            setTimeout(() => {
              healthUp = true;
              // Keep wsShouldAccept = false to simulate Firefox WS backoff.
            }, 30);
            return { ok: true, launched: true };
          }) as unknown as ChromeApiSubset['runtime']['sendNativeMessage'],
        },
      };
      const backoffController = createBackgroundController({
        chromeApi: backoffApi,
        warmProbeTimeoutMs: 200,
        maxReconnectWindowMs: 0,
      });
      const backoffRes = await backoffController.handlePopOut(
        {
          type: 'floatplay:popOut',
          pageUrl: 'https://www.youtube.com/watch?v=backoffHttp1',
          payload: {
            url: 'https://www.youtube.com/watch?v=backoffHttp1',
            sourceOrigin: 'youtube.com',
          },
        },
        tab,
      );
      assert.equal(backoffRes.ok, true);
      assert.equal(nativeCalls.length, 1);
      assert.equal(wsBeforeHealthy, 0);
      assert.equal(openMediaCalls, 0);
      assert.equal(httpOpenCalls, 1, 'must fall back to POST /v1/open when WS fails while healthy');
    } finally {
      globalThis.fetch = origFetch;
      (globalThis as Record<string, unknown>).WebSocket = origWs;
    }

    // 4. handleGetTabInfo() and handleReturnToTab() stay responsive when getState() hangs.
    let closeCalls = 0;
    let closeOptions: { exitApp?: boolean } | undefined;
    const hangingRpc: BackgroundRpcClient = {
      isConnected: () => true,
      isAvailable: async () => true,
      connect: async () => {},
      open: async () => {},
      getState: () => new Promise<PlaybackState>(() => {}),
      getCachedState: () => null,
      setModifiers: async () => {},
      resetModifiers: async () => {},
      setWindowMode: async () => {},
      setOpacity: async () => {},
      togglePause: async () => {},
      seek: async () => {},
      close: async (opts) => {
        closeCalls += 1;
        closeOptions = opts;
      },
      on: () => () => {},
    };
    const boundedController = createBackgroundController({
      chromeApi,
      rpcClient: hangingRpc,
    });
    const tInfo = performance.now();
    const tabInfo = await boundedController.handleGetTabInfo(1);
    const infoMs = performance.now() - tInfo;
    assert.equal(tabInfo.connected, true);
    assert.ok(infoMs < 1_500, `handleGetTabInfo() stalled too long: ${infoMs.toFixed(1)}ms`);

    const tRet = performance.now();
    const retRes = await boundedController.handleReturnToTab({
      id: 1,
      url: 'https://www.youtube.com/watch?v=fastDetect1',
    } as chrome.tabs.Tab);
    const retMs = performance.now() - tRet;
    assert.equal(retRes.ok, true);
    assert.equal(closeCalls, 1);
    assert.equal(closeOptions, undefined);
    assert.ok(retMs < 1_500, `handleReturnToTab() stalled too long: ${retMs.toFixed(1)}ms`);
  });

  it('keeps overlay alive via HTTP /v1/health during WS backoff and transient disconnects, then clears when idle or closed', async () => {
    const base = createMockChromeApi({
      tabUrl: 'https://www.youtube.com/watch?v=httpAlive1',
      tabTitle: 'HTTP Alive',
    });
    const sentTabMessages: Array<{ tabId: number; msg: unknown }> = [];
    const executeScriptCalls: unknown[] = [];
    const chromeApi: ChromeApiSubset = {
      ...base.chromeApi,
      tabs: {
        ...base.chromeApi.tabs,
        sendMessage: (async (tabId: number, msg: unknown) => {
          sentTabMessages.push({ tabId, msg });
          return { ok: true };
        }) as unknown as ChromeApiSubset['tabs']['sendMessage'],
      },
      scripting: {
        executeScript: async (injection) => {
          executeScriptCalls.push(injection);
          return [{ result: { ok: true, flushed: true } }];
        },
      },
    };

    let fakeNow = 10_000;
    let healthResp: { status: 'up' | 'error'; idle?: boolean } = { status: 'up', idle: false };
    const rpcListeners = new Map<string, Array<(ev: unknown) => void>>();
    const emitRpc = (event: string, payload: unknown) => {
      for (const fn of rpcListeners.get(event) ?? []) {
        fn(payload);
      }
    };

    const mockRpc: BackgroundRpcClient = {
      isConnected: () => false,
      isAvailable: async () => healthResp.status === 'up',
      connect: async () => {
        throw new Error('simulated Firefox WS backoff');
      },
      probeHealth: async () => healthResp.status,
      probeHealthInfo: async () => healthResp,
      open: async () => {
        // Simulate POST /v1/open HTTP fallback completing while WS remains disconnected.
      },
      getState: async () => {
        throw new Error('HTTP /v1/state unavailable in this test');
      },
      getCachedState: () => null,
      setModifiers: async () => {},
      resetModifiers: async () => {},
      setWindowMode: async () => {},
      setOpacity: async () => {},
      togglePause: async () => {},
      seek: async () => {},
      close: async () => {},
      on: (event, cb) => {
        const list = rpcListeners.get(event) ?? [];
        list.push(cb as (ev: unknown) => void);
        rpcListeners.set(event, list);
        return () => {};
      },
    };

    const controller = createBackgroundController({
      chromeApi,
      rpcClient: mockRpc,
      now: () => fakeNow,
      maxReconnectWindowMs: 0,
    });
    const tab = {
      id: 1,
      url: 'https://www.youtube.com/watch?v=httpAlive1',
      title: 'HTTP Alive',
    } as chrome.tabs.Tab;

    const popRes = await controller.handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: 'https://www.youtube.com/watch?v=httpAlive1',
        startTimeSec: 120,
        payload: {
          url: 'https://www.youtube.com/watch?v=httpAlive1',
          sourceOrigin: 'youtube.com',
          startTimeSec: 120,
        },
      },
      tab,
    );
    assert.equal(popRes.ok, true);
    sentTabMessages.length = 0;
    executeScriptCalls.length = 0;

    // 1. Heartbeat past 4s staleGraceMs while /v1/health reports { status: 'up', idle: false }
    //    must keep the overlay active, skip sync/flush, and refresh updatedAtMs.
    fakeNow = 20_000;
    const aliveHb = await controller.handlePipHeartbeat(1);
    assert.equal(aliveHb.active, true);
    assert.equal(controller.getActiveSession()?.updatedAtMs, 20_000);
    assert.equal(
      sentTabMessages.some(
        (m) => (m.msg as { type?: string; active?: boolean }).type === 'floatplay:pipOverlay' &&
          (m.msg as { active?: boolean }).active === false,
      ),
      false,
      'must not dismiss overlay while /v1/health reports idle: false',
    );
    assert.equal(executeScriptCalls.length, 0, 'must not flush YouTube watchtime while still playing');

    // 2. Transient WS disconnect while /v1/health reports { status: 'up', idle: false }
    //    must keep the overlay active and avoid sync/flush.
    emitRpc('disconnected', { code: 1006 });
    await flushAsync(20);
    assert.ok(controller.getActiveSession(), 'activeSession must remain alive during transient WS drop');
    assert.equal(
      sentTabMessages.some(
        (m) => (m.msg as { type?: string; active?: boolean }).type === 'floatplay:pipOverlay' &&
          (m.msg as { active?: boolean }).active === false,
      ),
      false,
    );
    assert.equal(executeScriptCalls.length, 0);

    // 3. Once /v1/health reports { status: 'up', idle: true }, heartbeat clears overlay, flushes sync, and clears session.
    healthResp = { status: 'up', idle: true };
    const idleHb = await controller.handlePipHeartbeat(1);
    assert.equal(idleHb.active, false);
    assert.equal(controller.getActiveSession(), null);
    assert.equal(
      sentTabMessages.some(
        (m) => (m.msg as { type?: string; active?: boolean }).type === 'floatplay:pipOverlay' &&
          (m.msg as { active?: boolean }).active === false,
      ),
      true,
      'must dismiss overlay when /v1/health reports idle: true',
    );
    assert.equal(executeScriptCalls.length, 1, 'must flush YouTube watchtime once FloatPlay becomes idle');
  });

  it('closes via HTTP fallback on Return to tab, dismisses immediately on dead/stale WS, backs off WS retries, and cleans up orphaned videoDetector overlays', async () => {
    const base = createMockChromeApi({
      tabUrl: 'https://www.youtube.com/watch?v=closeFix1',
      tabTitle: 'Close Fix',
    });
    const sentTabMessages: Array<{ tabId: number; msg: unknown }> = [];
    const executeScriptCalls: Array<{ args?: unknown[] }> = [];
    const chromeApi: ChromeApiSubset = {
      ...base.chromeApi,
      tabs: {
        ...base.chromeApi.tabs,
        sendMessage: (async (tabId: number, msg: unknown) => {
          sentTabMessages.push({ tabId, msg });
          return { ok: true };
        }) as unknown as ChromeApiSubset['tabs']['sendMessage'],
      },
      scripting: {
        executeScript: async (injection) => {
          executeScriptCalls.push({ args: injection.args });
          return [{ result: { ok: true, flushed: true } }];
        },
      },
    };
    const tab = {
      id: 1,
      url: 'https://www.youtube.com/watch?v=closeFix1',
      title: 'Close Fix',
    } as chrome.tabs.Tab;

    // 1. handleReturnToTab() when WS is disconnected and /v1/health is 'up' calls close() without exitApp,
    //    syncs freshest HTTP /v1/state time, clears activeSession, and sends resumeInTab: true without stalling.
    let fakeNow = 1_000;
    let connectCalls = 0;
    let disconnectCalls = 0;
    const closeCalls: Array<{ exitApp?: boolean } | undefined> = [];
    let rpcConnected = false;
    let healthResp: { status: 'up' | 'error'; idle?: boolean } = { status: 'up', idle: false };
    let httpStateResp: PlaybackState | null = {
      idle: false,
      media: { url: 'https://www.youtube.com/watch?v=closeFix1' },
      timePosSec: 215,
      durationSec: 600,
      paused: false,
      buffering: false,
      loading: false,
      isLive: false,
      bufferedSec: 300,
      eofReached: false,
      windowMode: 'overlay',
      opacity: 1,
      modifiers: createInitialPlaybackState().modifiers,
      effectiveSpeed: 1,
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
      error: null,
    };

    const mockRpc: BackgroundRpcClient = {
      isConnected: () => rpcConnected,
      isAvailable: async () => healthResp.status === 'up',
      connect: async () => {
        connectCalls += 1;
        throw new Error('simulated Firefox WS backoff');
      },
      disconnect: () => {
        disconnectCalls += 1;
        rpcConnected = false;
      },
      probeHealth: async () => healthResp.status,
      probeHealthInfo: async () => healthResp,
      open: async () => {},
      getState: async () => {
        if (!httpStateResp) {
          throw new Error('no state');
        }
        return httpStateResp;
      },
      getCachedState: () => null,
      setModifiers: async () => {},
      resetModifiers: async () => {},
      setWindowMode: async () => {},
      setOpacity: async () => {},
      togglePause: async () => {},
      seek: async () => {},
      close: async (opts) => {
        closeCalls.push(opts);
      },
      on: () => () => {},
    };

    const ctrl = createBackgroundController({
      chromeApi,
      rpcClient: mockRpc,
      now: () => fakeNow,
      maxReconnectWindowMs: 0,
    });
    await ctrl.handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: 'https://www.youtube.com/watch?v=closeFix1',
        startTimeSec: 50,
        payload: {
          url: 'https://www.youtube.com/watch?v=closeFix1',
          sourceOrigin: 'youtube.com',
          startTimeSec: 50,
        },
      },
      tab,
    );
    connectCalls = 0;
    sentTabMessages.length = 0;
    executeScriptCalls.length = 0;

    // 2. Heartbeat while /v1/health is { status: 'up', idle: false } and WS fails updates timePos
    //    via HTTP /v1/state and respects escalating WS backoff cooldown (5s -> 10s).
    const hb1 = await ctrl.handlePipHeartbeat(1);
    await flushAsync(10);
    assert.equal(hb1.active, true);
    assert.equal(ctrl.getActiveSession()?.lastKnownTimePosSec, 215);
    assert.equal(connectCalls, 0, 'heartbeat must respect WS backoff cooldown set during pop-out');

    fakeNow = 6_000;
    httpStateResp = { ...httpStateResp!, timePosSec: 218 };
    const hb2 = await ctrl.handlePipHeartbeat(1);
    await flushAsync(10);
    assert.equal(hb2.active, true);
    assert.equal(ctrl.getActiveSession()?.lastKnownTimePosSec, 218);
    assert.equal(connectCalls, 1, 'heartbeat may retry WS once after 5s cooldown expires');

    fakeNow = 8_500;
    httpStateResp = { ...httpStateResp!, timePosSec: 220 };
    const hb3 = await ctrl.handlePipHeartbeat(1);
    await flushAsync(10);
    assert.equal(hb3.active, true);
    assert.equal(ctrl.getActiveSession()?.lastKnownTimePosSec, 220);
    assert.equal(connectCalls, 1, 'heartbeat must respect escalating 10s WS backoff cooldown');

    // 3. handleReturnToTab() calls close() without exitApp, syncs freshest HTTP /v1/state time,
    //    clears session, and sends resumeInTab: true.
    httpStateResp = { ...httpStateResp!, timePosSec: 222 };
    const retRes = await ctrl.handleReturnToTab(tab);
    assert.equal(retRes.ok, true);
    assert.deepEqual(closeCalls, [undefined]);
    assert.equal(ctrl.getActiveSession(), null);
    assert.equal(executeScriptCalls[0]?.args?.[1], 222);
    assert.ok(
      sentTabMessages.some((m) => {
        const msg = m.msg as { type?: string; active?: boolean; resumeInTab?: boolean };
        return msg.type === 'floatplay:pipOverlay' && msg.active === false && msg.resumeInTab === true;
      }),
    );

    // 4. Heartbeat dismisses overlay immediately (0 ms grace) when /v1/health fails, even if
    //    rpcClient.isConnected() is stale true (calls disconnect()).
    await ctrl.handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: 'https://www.youtube.com/watch?v=closeFix1',
        startTimeSec: 100,
        payload: {
          url: 'https://www.youtube.com/watch?v=closeFix1',
          sourceOrigin: 'youtube.com',
          startTimeSec: 100,
        },
      },
      tab,
    );
    sentTabMessages.length = 0;
    rpcConnected = true;
    healthResp = { status: 'error' };
    const staleHb = await ctrl.handlePipHeartbeat(1);
    assert.equal(staleHb.active, false);
    assert.equal(disconnectCalls, 1, 'stale connected WS must be disconnected when /v1/health fails');
    assert.equal(ctrl.getActiveSession(), null);
    assert.ok(
      sentTabMessages.some((m) => {
        const msg = m.msg as { type?: string; active?: boolean };
        return msg.type === 'floatplay:pipOverlay' && msg.active === false;
      }),
    );

    // 5. Heartbeat dismisses overlay with 0 ms grace after MV3 restart when confirmedOverlaySession is null.
    const restartedCtrl = createBackgroundController({
      chromeApi: {
        ...chromeApi,
        storage: {
          session: {
            get: async () => ({
              'floatplay:activeSession': {
                tabId: 1,
                mediaUrl: 'https://www.youtube.com/watch?v=closeFix1',
                pageUrl: 'https://www.youtube.com/watch?v=closeFix1',
                youtubeVideoId: 'closeFix1',
                isLive: false,
                lastKnownTimePosSec: 90,
                updatedAtMs: 5_000,
              },
            }),
            set: async () => {},
            remove: async () => {},
          },
        },
      },
      rpcClient: { ...mockRpc, isConnected: () => false },
      now: () => 5_000, // 0 ms elapsed since updatedAtMs
      maxReconnectWindowMs: 0,
    });
    sentTabMessages.length = 0;
    healthResp = { status: 'error' };
    const restartHb = await restartedCtrl.handlePipHeartbeat(1);
    assert.equal(restartHb.active, false, 'must dismiss immediately on dead desktop even with 0 ms elapsed');
    assert.equal(restartedCtrl.getActiveSession(), null);

    // 6. videoDetector never saves 'hidden' as restore visibility, removes orphan overlays on hide(),
    //    and clears overlay after 2 consecutive undefined heartbeat replies.
    const prevGlobals = {
      window: (globalThis as Record<string, unknown>).window,
      document: (globalThis as Record<string, unknown>).document,
      chrome: (globalThis as Record<string, unknown>).chrome,
      browser: (globalThis as Record<string, unknown>).browser,
      HTMLVideoElement: (globalThis as Record<string, unknown>).HTMLVideoElement,
      Element: (globalThis as Record<string, unknown>).Element,
      MutationObserver: (globalThis as Record<string, unknown>).MutationObserver,
      setInterval: globalThis.setInterval,
      clearInterval: globalThis.clearInterval,
    };
    type MiniNode = {
      tagName: string;
      className: string;
      textContent: string;
      style: Record<string, string>;
      attrs: Record<string, string>;
      children: MiniNode[];
      parentElement: MiniNode | null;
      shadowRoot: MiniNode | null;
      isConnected: boolean;
      paused: boolean;
      currentTime: number;
      duration: number;
      readyState: number;
      appendChild: (c: MiniNode) => MiniNode;
      append: (...cs: MiniNode[]) => void;
      removeChild: (c: MiniNode) => MiniNode;
      remove: () => void;
      setAttribute: (k: string, v: string) => void;
      getAttribute: (k: string) => string | null;
      removeAttribute: (k: string) => void;
      addEventListener: () => void;
      removeEventListener: () => void;
      attachShadow: () => MiniNode;
      contains: (c: MiniNode) => boolean;
      querySelectorAll: () => MiniNode[];
      pause: () => void;
      play: () => Promise<void>;
      getBoundingClientRect: () => { top: number; left: number; right: number; bottom: number; width: number; height: number };
    };
    const makeMiniNode = (tagName: string): MiniNode => {
      const node: MiniNode = {
        tagName: tagName.toUpperCase(),
        className: '',
        textContent: '',
        style: {},
        attrs: {},
        children: [],
        parentElement: null,
        shadowRoot: null,
        isConnected: true,
        paused: true,
        currentTime: 0,
        duration: 120,
        readyState: 4,
        appendChild(c) {
          c.parentElement = node;
          node.children.push(c);
          return c;
        },
        append(...cs) {
          for (const c of cs) node.appendChild(c);
        },
        removeChild(c) {
          node.children = node.children.filter((x) => x !== c);
          if (c.parentElement === node) c.parentElement = null;
          return c;
        },
        remove() {
          node.parentElement?.removeChild(node);
        },
        setAttribute(k, v) {
          node.attrs[k] = v;
        },
        getAttribute(k) {
          return node.attrs[k] ?? null;
        },
        removeAttribute(k) {
          delete node.attrs[k];
        },
        addEventListener() {},
        removeEventListener() {},
        attachShadow() {
          const sr = makeMiniNode('#shadow');
          node.shadowRoot = sr;
          return sr;
        },
        contains(target) {
          return node === target || node.children.some((c) => c.contains(target));
        },
        querySelectorAll() {
          return [];
        },
        pause() {
          node.paused = true;
        },
        async play() {
          node.paused = false;
        },
        getBoundingClientRect: () => ({ top: 0, left: 0, right: 640, bottom: 360, width: 640, height: 360 }),
      };
      return node;
    };
    class MiniElement {}
    class MiniVideo extends MiniElement {}
    class MiniObserver {
      observe() {}
      disconnect() {}
    }
    const root = makeMiniNode('body');
    const head = makeMiniNode('head');
    const player = makeMiniNode('div');
    const vid = makeMiniNode('video');
    vid.style.visibility = 'hidden'; // Pre-hidden before overlay.show()!
    const orphanOverlay = makeMiniNode('div');
    orphanOverlay.setAttribute('data-floatplay-pip-overlay', 'true');
    player.appendChild(vid);
    player.appendChild(orphanOverlay);
    root.appendChild(player);

    const detListeners: Array<(msg: unknown, sender: unknown, sendResponse: (r?: unknown) => void) => boolean> = [];
    const intervalRef: { cb: (() => void) | null } = { cb: null };
    try {
      globalThis.setInterval = ((cb: () => void) => {
        intervalRef.cb = cb;
        return 42 as unknown as ReturnType<typeof setInterval>;
      }) as typeof setInterval;
      globalThis.clearInterval = (() => {
        intervalRef.cb = null;
      }) as typeof clearInterval;
      (globalThis as Record<string, unknown>).Element = MiniElement;
      (globalThis as Record<string, unknown>).HTMLVideoElement = MiniVideo;
      (globalThis as Record<string, unknown>).MutationObserver = MiniObserver;
      (globalThis as Record<string, unknown>).window = {
        location: { hostname: 'www.youtube.com', href: 'https://www.youtube.com/watch?v=orphanVid1' },
        innerWidth: 1280,
        innerHeight: 720,
        addEventListener: () => {},
        getComputedStyle: () => ({ display: 'block', visibility: 'visible', opacity: '1', position: 'relative' }),
      };
      (globalThis as Record<string, unknown>).document = {
        hidden: false,
        title: 'Orphan Test',
        URL: 'https://www.youtube.com/watch?v=orphanVid1',
        head,
        body: root,
        documentElement: root,
        createElement: (tag: string) => makeMiniNode(tag),
        createElementNS: (_ns: string, tag: string) => makeMiniNode(tag),
        getElementById: (id: string) => (id === 'movie_player' ? player : null),
        querySelector: (sel: string) => (sel === 'video' ? vid : null),
        querySelectorAll: (sel: string) => {
          if (sel === 'video') return [vid];
          if (sel === '[data-floatplay-pip-overlay="true"]') {
            const out: MiniNode[] = [];
            const walk = (n: MiniNode) => {
              if (n.attrs['data-floatplay-pip-overlay'] === 'true') out.push(n);
              for (const c of n.children) walk(c);
            };
            walk(root);
            return out;
          }
          return [];
        },
        addEventListener: () => {},
        removeEventListener: () => {},
      };
      (globalThis as Record<string, unknown>).browser = {
        runtime: {
          getURL: (p: string) => `moz-extension://test-orphan/${p}`,
          onMessage: { addListener: (fn: (typeof detListeners)[number]) => detListeners.push(fn) },
          sendMessage: async () => undefined, // Simulate dead/reloaded background script.
        },
        storage: {
          local: { get: () => Promise.resolve({ extensionEnabled: true }) },
          onChanged: { addListener: () => {} },
        },
      };
      (globalThis as Record<string, unknown>).chrome = undefined;

      await import(`../src/content/videoDetector.ts?orphanTest=${Date.now()}`);
      const onMsg = detListeners.at(-1)!;
      onMsg(
        { type: 'floatplay:pipOverlay', active: true, url: 'https://www.youtube.com/watch?v=orphanVid1' },
        {},
        () => {},
      );
      assert.ok(intervalRef.cb, 'expected keepalive interval to start');
      // 1st undefined heartbeat keeps overlay alive
      intervalRef.cb!();
      await flushAsync(10);
      assert.ok(player.children.some((c) => c.attrs['data-floatplay-pip-overlay'] === 'true'));
      // 2nd consecutive undefined heartbeat clears overlay, removes orphan overlay, and restores visibility to '' (not 'hidden')!
      intervalRef.cb!();
      await flushAsync(10);
      assert.equal(
        player.children.some((c) => c.attrs['data-floatplay-pip-overlay'] === 'true'),
        false,
        '2 consecutive undefined heartbeats must remove active and orphaned overlays',
      );
      assert.equal(vid.style.visibility, '', 'video visibility must restore to "" rather than "hidden"');
    } finally {
      globalThis.setInterval = prevGlobals.setInterval;
      globalThis.clearInterval = prevGlobals.clearInterval;
      (globalThis as Record<string, unknown>).window = prevGlobals.window;
      (globalThis as Record<string, unknown>).document = prevGlobals.document;
      (globalThis as Record<string, unknown>).chrome = prevGlobals.chrome;
      (globalThis as Record<string, unknown>).browser = prevGlobals.browser;
      (globalThis as Record<string, unknown>).HTMLVideoElement = prevGlobals.HTMLVideoElement;
      (globalThis as Record<string, unknown>).Element = prevGlobals.Element;
      (globalThis as Record<string, unknown>).MutationObserver = prevGlobals.MutationObserver;
    }
  });

  it('auto-injects content scripts on lifecycle/tab events, surfaces missing host permissions, and checks permission helpers', async () => {
    // 1. checkHostPermissionSafe / requestHostPermissionSafe for Firefox Promise-only and Chrome callback-only APIs.
    const ffApi = {
      permissions: {
        contains: (...args: unknown[]) => {
          assert.equal(args.length, 1);
          const perms = args[0] as { origins?: string[] };
          return Promise.resolve(perms.origins?.includes('https://www.youtube.com/*') ?? false);
        },
        request: () => Promise.resolve(true),
      },
    };
    assert.equal(await checkHostPermissionSafe(ffApi, ['https://www.youtube.com/*']), true);
    assert.equal(await checkHostPermissionSafe(ffApi, ['https://other.example/*']), false);
    assert.equal(await requestHostPermissionSafe(ffApi, ['<all_urls>']), true);

    const crApi = {
      permissions: {
        contains: (_perms: { origins?: string[] }, cb?: (ok: boolean) => void) => {
          if (cb) {
            cb(false);
          }
          return undefined;
        },
        request: (_perms: { origins?: string[] }, cb?: (ok: boolean) => void) => {
          if (cb) {
            cb(true);
          }
          return undefined;
        },
      },
    };
    assert.equal(await checkHostPermissionSafe(crApi, ['<all_urls>']), false);
    assert.equal(await requestHostPermissionSafe(crApi, ['<all_urls>']), true);
    assert.equal(await checkHostPermissionSafe({}, ['<all_urls>']), null);
    assert.equal(await requestHostPermissionSafe({}, ['<all_urls>']), false);

    // 2. onInstalled, onStartup, and permissions.onAdded inject into open http(s) tabs (Stremio gets adapter too),
    //    skipping about:, chrome:, and discarded tabs.
    const openTabs: chrome.tabs.Tab[] = [
      { id: 1, url: 'https://www.youtube.com/watch?v=inj1', title: 'YT' } as chrome.tabs.Tab,
      { id: 2, url: 'https://web.stremio.com/#/detail/series/tt123', title: 'Stremio' } as chrome.tabs.Tab,
      { id: 3, url: 'about:debugging#/runtime/this-firefox', title: 'Debug' } as chrome.tabs.Tab,
      { id: 4, url: 'chrome://extensions', title: 'Exts' } as chrome.tabs.Tab,
      { id: 5, url: 'https://www.youtube.com/watch?v=disc', discarded: true } as chrome.tabs.Tab,
    ];
    let onInstalledCb: (() => void) | undefined;
    let onStartupCb: (() => void) | undefined;
    let onPermAddedCb: ((perms: { origins?: string[] }) => void) | undefined;
    let onActivatedCb: ((info: { tabId: number }) => void) | undefined;
    let onUpdatedCb:
      | ((tabId: number, info: chrome.tabs.TabChangeInfo, tab: chrome.tabs.Tab) => void)
      | undefined;

    const injections: ScriptingExecuteInjectionLike[] = [];
    const pingAliveTabs = new Set<number>([1]);
    let hasSitePerm = true;
    const injectedTabs = new Set<number>();
    const contextMenuLog: string[] = [];

    const base = createMockChromeApi({
      tabUrl: 'https://www.youtube.com/watch?v=inj1',
      tabTitle: 'YT',
    });
    const chromeApi: ChromeApiSubset = {
      ...base.chromeApi,
      runtime: {
        ...base.chromeApi.runtime,
        onInstalled: { addListener: (fn: () => void) => { onInstalledCb = fn; } } as unknown as ChromeApiSubset['runtime']['onInstalled'],
        onStartup: { addListener: (fn: () => void) => { onStartupCb = fn; } } as unknown as ChromeApiSubset['runtime']['onStartup'],
      },
      contextMenus: {
        removeAll: (cb?: () => void) => {
          contextMenuLog.push('removeAll');
          return new Promise<void>((resolve) => {
            setTimeout(() => {
              cb?.();
              resolve();
            }, 5);
          });
        },
        create: () => {
          contextMenuLog.push('create');
        },
        onClicked: { addListener: () => {} },
      } as unknown as ChromeApiSubset['contextMenus'],
      permissions: {
        contains: async () => hasSitePerm,
        request: async () => true,
        onAdded: { addListener: (fn) => { onPermAddedCb = fn; } },
      },
      tabs: {
        ...base.chromeApi.tabs,
        query: (async () => openTabs) as unknown as ChromeApiSubset['tabs']['query'],
        get: (async (id: number) => openTabs.find((t) => t.id === id) ?? openTabs[0]!) as unknown as ChromeApiSubset['tabs']['get'],
        sendMessage: (async (tabId: number, msg: unknown) => {
          const typed = msg as { type?: string };
          if (typed.type === 'floatplay:ping') {
            return pingAliveTabs.has(tabId) ? { ok: true, detector: true } : undefined;
          }
          if (typed.type === 'floatplay:stremioPing') {
            return pingAliveTabs.has(tabId) ? { ok: true, stremio: true } : undefined;
          }
          if (typed.type === 'floatplay:getVideoState') {
            if (!injectedTabs.has(tabId)) {
              throw new Error('Could not establish connection');
            }
            return {
              hasVideo: true,
              currentTime: 12,
              duration: 120,
              paused: false,
              title: 'Injected YT',
              subtitles: [],
            };
          }
          return { ok: true };
        }) as unknown as ChromeApiSubset['tabs']['sendMessage'],
        onActivated: { addListener: (fn: (info: { tabId: number }) => void) => { onActivatedCb = fn; } } as unknown as ChromeApiSubset['tabs']['onActivated'],
        onUpdated: { addListener: (fn: NonNullable<typeof onUpdatedCb>) => { onUpdatedCb = fn; } } as unknown as ChromeApiSubset['tabs']['onUpdated'],
      },
      scripting: {
        executeScript: async (inj) => {
          injections.push(inj);
          if (inj.files?.includes('content/videoDetector.js')) {
            injectedTabs.add(inj.target.tabId);
          }
          return [];
        },
      },
    };

    const rpc = createMockBackgroundRpc({ available: false });
    const ctrl = createBackgroundController({ chromeApi, rpcClient: rpc.rpcClient });
    ctrl.registerListeners();
    await ctrl.ready;

    // Trigger onInstalled while registerListeners() removeAll is still running to confirm serialized menu order.
    onInstalledCb?.();
    await flushAsync(40);
    assert.deepEqual(
      contextMenuLog,
      ['removeAll', 'create', 'create', 'removeAll', 'create', 'create'],
      'syncContextMenus must serialize removeAll/create without overlapping',
    );
    assert.equal(injections.filter((i) => i.target.tabId === 1 && i.files?.includes('content/videoDetector.js') && i.target.allFrames).length, 1);
    assert.equal(injections.filter((i) => i.target.tabId === 2 && i.files?.includes('content/videoDetector.js') && i.target.allFrames).length, 1);
    assert.equal(injections.filter((i) => i.target.tabId === 2 && i.files?.includes('content/stremioWebAdapter.js')).length, 1);
    assert.equal(injections.filter((i) => i.target.tabId === 1 && i.files?.includes('content/stremioWebAdapter.js')).length, 0);
    assert.equal(injections.filter((i) => i.target.tabId === 3 || i.target.tabId === 4 || i.target.tabId === 5).length, 0);

    injections.length = 0;
    onStartupCb?.();
    await flushAsync(20);
    assert.equal(injections.filter((i) => i.files?.includes('content/videoDetector.js')).length, 2);

    injections.length = 0;
    onPermAddedCb?.({ origins: ['<all_urls>'] });
    await flushAsync(20);
    assert.equal(injections.filter((i) => i.files?.includes('content/videoDetector.js')).length, 2);

    // 3. tabs.onActivated and tabs.onUpdated(status: 'complete') ping first and skip already-injected tabs.
    injections.length = 0;
    onActivatedCb?.({ tabId: 1 }); // alive -> skipped
    onUpdatedCb?.(1, { status: 'complete' }, openTabs[0]!); // alive -> skipped
    await flushAsync(20);
    assert.equal(injections.length, 0, 'tabs that answer floatplay:ping must not be re-injected');

    pingAliveTabs.clear();
    onActivatedCb?.({ tabId: 1 }); // missing -> injected
    await flushAsync(20);
    assert.equal(injections.filter((i) => i.target.tabId === 1 && i.files?.includes('content/videoDetector.js')).length, 1);

    injections.length = 0;
    onUpdatedCb?.(2, { status: 'complete' }, openTabs[1]!); // Stremio missing -> both injected
    await flushAsync(20);
    assert.equal(injections.filter((i) => i.target.tabId === 2 && i.files?.includes('content/videoDetector.js')).length, 1);
    assert.equal(injections.filter((i) => i.target.tabId === 2 && i.files?.includes('content/stremioWebAdapter.js')).length, 1);

    // 4. handleGetTabInfo reports hostPermissionMissing: true + tabOriginPattern when denied,
    //    AND still injects + reads videoState immediately via activeTab when the popup is open.
    injectedTabs.clear();
    injections.length = 0;
    hasSitePerm = false;
    const deniedInfo = await ctrl.handleGetTabInfo(1);
    assert.equal(deniedInfo.hostPermissionMissing, true);
    assert.equal(deniedInfo.tabOriginPattern, 'https://www.youtube.com/*');
    assert.equal(deniedInfo.videoState?.hasVideo, true);
    assert.equal(deniedInfo.videoState?.title, 'Injected YT');
    assert.equal(injections.filter((i) => i.target.tabId === 1 && i.files?.includes('content/videoDetector.js')).length, 1);

    injectedTabs.clear();
    injections.length = 0;
    hasSitePerm = true;
    const recoveredInfo = await ctrl.handleGetTabInfo(1);
    assert.equal(recoveredInfo.hostPermissionMissing, undefined);
    assert.equal(recoveredInfo.tabOriginPattern, 'https://www.youtube.com/*');
    assert.equal(recoveredInfo.videoState?.hasVideo, true);
    assert.equal(recoveredInfo.videoState?.title, 'Injected YT');
    assert.equal(injections.filter((i) => i.target.tabId === 1 && i.files?.includes('content/videoDetector.js')).length, 1);
  });

  it('videoDetector answers floatplay:ping, removes stale pill hosts, listens in capture phase, and shows pill on loadedmetadata under stationary cursor', async () => {
    const prevGlobals = {
      window: (globalThis as Record<string, unknown>).window,
      document: (globalThis as Record<string, unknown>).document,
      chrome: (globalThis as Record<string, unknown>).chrome,
      browser: (globalThis as Record<string, unknown>).browser,
      HTMLVideoElement: (globalThis as Record<string, unknown>).HTMLVideoElement,
      Element: (globalThis as Record<string, unknown>).Element,
      MutationObserver: (globalThis as Record<string, unknown>).MutationObserver,
      requestAnimationFrame: (globalThis as Record<string, unknown>).requestAnimationFrame,
    };

    type DetNode = {
      tagName: string;
      className: string;
      textContent: string;
      style: Record<string, string>;
      dataset: Record<string, string>;
      attrs: Record<string, string>;
      children: DetNode[];
      parentElement: DetNode | null;
      shadowRoot: DetNode | null;
      isConnected: boolean;
      paused: boolean;
      currentTime: number;
      duration: number;
      offsetWidth: number;
      appendChild: (c: DetNode) => DetNode;
      append: (...cs: DetNode[]) => void;
      removeChild: (c: DetNode) => DetNode;
      remove: () => void;
      setAttribute: (k: string, v: string) => void;
      getAttribute: (k: string) => string | null;
      hasAttribute: (k: string) => boolean;
      removeAttribute: (k: string) => void;
      addEventListener: () => void;
      removeEventListener: () => void;
      attachShadow: () => DetNode;
      querySelectorAll: () => DetNode[];
      getBoundingClientRect: () => { top: number; left: number; right: number; bottom: number; width: number; height: number };
    };
    const makeDetNode = (tagName: string): DetNode => {
      const node: DetNode = {
        tagName: tagName.toUpperCase(),
        className: '',
        textContent: '',
        style: { display: '' },
        dataset: {},
        attrs: {},
        children: [],
        parentElement: null,
        shadowRoot: null,
        isConnected: true,
        paused: true,
        currentTime: 0,
        duration: 120,
        offsetWidth: 168,
        appendChild(c) {
          c.parentElement = node;
          node.children.push(c);
          return c;
        },
        append(...cs) {
          for (const c of cs) node.appendChild(c);
        },
        removeChild(c) {
          node.children = node.children.filter((x) => x !== c);
          if (c.parentElement === node) c.parentElement = null;
          return c;
        },
        remove() {
          node.parentElement?.removeChild(node);
        },
        setAttribute(k, v) {
          node.attrs[k] = v;
        },
        getAttribute(k) {
          return node.attrs[k] ?? null;
        },
        hasAttribute(k) {
          return k in node.attrs;
        },
        removeAttribute(k) {
          delete node.attrs[k];
        },
        addEventListener() {},
        removeEventListener() {},
        attachShadow() {
          const sr = makeDetNode('#shadow');
          node.shadowRoot = sr;
          return sr;
        },
        querySelectorAll() {
          return [];
        },
        getBoundingClientRect: () => ({ top: 0, left: 0, right: 640, bottom: 360, width: 640, height: 360 }),
      };
      return node;
    };

    class MiniElement {}
    class MiniVideo extends MiniElement {}
    class MiniObserver {
      observe() {}
      disconnect() {}
    }

    const body = makeDetNode('body');
    const head = makeDetNode('head');
    const stalePill = makeDetNode('div');
    stalePill.setAttribute('data-floatplay-pill-host', 'true');
    body.appendChild(stalePill);

    const video = makeDetNode('video');
    let videoAdded = false;
    const docListeners = new Map<string, Array<{ fn: (e: unknown) => void; capture: boolean }>>();
    const msgListeners: Array<(msg: unknown, sender: unknown, sendResponse: (r?: unknown) => void) => boolean> = [];

    try {
      (globalThis as Record<string, unknown>).Element = MiniElement;
      (globalThis as Record<string, unknown>).HTMLVideoElement = MiniVideo;
      (globalThis as Record<string, unknown>).MutationObserver = MiniObserver;
      (globalThis as Record<string, unknown>).requestAnimationFrame = (cb: () => void) => {
        cb();
        return 1;
      };
      (globalThis as Record<string, unknown>).window = {
        location: { hostname: 'www.youtube.com', href: 'https://www.youtube.com/watch?v=hoverFix1' },
        innerWidth: 1280,
        innerHeight: 720,
        addEventListener: () => {},
        getComputedStyle: () => ({ display: 'block', visibility: 'visible', opacity: '1' }),
      };
      (globalThis as Record<string, unknown>).document = {
        hidden: false,
        title: 'Hover Fix',
        URL: 'https://www.youtube.com/watch?v=hoverFix1',
        head,
        body,
        documentElement: body,
        createElement: (tag: string) => makeDetNode(tag),
        createElementNS: (_ns: string, tag: string) => makeDetNode(tag),
        querySelector: (sel: string) => (sel === 'video' && videoAdded ? video : null),
        querySelectorAll: (sel: string) => {
          if (sel === 'video') return videoAdded ? [video] : [];
          if (sel === '[data-floatplay-pill-host="true"]') {
            return body.children.filter((c) => c.attrs['data-floatplay-pill-host'] === 'true');
          }
          return [];
        },
        addEventListener: (name: string, fn: (e: unknown) => void, opts?: boolean | { capture?: boolean }) => {
          const capture = typeof opts === 'boolean' ? opts : Boolean(opts?.capture);
          const arr = docListeners.get(name) ?? [];
          arr.push({ fn, capture });
          docListeners.set(name, arr);
        },
        removeEventListener: () => {},
      };
      (globalThis as Record<string, unknown>).browser = {
        runtime: {
          getURL: (p: string) => `moz-extension://test-hover/${p}`,
          onMessage: { addListener: (fn: (typeof msgListeners)[number]) => msgListeners.push(fn) },
          sendMessage: async () => ({ ok: true, available: false }),
        },
        storage: {
          local: { get: () => Promise.resolve({ extensionEnabled: true }) },
          onChanged: { addListener: () => {} },
        },
      };
      (globalThis as Record<string, unknown>).chrome = undefined;

      await import(`../src/content/videoDetector.ts?hoverFix=${Date.now()}`);

      assert.equal(stalePill.parentElement, null, 'stale pill host from previous instance must be removed on init');
      assert.ok(docListeners.get('mousemove')?.some((l) => l.capture), 'mousemove listener must use capture phase');
      assert.ok(docListeners.get('pointermove')?.some((l) => l.capture), 'pointermove listener must use capture phase');

      // floatplay:ping reply
      const onMsg = msgListeners.at(-1)!;
      let pingResp: unknown;
      onMsg({ type: 'floatplay:ping' }, {}, (r) => {
        pingResp = r;
      });
      assert.deepEqual(pingResp, { ok: true, detector: true });

      // Cursor hovers while no <video> is present yet, then loadedmetadata fires -> pill appears!
      for (const l of docListeners.get('pointermove') ?? []) {
        l.fn({ clientX: 200, clientY: 180 });
      }
      assert.equal(body.children.find((c) => c.attrs['data-floatplay-pill-host'] === 'true'), undefined);

      Object.setPrototypeOf(video, MiniVideo.prototype);
      videoAdded = true;
      for (const l of docListeners.get('loadedmetadata') ?? []) {
        l.fn({ target: video });
      }
      const mountedPill = body.children.find((c) => c.attrs['data-floatplay-pill-host'] === 'true');
      assert.ok(mountedPill, 'pill host must mount when loadedmetadata fires under a stationary cursor');
      assert.equal(mountedPill!.style.display, 'block');
    } finally {
      (globalThis as Record<string, unknown>).window = prevGlobals.window;
      (globalThis as Record<string, unknown>).document = prevGlobals.document;
      (globalThis as Record<string, unknown>).chrome = prevGlobals.chrome;
      (globalThis as Record<string, unknown>).browser = prevGlobals.browser;
      (globalThis as Record<string, unknown>).HTMLVideoElement = prevGlobals.HTMLVideoElement;
      (globalThis as Record<string, unknown>).Element = prevGlobals.Element;
      (globalThis as Record<string, unknown>).MutationObserver = prevGlobals.MutationObserver;
      (globalThis as Record<string, unknown>).requestAnimationFrame = prevGlobals.requestAnimationFrame;
    }
  });

  it('refreshes Stremio metadata on SPA episode transitions instead of reusing stale stremioCache', async () => {
    let activeEpisode = 1;
    let failCollect = false;
    let collectCount = 0;
    let onClickedListener:
      | ((info: chrome.contextMenus.OnClickData, tab?: chrome.tabs.Tab) => void)
      | undefined;

    const base = createMockChromeApi({
      tabUrl: 'https://web.stremio.com/#/player/series',
      tabTitle: 'Stremio Web',
    });

    const chromeApi: ChromeApiSubset = {
      ...base.chromeApi,
      tabs: {
        ...base.chromeApi.tabs,
        sendMessage: (async (_tabId: number, message: unknown) => {
          const typed = message as { type?: string };
          if (typed.type === 'floatplay:collectStremioMedia') {
            collectCount += 1;
            if (failCollect) {
              throw new Error('Content script unavailable');
            }
            const ep = activeEpisode;
            const url = `https://cdn.debrid.example/show-s01e0${ep}.mkv`;
            return {
              stremio: {
                isStremioWeb: true,
                route: 'player' as const,
                mediaType: 'series' as const,
                imdbId: 'tt0944947',
                season: 1,
                episode: ep,
                title: `Game of Thrones S01E0${ep}`,
                streamUrl: url,
                subtitles: [
                  {
                    url: `https://subs.example/got-s01e0${ep}.srt`,
                    lang: 'eng',
                    label: `GoT Ep${ep} English`,
                    source: 'stremio' as const,
                  },
                ],
              },
              payload: {
                url,
                title: `Game of Thrones S01E0${ep}`,
                imdbId: 'tt0944947',
                season: 1,
                episode: ep,
                sourceOrigin: 'stremio-web',
              },
            };
          }
          if (typed.type === 'floatplay:captureContextVideo') {
            return { ok: false };
          }
          return { ok: true };
        }) as unknown as ChromeApiSubset['tabs']['sendMessage'],
      },
      contextMenus: {
        removeAll: (cb?: () => void) => cb?.(),
        create: () => 'floatplay-stremio-popout',
        onClicked: {
          addListener: (fn: typeof onClickedListener) => {
            onClickedListener = fn;
          },
        } as unknown as NonNullable<ChromeApiSubset['contextMenus']>['onClicked'],
      },
    };

    const openedPayloads: OpenMediaPayload[] = [];
    const baseRpc = createMockBackgroundRpc({ available: true });
    const rpcClient: BackgroundRpcClient = {
      ...baseRpc.rpcClient,
      isConnected: () => true,
      open: async (payload) => {
        openedPayloads.push(payload);
      },
    };

    const controller = createBackgroundController({ chromeApi, rpcClient });
    controller.registerListeners();

    const stremioTab = {
      id: 42,
      url: 'https://web.stremio.com/#/player/series',
      title: 'Stremio Web',
    } as chrome.tabs.Tab;

    // 1. Pop out Episode 1 -> populates stremioCache for tab 42 with S01E01
    const ep1Res = await controller.handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: stremioTab.url,
      },
      stremioTab,
    );
    assert.equal(ep1Res.ok, true);
    assert.equal(openedPayloads.at(-1)?.imdbId, 'tt0944947');
    assert.equal(openedPayloads.at(-1)?.season, 1);
    assert.equal(openedPayloads.at(-1)?.episode, 1);
    assert.equal(openedPayloads.at(-1)?.url, 'https://cdn.debrid.example/show-s01e01.mkv');
    assert.equal(collectCount, 1);

    // 2. SPA navigates to Episode 2 before stremioCache is updated; keyboard shortcut / pop-out without explicit payload must re-query
    activeEpisode = 2;
    const ep2Res = await controller.handlePopOut(
      {
        type: 'floatplay:popOut',
        pageUrl: 'https://web.stremio.com/#/player/series-ep2',
      },
      stremioTab,
    );
    assert.equal(ep2Res.ok, true);
    assert.equal(collectCount, 2);
    assert.equal(openedPayloads.at(-1)?.imdbId, 'tt0944947');
    assert.equal(openedPayloads.at(-1)?.season, 1);
    assert.equal(openedPayloads.at(-1)?.episode, 2);
    assert.equal(openedPayloads.at(-1)?.url, 'https://cdn.debrid.example/show-s01e02.mkv');

    // 3. SPA navigates to Episode 3 detail card; contextMenus.onClicked with a stream link lacking episode info must refresh stremioCache
    activeEpisode = 3;
    const ep3LinkB64 = Buffer.from(
      JSON.stringify({ url: 'https://cdn.debrid.example/card-s01e03.mkv' }),
      'utf8',
    ).toString('base64url');
    onClickedListener?.(
      {
        menuItemId: 'floatplay-stremio-popout',
        editable: false,
        pageUrl: 'https://web.stremio.com/#/detail/series/tt0944947',
        linkUrl: `https://web.stremio.com/#/player/${ep3LinkB64}`,
      },
      {
        id: 42,
        url: 'https://web.stremio.com/#/detail/series/tt0944947',
        title: 'Game of Thrones',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(collectCount, 3);
    assert.equal(openedPayloads.at(-1)?.url, 'https://cdn.debrid.example/card-s01e03.mkv');
    assert.equal(openedPayloads.at(-1)?.imdbId, 'tt0944947');
    assert.equal(openedPayloads.at(-1)?.season, 1);
    assert.equal(openedPayloads.at(-1)?.episode, 3);
    assert.equal(openedPayloads.at(-1)?.subtitles?.length, 1);

    // 4. Right-clicking a movie link on the same tab (even when refresh fails and stremioCache still holds Series A) must NOT leak Series A metadata
    failCollect = true;
    const movieLinkB64 = Buffer.from(
      JSON.stringify({ url: 'https://cdn.debrid.example/the-matrix.mkv' }),
      'utf8',
    ).toString('base64url');
    onClickedListener?.(
      {
        menuItemId: 'floatplay-stremio-popout',
        editable: false,
        pageUrl: 'https://web.stremio.com/#/detail/movie/tt0133093',
        linkUrl: `https://web.stremio.com/#/player/${movieLinkB64}/movie/tt0133093`,
      },
      {
        id: 42,
        url: 'https://web.stremio.com/#/detail/movie/tt0133093',
        title: 'The Matrix',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(collectCount, 4);
    assert.equal(openedPayloads.at(-1)?.url, 'https://cdn.debrid.example/the-matrix.mkv');
    assert.equal(openedPayloads.at(-1)?.imdbId, 'tt0133093');
    assert.equal(openedPayloads.at(-1)?.season, undefined);
    assert.equal(openedPayloads.at(-1)?.episode, undefined);
    assert.equal(openedPayloads.at(-1)?.title, 'The Matrix');
    assert.equal(openedPayloads.at(-1)?.subtitles, undefined);
  });

  it('queues links and active tab video via QUEUE_CONTEXT_MENU_ID and handleAddToQueue without pausing or altering activeSession', async () => {
    let onClickedListener:
      | ((info: chrome.contextMenus.OnClickData, tab?: chrome.tabs.Tab) => void)
      | undefined;
    const sentTabMessages: unknown[] = [];
    const queuedCalls: Array<{
      payload: OpenMediaPayload;
      options: { resolveWithYtdlp?: boolean; playNext?: boolean; wakeFallback?: string } | undefined;
    }> = [];

    const base = createMockChromeApi({
      tabUrl: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
      tabTitle: 'Active YT Tab',
    });

    const chromeApi: ChromeApiSubset = {
      ...base.chromeApi,
      tabs: {
        ...base.chromeApi.tabs,
        query: async () => [
          {
            id: 77,
            active: true,
            url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
            title: 'Active YT Tab',
          } as chrome.tabs.Tab,
        ],
        sendMessage: (async (_tabId: number, message: unknown) => {
          sentTabMessages.push(message);
          const msg = message as { type?: string };
          if (msg.type === 'floatplay:getVideoState') {
            return {
              hasVideo: true,
              currentTime: 35,
              duration: 212,
              paused: false,
              subtitles: [],
            };
          }
          if (msg.type === 'floatplay:captureContextVideo') {
            return {
              ok: true,
              videoSrc: 'https://cdn.example.com/clip.mp4',
              isLive: false,
              pageTitle: 'Captured Clip',
            };
          }
          return { ok: true };
        }) as unknown as ChromeApiSubset['tabs']['sendMessage'],
      },
      contextMenus: {
        create: (_props: chrome.contextMenus.CreateProperties, cb?: () => void) => {
          cb?.();
          return 'id';
        },
        removeAll: (cb?: () => void) => {
          cb?.();
        },
        onClicked: {
          addListener: (fn: (info: chrome.contextMenus.OnClickData, tab?: chrome.tabs.Tab) => void) => {
            onClickedListener = fn;
          },
        } as unknown as NonNullable<ChromeApiSubset['contextMenus']>['onClicked'],
      },
    };

    const rpc = createMockBackgroundRpc({ available: true });
    rpc.rpcClient.addToQueue = async (payload, options) => {
      queuedCalls.push({ payload, options });
      return { ok: true, queueLength: queuedCalls.length };
    };

    const controller = createBackgroundController({
      chromeApi,
      rpcClient: rpc.rpcClient,
    });
    controller.registerListeners();

    // 1. Popup handleAddToQueue uses active tab without pausing or setting activeSession.
    const popupRes = await controller.handleAddToQueue({
      type: 'floatplay:addToQueue',
      playNext: true,
    });
    assert.equal(popupRes.ok, true);
    assert.equal(popupRes.queueLength, 1);
    assert.equal(controller.getActiveSession(), null);
    assert.equal(
      sentTabMessages.some((m) => (m as { type?: string }).type === 'floatplay:pauseVideo'),
      false,
    );
    assert.equal(queuedCalls[0]!.payload.url, 'https://www.youtube.com/watch?v=dQw4w9WgXcQ');
    assert.equal(queuedCalls[0]!.options?.playNext, true);
    assert.equal(queuedCalls[0]!.options?.resolveWithYtdlp, true);
    assert.equal(queuedCalls[0]!.options?.wakeFallback, 'queue');

    // 2. Right-clicking a YouTube link on an unrelated page queues the link URL, NOT tab.url.
    onClickedListener?.(
      {
        menuItemId: QUEUE_CONTEXT_MENU_ID,
        editable: false,
        pageUrl: 'https://news.ycombinator.com/',
        linkUrl: 'https://www.youtube.com/watch?v=9bZkp7q19f0',
      },
      {
        id: 88,
        url: 'https://news.ycombinator.com/',
        title: 'HN',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(queuedCalls.length, 2);
    assert.equal(queuedCalls[1]!.payload.url, 'https://www.youtube.com/watch?v=9bZkp7q19f0');
    assert.equal(queuedCalls[1]!.options?.resolveWithYtdlp, true);

    // 3. Right-clicking a direct .mp4 link queues it with resolveWithYtdlp: false.
    onClickedListener?.(
      {
        menuItemId: QUEUE_CONTEXT_MENU_ID,
        editable: false,
        pageUrl: 'https://example.org/videos',
        linkUrl: 'https://cdn.example.org/movie.mp4',
      },
      {
        id: 89,
        url: 'https://example.org/videos',
        title: 'Videos',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(queuedCalls.length, 3);
    assert.equal(queuedCalls[2]!.payload.url, 'https://cdn.example.org/movie.mp4');
    assert.equal(queuedCalls[2]!.options?.resolveWithYtdlp, false);

    // 4. Right-clicking a <video> on any HTTP(S) page captures src without pausing or touching activeSession.
    onClickedListener?.(
      {
        menuItemId: QUEUE_CONTEXT_MENU_ID,
        editable: false,
        mediaType: 'video',
        pageUrl: 'https://example.org/watch',
      },
      {
        id: 90,
        url: 'https://example.org/watch',
        title: 'Watch Page',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(queuedCalls.length, 4);
    assert.equal(queuedCalls[3]!.payload.url, 'https://cdn.example.com/clip.mp4');
    assert.equal(controller.getActiveSession(), null);
    assert.equal(
      sentTabMessages.some((m) => (m as { type?: string }).type === 'floatplay:pauseVideo'),
      false,
    );

    // 5. Right-clicking a non-player Stremio link (#/detail/...) must NOT queue cached active episode.
    controller.stremioCache.set(91, {
      stremio: {
        isStremioWeb: true,
        route: 'player',
        mediaType: 'series',
        imdbId: 'tt0944947',
        season: 1,
        episode: 1,
        title: 'Cached Active Episode',
        streamUrl: 'https://cdn.debrid.example/cached-ep1.mkv',
        subtitles: [],
      },
      payload: {
        url: 'https://cdn.debrid.example/cached-ep1.mkv',
        imdbId: 'tt0944947',
        season: 1,
        episode: 1,
        title: 'Cached Active Episode',
        sourceOrigin: 'stremio-web',
      },
      updatedAt: Date.now(),
    });
    const beforeCount = queuedCalls.length;
    onClickedListener?.(
      {
        menuItemId: QUEUE_CONTEXT_MENU_ID,
        editable: false,
        pageUrl: 'https://web.stremio.com/#/discover',
        linkUrl: 'https://web.stremio.com/#/detail/series/tt0903747',
      },
      {
        id: 91,
        url: 'https://web.stremio.com/#/discover',
        title: 'Stremio Discover',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(queuedCalls.length, beforeCount);
  });

  it('isolates queued video titles across link context menus, Popup SPA navigation, Stremio tabs, and preserves playback on capture', async () => {
    // 1. Generic SPA prefers live document.title over stale SSR og:title.
    const spaDoc = {
      title: 'Second Video Title',
      querySelector: (sel: string) =>
        sel === 'meta[property="og:title"]'
          ? { getAttribute: () => 'First SSR Video Title' }
          : null,
    };
    assert.equal(extractBestPageTitle(spaDoc, 'videos.example.com'), 'Second Video Title');
    assert.equal(
      extractBestPageTitle(
        {
          title: '   ',
          querySelector: (sel: string) =>
            sel === 'meta[property="og:title"]'
              ? { getAttribute: () => 'Fallback OG Title' }
              : null,
        },
        'videos.example.com',
      ),
      'Fallback OG Title',
    );

    // 2. YouTube non-watch pathname ignores stale hidden h1.ytd-watch-metadata.
    const ytHomeDoc = {
      title: 'YouTube',
      querySelector: (sel: string) =>
        sel.includes('ytd-watch-metadata')
          ? { textContent: 'Old Popped Out Video' }
          : null,
    };
    assert.equal(extractBestPageTitle(ytHomeDoc, 'www.youtube.com', '/'), '');
    assert.equal(
      extractBestPageTitle(ytHomeDoc, 'www.youtube.com', '/watch'),
      'Old Popped Out Video',
    );

    // 3. extractTitleFromLinkElement reads nearby card #video-title, prefers title over aria-label, skips pure durations.
    assert.equal(
      extractTitleFromLinkElement(
        {
          href: 'https://www.youtube.com/watch?v=9bZkp7q19f0',
          title: '',
          textContent: '10:24',
          getAttribute: () => null,
          closest: (sel: string) =>
            sel.includes('ytd-rich-item-renderer')
              ? {
                  querySelector: (inner: string) =>
                    inner.includes('#video-title')
                      ? { getAttribute: () => 'Card Video Title', textContent: 'Card Video Title' }
                      : null,
                }
              : null,
        },
        'https://www.youtube.com/watch?v=9bZkp7q19f0',
      ),
      'Card Video Title',
    );
    assert.equal(
      extractTitleFromLinkElement({
        title: 'Clean Anchor Title',
        getAttribute: (name: string) =>
          name === 'title'
            ? 'Clean Anchor Title'
            : name === 'aria-label'
              ? 'Clean Anchor Title by Channel 3 days ago 12 minutes'
              : null,
        textContent: '12:34',
      }),
      'Clean Anchor Title',
    );
    assert.equal(
      extractTitleFromLinkElement({
        textContent: '12:34',
        getAttribute: () => null,
      }),
      undefined,
    );

    // 4. resolvePopOutPayload never leaks Stremio metadata onto unrelated non-Stremio URLs.
    const emptyRing = new TabStreamRingBuffer(5);
    const leakedStremioState = {
      stremio: {
        isStremioWeb: true,
        route: 'player' as const,
        mediaType: 'series' as const,
        imdbId: 'tt0944947',
        season: 1,
        episode: 4,
        title: 'Game of Thrones S01E04',
        streamUrl: 'https://cdn.debrid.example/got-s01e04.mkv',
        subtitles: [],
      },
      payload: {
        url: 'https://cdn.debrid.example/got-s01e04.mkv',
        imdbId: 'tt0944947',
        season: 1,
        episode: 4,
        title: 'Game of Thrones S01E04',
        sourceOrigin: 'stremio-web',
      },
      updatedAt: Date.now(),
    };
    const ytResolved = resolvePopOutPayload({
      tabId: 12,
      pageUrl: 'https://www.youtube.com/watch?v=9bZkp7q19f0',
      ringBuffer: emptyRing,
      stremioState: leakedStremioState,
    });
    assert.equal(ytResolved?.payload.url, 'https://www.youtube.com/watch?v=9bZkp7q19f0');
    assert.equal(ytResolved?.payload.title, undefined);
    assert.equal(ytResolved?.payload.imdbId, undefined);
    assert.equal(ytResolved?.payload.season, undefined);
    assert.equal(ytResolved?.payload.episode, undefined);

    const directPrefResolved = resolvePopOutPayload({
      tabId: 12,
      pageUrl: 'https://example.org/videos',
      preferredStreamUrl: 'https://cdn.example.org/other.mp4',
      ringBuffer: emptyRing,
      stremioState: leakedStremioState,
    });
    assert.equal(directPrefResolved?.payload.url, 'https://cdn.example.org/other.mp4');
    assert.equal(directPrefResolved?.payload.title, undefined);
    assert.equal(directPrefResolved?.payload.imdbId, undefined);

    // 5. background.ts context menu & Popup queue title isolation.
    let onClickedListener:
      | ((info: chrome.contextMenus.OnClickData, tab?: chrome.tabs.Tab) => void)
      | undefined;
    const sentTabMessages: Array<{ tabId: number; message: unknown }> = [];
    const queuedCalls: Array<{
      payload: OpenMediaPayload;
      options: { resolveWithYtdlp?: boolean; playNext?: boolean; wakeFallback?: string } | undefined;
    }> = [];
    let mockLinkTitle: string | undefined;
    let mockVideoStateTitle: string | undefined = 'Fresh SPA Video B';

    const base = createMockChromeApi({
      tabUrl: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
      tabTitle: 'First Popped Out Video',
    });

    const chromeApi: ChromeApiSubset = {
      ...base.chromeApi,
      tabs: {
        ...base.chromeApi.tabs,
        query: async () => [
          {
            id: 50,
            active: true,
            url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
            title: 'Stale Tab Title A',
          } as chrome.tabs.Tab,
        ],
        sendMessage: (async (tabId: number, message: unknown) => {
          sentTabMessages.push({ tabId, message });
          const msg = message as { type?: string; preservePlayback?: boolean; linkUrl?: string };
          if (msg.type === 'floatplay:getVideoState') {
            return {
              hasVideo: true,
              currentTime: 10,
              duration: 200,
              paused: false,
              title: mockVideoStateTitle,
              subtitles: [],
            };
          }
          if (msg.type === 'floatplay:captureContextVideo') {
            if (msg.linkUrl) {
              return {
                ok: true,
                ...(mockLinkTitle ? { linkTitle: mockLinkTitle } : {}),
              };
            }
            return {
              ok: true,
              videoSrc: 'https://cdn.example.com/current.mp4',
              isLive: false,
              pageTitle: 'Current Page Video',
            };
          }
          return { ok: true };
        }) as unknown as ChromeApiSubset['tabs']['sendMessage'],
      },
      contextMenus: {
        create: (_props: chrome.contextMenus.CreateProperties, cb?: () => void) => {
          cb?.();
          return 'id';
        },
        removeAll: (cb?: () => void) => {
          cb?.();
        },
        onClicked: {
          addListener: (fn: (info: chrome.contextMenus.OnClickData, tab?: chrome.tabs.Tab) => void) => {
            onClickedListener = fn;
          },
        } as unknown as NonNullable<ChromeApiSubset['contextMenus']>['onClicked'],
      },
    };

    const rpc = createMockBackgroundRpc({ available: true });
    rpc.rpcClient.addToQueue = async (payload, options) => {
      queuedCalls.push({ payload, options });
      return { ok: true, queueLength: queuedCalls.length };
    };

    const controller = createBackgroundController({
      chromeApi,
      rpcClient: rpc.rpcClient,
    });
    controller.registerListeners();

    // 5a. Popup + Queue prefers fresh videoState.title over stale tab.title.
    const popupRes = await controller.handleAddToQueue({ type: 'floatplay:addToQueue' });
    assert.equal(popupRes.ok, true);
    assert.equal(queuedCalls[0]!.payload.title, 'Fresh SPA Video B');

    // 5b. Right-clicking a link without extracted linkTitle leaves payload.title undefined (never tab.title!).
    mockLinkTitle = undefined;
    onClickedListener?.(
      {
        menuItemId: QUEUE_CONTEXT_MENU_ID,
        editable: false,
        pageUrl: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
        linkUrl: 'https://www.youtube.com/watch?v=9bZkp7q19f0',
      },
      {
        id: 50,
        url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
        title: 'First Popped Out Video',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(queuedCalls.length, 2);
    assert.equal(queuedCalls[1]!.payload.url, 'https://www.youtube.com/watch?v=9bZkp7q19f0');
    assert.equal(queuedCalls[1]!.payload.title, undefined);
    const linkCaptureMsg = sentTabMessages.find(
      (m) => (m.message as { linkUrl?: string }).linkUrl === 'https://www.youtube.com/watch?v=9bZkp7q19f0',
    )?.message as { preservePlayback?: boolean } | undefined;
    assert.equal(linkCaptureMsg?.preservePlayback, true);

    // 5c. Right-clicking a link WITH extracted linkTitle uses linkTitle (not tab.title).
    mockLinkTitle = 'Actual Linked Video';
    onClickedListener?.(
      {
        menuItemId: QUEUE_CONTEXT_MENU_ID,
        editable: false,
        pageUrl: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
        linkUrl: 'https://www.youtube.com/watch?v=kJQP7kiw5Fk',
      },
      {
        id: 50,
        url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
        title: 'First Popped Out Video',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(queuedCalls.length, 3);
    assert.equal(queuedCalls[2]!.payload.title, 'Actual Linked Video');

    // 5d. Right-clicking a video/page sends preservePlayback: true.
    onClickedListener?.(
      {
        menuItemId: QUEUE_CONTEXT_MENU_ID,
        editable: false,
        mediaType: 'video',
        pageUrl: 'https://example.org/watch',
      },
      {
        id: 55,
        url: 'https://example.org/watch',
        title: 'Watch Page',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(queuedCalls.length, 4);
    const videoCaptureMsg = sentTabMessages.find((m) => m.tabId === 55)?.message as
      | { type?: string; preservePlayback?: boolean }
      | undefined;
    assert.equal(videoCaptureMsg?.type, 'floatplay:captureContextVideo');
    assert.equal(videoCaptureMsg?.preservePlayback, true);

    // 5e. Right-clicking an external link on a Stremio tab does NOT leak stremioCache title/imdbId.
    controller.stremioCache.set(60, leakedStremioState);
    controller.ringBuffer.record(
      60,
      classifyStreamUrl('https://cdn.example.com/active-tab-stream.m3u8')!,
      { Referer: 'https://web.stremio.com/' },
      100,
    );
    mockLinkTitle = undefined;
    onClickedListener?.(
      {
        menuItemId: QUEUE_CONTEXT_MENU_ID,
        editable: false,
        pageUrl: 'https://web.stremio.com/#/player/abc',
        linkUrl: 'https://other.example.com/watch/999',
      },
      {
        id: 60,
        url: 'https://web.stremio.com/#/player/abc',
        title: 'Game of Thrones S01E04',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(queuedCalls.length, 5);
    assert.equal(queuedCalls[4]!.payload.url, 'https://other.example.com/watch/999');
    assert.equal(queuedCalls[4]!.payload.title, undefined);
    assert.equal(queuedCalls[4]!.payload.imdbId, undefined);

    // 5f. Stremio #/player/... link WITHOUT imdbId must NOT inherit cachedStremio.title.
    const noImdbSeg = Buffer.from(
      JSON.stringify({ url: 'https://cdn.debrid.example/mystery.mkv' }),
      'utf8',
    ).toString('base64url');
    onClickedListener?.(
      {
        menuItemId: QUEUE_CONTEXT_MENU_ID,
        editable: false,
        pageUrl: 'https://web.stremio.com/#/detail/series/tt0944947',
        linkUrl: `https://web.stremio.com/#/player/${noImdbSeg}`,
      },
      {
        id: 60,
        url: 'https://web.stremio.com/#/detail/series/tt0944947',
        title: 'Game of Thrones S01E04',
      } as chrome.tabs.Tab,
    );
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(queuedCalls.length, 6);
    assert.equal(queuedCalls[5]!.payload.url, 'https://cdn.debrid.example/mystery.mkv');
    assert.equal(queuedCalls[5]!.payload.title, undefined);

    // 5g. handleAddToQueue with explicit pageUrl != tab.url and no pageTitle never borrows tab.title or ringBuffer.
    mockVideoStateTitle = 'Should Not Leak';
    const crossRes = await controller.handleAddToQueue(
      {
        type: 'floatplay:addToQueue',
        pageUrl: 'https://another.example.com/video',
      },
      {
        id: 60,
        url: 'https://web.stremio.com/#/player/abc',
        title: 'Game of Thrones S01E04',
      } as chrome.tabs.Tab,
    );
    assert.equal(crossRes.ok, true);
    assert.equal(queuedCalls[6]!.payload.url, 'https://another.example.com/video');
    assert.equal(queuedCalls[6]!.payload.title, undefined);
  });

  it('videoDetector preservePlayback capture neither pauses video nor overwrites __floatplayLastPoppedVideo and captures right-clicked link titles', async () => {
    const docListeners = new Map<string, Array<(e: unknown) => void>>();
    const runtimeMessageListeners: Array<
      (msg: unknown, sender: unknown, sendResponse: (res?: unknown) => void) => boolean
    > = [];
    const origGlobalDoc = (globalThis as { document?: unknown }).document;
    const origGlobalWin = (globalThis as { window?: unknown }).window;
    const origGlobalChrome = (globalThis as { chrome?: unknown }).chrome;
    const origGlobalElem = (globalThis as { Element?: unknown }).Element;
    const origGlobalVideo = (globalThis as { HTMLVideoElement?: unknown }).HTMLVideoElement;
    const origGlobalMO = (globalThis as { MutationObserver?: unknown }).MutationObserver;

    class MockMutationObserver {
      observe() {}
      disconnect() {}
    }

    class MockElement {
      closest?: (sel: string) => MockElement | null;
      getAttribute(_name: string): string | null {
        return null;
      }
      setAttribute(_name: string, _value: string) {}
      hasAttribute(_name: string) {
        return false;
      }
      textContent?: string | null;
      href?: string;
    }
    class MockVideo extends MockElement {
      isConnected = true;
      paused = false;
      ended = false;
      readyState = 4;
      currentTime = 12;
      duration = 120;
      currentSrc = 'https://cdn.example.com/live-playing.mp4';
      style: Record<string, string> = {};
      ownerDocument = { URL: 'https://www.youtube.com/watch?v=firstVideo11' };
      pause() {
        this.paused = true;
      }
      querySelectorAll() {
        return [];
      }
      getBoundingClientRect() {
        return { top: 0, left: 0, right: 640, bottom: 360, width: 640, height: 360 };
      }
    }

    const firstPoppedVideo = new MockVideo();
    const playingVideo = new MockVideo();
    const mockLink = new MockElement();
    mockLink.href = 'https://www.youtube.com/watch?v=secondVid22';
    mockLink.getAttribute = (name: string) =>
      name === 'href' ? '/watch?v=secondVid22' : null;
    mockLink.closest = (sel: string) => {
      if (sel === 'a[href]') return mockLink;
      if (sel.includes('ytd-rich-item-renderer')) {
        return {
          querySelector: (inner: string) =>
            inner.includes('#video-title')
              ? { getAttribute: () => 'Second Card Title', textContent: 'Second Card Title' }
              : null,
        } as unknown as MockElement;
      }
      return null;
    };

    const mockWindow: Record<string, unknown> = {
      location: {
        href: 'https://www.youtube.com/watch?v=firstVideo11',
        hostname: 'www.youtube.com',
        pathname: '/watch',
      },
      innerWidth: 1280,
      innerHeight: 720,
      __floatplayLastPoppedVideo: firstPoppedVideo,
      addEventListener: () => {},
      getComputedStyle: () => ({ display: 'block', visibility: 'visible', opacity: '1' }),
    };

    const mockDocument: Record<string, unknown> = {
      title: 'First Video - YouTube',
      URL: 'https://www.youtube.com/watch?v=firstVideo11',
      documentElement: null,
      head: null,
      body: { appendChild: () => {} },
      createElement: () => ({
        style: {},
        setAttribute: () => {},
        appendChild: () => {},
        append: () => {},
        addEventListener: () => {},
        attachShadow: () => ({ append: () => {} }),
        dataset: {},
        offsetWidth: 100,
      }),
      createElementNS: () => ({
        setAttribute: () => {},
        append: () => {},
      }),
      querySelector: () => null,
      querySelectorAll: (sel: string) => (sel === 'video' ? [playingVideo] : []),
      addEventListener: (name: string, fn: (e: unknown) => void) => {
        const list = docListeners.get(name) ?? [];
        list.push(fn);
        docListeners.set(name, list);
      },
    };

    (globalThis as { Element?: unknown }).Element = MockElement;
    (globalThis as { HTMLVideoElement?: unknown }).HTMLVideoElement = MockVideo;
    (globalThis as { MutationObserver?: unknown }).MutationObserver = MockMutationObserver;
    (globalThis as { window?: unknown }).window = mockWindow;
    (globalThis as { document?: unknown }).document = mockDocument;
    (globalThis as { chrome?: unknown }).chrome = {
      runtime: {
        onMessage: {
          addListener: (
            fn: (msg: unknown, sender: unknown, sendResponse: (res?: unknown) => void) => boolean,
          ) => {
            runtimeMessageListeners.push(fn);
          },
        },
      },
    };

    try {
      await import(`../src/content/videoDetector.ts?queuePreserve=${Date.now()}`);
      const onMessage = runtimeMessageListeners[0]!;
      assert.ok(onMessage);

      // Right-click a card link, then request preservePlayback capture for that link.
      for (const fn of docListeners.get('contextmenu') ?? []) {
        fn({ target: mockLink, clientX: 100, clientY: 100 });
      }
      let linkRes: Record<string, unknown> | undefined;
      onMessage(
        {
          type: 'floatplay:captureContextVideo',
          preservePlayback: true,
          linkUrl: 'https://www.youtube.com/watch?v=secondVid22',
        },
        {},
        (res) => {
          linkRes = res as Record<string, unknown>;
        },
      );
      assert.deepEqual(linkRes, {
        ok: true,
        linkTitle: 'Second Card Title',
        thumbnailUrl: 'https://i.ytimg.com/vi/secondVid22/mqdefault.jpg',
      });
      assert.equal(playingVideo.paused, false);
      assert.equal(mockWindow.__floatplayLastPoppedVideo, firstPoppedVideo);

      // Preserve-playback capture without linkUrl must not pause or overwrite lastPoppedVideo.
      let pageRes: Record<string, unknown> | undefined;
      onMessage(
        { type: 'floatplay:captureContextVideo', preservePlayback: true },
        {},
        (res) => {
          pageRes = res as Record<string, unknown>;
        },
      );
      assert.equal(pageRes?.ok, true);
      assert.equal(pageRes?.pageTitle, 'First Video');
      assert.equal(playingVideo.paused, false);
      assert.equal(mockWindow.__floatplayLastPoppedVideo, firstPoppedVideo);

      // Non-preserve capture for a different linkUrl does not leak the old link title.
      for (const fn of docListeners.get('contextmenu') ?? []) {
        fn({ target: playingVideo, clientX: 200, clientY: 200 });
      }
      let clearedLinkRes: Record<string, unknown> | undefined;
      onMessage(
        {
          type: 'floatplay:captureContextVideo',
          preservePlayback: true,
          linkUrl: 'https://www.youtube.com/watch?v=secondVid22',
        },
        {},
        (res) => {
          clearedLinkRes = res as Record<string, unknown>;
        },
      );
      assert.deepEqual(clearedLinkRes, { ok: true });
    } finally {
      (globalThis as { document?: unknown }).document = origGlobalDoc;
      (globalThis as { window?: unknown }).window = origGlobalWin;
      (globalThis as { chrome?: unknown }).chrome = origGlobalChrome;
      (globalThis as { Element?: unknown }).Element = origGlobalElem;
      (globalThis as { HTMLVideoElement?: unknown }).HTMLVideoElement = origGlobalVideo;
      (globalThis as { MutationObserver?: unknown }).MutationObserver = origGlobalMO;
    }
  });

  it('extracts accurate YouTube/Shorts/Stremio titles, rejects badge noise, and prevents placeholder fall-through', () => {
    // 1. Empty title="" attribute must fall back to textContent instead of stopping at "".
    assert.equal(
      extractTitleFromLinkElement(
        {
          href: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
          title: '',
          textContent: '12:34',
          getAttribute: (name: string) => (name === 'title' ? '' : null),
          closest: (sel: string) =>
            sel.includes('yt-lockup-view-model')
              ? {
                  querySelector: (inner: string) =>
                    inner.includes('yt-lockup-metadata-view-model__title')
                      ? {
                          getAttribute: (attr: string) => (attr === 'title' ? '' : null),
                          textContent: 'Modern Lockup Title',
                        }
                      : null,
                }
              : null,
        },
        'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
      ),
      'Modern Lockup Title',
    );

    // 2. Modern Shorts card container + title selector.
    assert.equal(
      extractTitleFromLinkElement(
        {
          href: 'https://www.youtube.com/shorts/abc12345678',
          getAttribute: () => null,
          closest: (sel: string) =>
            sel.includes('ytm-shorts-lockup-view-model-v2')
              ? {
                  querySelector: (inner: string) =>
                    inner.includes('shortsLockupViewModelHostMetadataTitle')
                      ? { getAttribute: () => null, textContent: 'Cool Short Clip' }
                      : null,
                }
              : null,
        },
        'https://www.youtube.com/shorts/abc12345678',
      ),
      'Cool Short Clip',
    );

    // 3. Noise badge strings and duration+badge hybrids are rejected.
    for (const noise of [
      'Now playing',
      'Watch later',
      'LIVE',
      'Shorts',
      'YouTube',
      'Twitch',
      'Stremio',
      '12:34 Now playing',
      'LIVE 1:23:45',
    ]) {
      assert.equal(
        extractTitleFromLinkElement({ textContent: noise, getAttribute: () => null }),
        undefined,
        `expected noise title rejected: ${noise}`,
      );
    }

    // 4. Leading notification counts are stripped cleanly.
    assert.equal(
      extractTitleFromLinkElement({ textContent: '(3) Real Video', getAttribute: () => null }),
      'Real Video',
    );

    // 5. extractBestPageTitle never falls through to returning bare YouTube/Twitch/Stremio placeholders.
    assert.equal(extractBestPageTitle({ title: 'YouTube' }, 'www.youtube.com', '/'), '');
    assert.equal(extractBestPageTitle({ title: '(5) YouTube' }, 'www.youtube.com', '/feed/subscriptions'), '');
    assert.equal(extractBestPageTitle({ title: 'Twitch' }, 'www.twitch.tv', '/'), '');
    assert.equal(extractBestPageTitle({ title: 'Stremio - Freedom to Stream' }, 'web.stremio.com', '/'), '');
    assert.equal(extractBestPageTitle({ title: 'Stremio' }, 'web.stremio.com', '/'), '');
    assert.equal(
      extractBestPageTitle(
        {
          title: 'YouTube',
          querySelector: (sel: string) =>
            sel.includes('ytd-reel-video-renderer')
              ? { textContent: '(2) Active Short Title' }
              : null,
        },
        'www.youtube.com',
        '/shorts/abc12345678',
      ),
      'Active Short Title',
    );

    // 6. sanitizeTabTitleFallback strips notification badges and site suffixes, rejecting placeholders.
    assert.equal(
      sanitizeTabTitleFallback('(4) Deep Dive - YouTube', 'https://www.youtube.com/watch?v=dQw4w9WgXcQ'),
      'Deep Dive',
    );
    assert.equal(sanitizeTabTitleFallback('YouTube', 'https://www.youtube.com/'), undefined);
    assert.equal(sanitizeTabTitleFallback('Shroud - Twitch', 'https://www.twitch.tv/shroud'), 'Shroud');
    assert.equal(sanitizeTabTitleFallback('Twitch', 'https://www.twitch.tv/'), undefined);
    assert.equal(
      sanitizeTabTitleFallback('Stremio - Freedom to Stream', 'https://web.stremio.com/#/discover'),
      undefined,
    );

    // 7. Stremio hash prefers metaItem.name + SxxExx + video.name over noisy multi-line torrent stream title,
    //    and derives deterministic Metahub thumbnails.
    const stremioSeg = Buffer.from(
      JSON.stringify({
        metaItem: { id: 'tt0903747', name: 'Breaking Bad' },
        video: { name: 'Pilot', thumbnail: '' },
        stream: {
          url: 'https://cdn.debrid.example/bb-s01e01.mkv',
          title: 'Breaking.Bad.S01E01.1080p.WEB.x264\n👤 140 💾 1.8 GB',
        },
        videoId: 'tt0903747:1:1',
      }),
      'utf8',
    ).toString('base64url');
    const parsedEp = parseStremioWebHash(`https://web.stremio.com/#/player/${stremioSeg}`);
    assert.equal(parsedEp.title, 'Breaking Bad S01E01 - Pilot');
    assert.equal(
      parsedEp.thumbnailUrl,
      'https://episodes.metahub.space/tt0903747/1/1/w780.jpg',
    );
    assert.equal(
      deriveStremioMetahubThumbnail('tt0133093'),
      'https://images.metahub.space/background/medium/tt0133093/img',
    );
    assert.equal(deriveStremioMetahubThumbnail('kitsu:12345', 1, 2), undefined);

    const stremioDomPlaceholder = extractStremioDomSnapshot({
      title: 'Stremio - Freedom to Stream',
      URL: 'https://web.stremio.com/',
      querySelector: () => null,
      querySelectorAll: () => [],
    } as unknown as Document);
    assert.equal(stremioDomPlaceholder.title, undefined);
  });

  it('extracts thumbnails safely, forwards thumbnailUrl and durationSec on queue add, and isolates cross-link metadata', async () => {
    // 1. YouTube URL derivation
    assert.equal(
      extractThumbnailForUrl('https://www.youtube.com/watch?v=dQw4w9WgXcQ'),
      'https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg',
    );
    assert.equal(
      extractThumbnailForUrl('https://youtu.be/9bZkp7q19f0'),
      'https://i.ytimg.com/vi/9bZkp7q19f0/mqdefault.jpg',
    );

    // 2. Link card <img> skips data: placeholders and avatars/tiny images, picks real thumbnail.
    const cardImgs = [
      { src: 'data:image/gif;base64,R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw==' },
      { src: 'https://yt3.ggpht.com/ytc/avatar-image.jpg', className: 'channel-avatar' },
      { src: 'https://cdn.example.com/tiny.png', naturalWidth: 32, naturalHeight: 32 },
      { src: 'https://cdn.example.com/card-thumb.jpg', naturalWidth: 320, naturalHeight: 180 },
    ];
    assert.equal(
      extractThumbnailFromLinkElement(
        {
          href: 'https://videos.example.com/watch/42',
          closest: () => ({
            querySelectorAll: () => cardImgs,
          }),
        },
        'https://videos.example.com/watch/42',
        'https://videos.example.com/',
      ),
      'https://cdn.example.com/card-thumb.jpg',
    );

    // 3. Page thumbnail: YouTube URL beats stale og:image; non-YouTube checks video poster then og:image.
    assert.equal(
      extractPageThumbnail(
        {
          URL: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
          querySelector: () => ({ getAttribute: () => 'https://stale.example.com/old.jpg' }),
        },
        { getAttribute: () => 'https://stale.example.com/poster.jpg' },
        'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
      ),
      'https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg',
    );
    assert.equal(
      extractPageThumbnail(
        {
          URL: 'https://videos.example.com/watch/9',
          querySelector: () => ({ getAttribute: () => 'https://cdn.example.com/og.jpg' }),
        },
        { getAttribute: () => '/poster.jpg' },
        'https://videos.example.com/watch/9',
      ),
      'https://videos.example.com/poster.jpg',
    );
    assert.equal(
      extractPageThumbnail(
        {
          URL: 'https://videos.example.com/watch/9',
          querySelector: (sel: string) =>
            sel === 'meta[property="og:image"]'
              ? { getAttribute: () => 'https://cdn.example.com/og.jpg' }
              : null,
        },
        null,
        'https://videos.example.com/watch/9',
      ),
      'https://cdn.example.com/og.jpg',
    );

    // 4. handleAddToQueue forwards thumbnailUrl & durationSec for active tab, passes frameId on context menu,
    //    and never leaks active tab thumbnail/duration onto unrelated right-clicked links.
    let onClicked:
      | ((info: chrome.contextMenus.OnClickData, tab?: chrome.tabs.Tab) => void)
      | undefined;
    const queued: Array<{
      payload: OpenMediaPayload;
      options: Record<string, unknown> | undefined;
    }> = [];
    const sendMessageCalls: Array<{ tabId: number; msg: unknown; opts?: { frameId?: number } }> = [];

    const base = createMockChromeApi({
      tabUrl: 'https://videos.example.com/watch/1',
      tabTitle: 'Active Page Video',
    });
    const chromeApi: ChromeApiSubset = {
      ...base.chromeApi,
      tabs: {
        ...base.chromeApi.tabs,
        query: async () => [
          {
            id: 30,
            active: true,
            url: 'https://videos.example.com/watch/1',
            title: 'Active Page Video',
          } as chrome.tabs.Tab,
        ],
        sendMessage: (async (tabId: number, msg: unknown, opts?: { frameId?: number }) => {
          sendMessageCalls.push({ tabId, msg, opts });
          const typed = msg as { type?: string; linkUrl?: string };
          if (typed.type === 'floatplay:getVideoState') {
            return {
              hasVideo: true,
              currentTime: 5,
              duration: 185.5,
              paused: false,
              src: 'https://cdn.example.com/active.mp4',
              title: 'Active Video Fresh Title',
              thumbnailUrl: 'https://cdn.example.com/active-thumb.jpg',
              subtitles: [],
            };
          }
          if (typed.type === 'floatplay:captureContextVideo' && typed.linkUrl) {
            return {
              ok: true,
              linkTitle: 'Iframe Card Title',
              thumbnailUrl: 'https://cdn.example.com/iframe-card.jpg',
            };
          }
          return { ok: true };
        }) as unknown as ChromeApiSubset['tabs']['sendMessage'],
      },
      contextMenus: {
        removeAll: (cb?: () => void) => cb?.(),
        create: () => 'id',
        onClicked: {
          addListener: (fn: NonNullable<typeof onClicked>) => {
            onClicked = fn;
          },
        } as unknown as NonNullable<ChromeApiSubset['contextMenus']>['onClicked'],
      },
    };
    const rpc = createMockBackgroundRpc({ available: true });
    rpc.rpcClient.addToQueue = async (payload, options) => {
      queued.push({ payload, options: options as Record<string, unknown> });
      return { ok: true, queueLength: queued.length };
    };
    const ctrl = createBackgroundController({ chromeApi, rpcClient: rpc.rpcClient });
    ctrl.registerListeners();

    // 4a. Popup + Queue forwards videoState thumbnailUrl & durationSec.
    const popupRes = await ctrl.handleAddToQueue({ type: 'floatplay:addToQueue' });
    assert.equal(popupRes.ok, true);
    assert.equal(queued[0]?.payload.title, 'Active Video Fresh Title');
    assert.equal(queued[0]?.options?.thumbnailUrl, 'https://cdn.example.com/active-thumb.jpg');
    assert.equal(queued[0]?.options?.durationSec, 185.5);

    // 4b. Context menu link click passes frameId and uses card linkTitle/thumbnailUrl without duration leak.
    onClicked?.(
      {
        menuItemId: QUEUE_CONTEXT_MENU_ID,
        editable: false,
        frameId: 7,
        pageUrl: 'https://videos.example.com/watch/1',
        linkUrl: 'https://other.example.com/video/2',
      },
      {
        id: 30,
        url: 'https://videos.example.com/watch/1',
        title: 'Active Page Video',
      } as chrome.tabs.Tab,
    );
    await flushAsync(30);
    const linkCall = sendMessageCalls.find(
      (c) => (c.msg as { linkUrl?: string }).linkUrl === 'https://other.example.com/video/2',
    );
    assert.equal(linkCall?.opts?.frameId, 7);
    assert.equal(queued[1]?.payload.title, 'Iframe Card Title');
    assert.equal(queued[1]?.options?.thumbnailUrl, 'https://cdn.example.com/iframe-card.jpg');
    assert.equal(queued[1]?.options?.durationSec, undefined);

    // 4c. Cross-origin handleAddToQueue without explicit thumbnail/duration does not leak active tab values.
    const crossRes = await ctrl.handleAddToQueue(
      {
        type: 'floatplay:addToQueue',
        pageUrl: 'https://another.example.com/clip.mp4',
      },
      {
        id: 30,
        url: 'https://videos.example.com/watch/1',
        title: 'Active Page Video',
      } as chrome.tabs.Tab,
    );
    assert.equal(crossRes.ok, true);
    assert.equal(queued[2]?.payload.title, undefined);
    assert.equal(queued[2]?.options?.thumbnailUrl, undefined);
    assert.equal(queued[2]?.options?.durationSec, undefined);
  });

  it('requests host permissions synchronously on click, handles Popup pending continuation/deny/Chrome fallback, and supports universal Pop out menu', async () => {
    // 1. requestHostPermissionDetailed invokes request synchronously and distinguishes deny vs API error.
    let syncCalled = false;
    const syncFfApi = {
      permissions: {
        request: () => {
          syncCalled = true;
          return Promise.resolve(false);
        },
      },
    };
    const denyPromise = requestHostPermissionDetailed(syncFfApi, ['https://www.youtube.com/*']);
    assert.equal(syncCalled, true, 'permissions.request must run synchronously before returning');
    assert.deepEqual(await denyPromise, { granted: false });

    const errorFfApi = {
      permissions: {
        request: () => Promise.reject(new Error('Only optional_host_permissions can be requested')),
      },
    };
    const errRes = await requestHostPermissionDetailed(errorFfApi, ['https://www.youtube.com/*']);
    assert.equal(errRes.granted, false);
    assert.match(errRes.error ?? '', /optional_host_permissions/);

    const chromeErrApi = {
      runtime: { lastError: { message: 'Extension cannot request this permission' } },
      permissions: {
        request: (_perms: { origins?: string[] }, cb?: (granted: boolean) => void) => {
          cb?.(false);
          return undefined;
        },
      },
    };
    const crErrRes = await requestHostPermissionDetailed(chromeErrApi, ['https://example.com/*']);
    assert.equal(crErrRes.granted, false);
    assert.equal(crErrRes.error, 'Extension cannot request this permission');

    // 2. armPendingPermissionAction + permissions.onAdded auto-injects and completes pop-out,
    //    and clearPendingPermissionAction prevents double execution.
    let onPermAdded: ((perms: { origins?: string[] }) => void) | undefined;
    let onClicked:
      | ((info: chrome.contextMenus.OnClickData, tab?: chrome.tabs.Tab) => void)
      | undefined;
    let onMessage:
      | ((
          msg: unknown,
          sender: chrome.runtime.MessageSender,
          sendResponse: (res?: unknown) => void,
        ) => boolean)
      | undefined;
    let permOutcome: 'grant' | 'deny' | 'error' = 'grant';
    let permReqCalls = 0;
    let injected = false;
    const ytTab = {
      id: 88,
      active: true,
      url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
      title: 'Popout Target - YouTube',
    } as chrome.tabs.Tab;

    const base = createMockChromeApi({ tabUrl: ytTab.url!, tabTitle: ytTab.title! });
    const chromeApi: ChromeApiSubset = {
      ...base.chromeApi,
      runtime: {
        ...base.chromeApi.runtime,
        onMessage: {
          addListener: (fn: NonNullable<typeof onMessage>) => {
            onMessage = fn;
          },
        } as unknown as ChromeApiSubset['runtime']['onMessage'],
      },
      permissions: {
        contains: async () => false,
        getAll: async () => ({ origins: [] }),
        request: () => {
          permReqCalls += 1;
          if (permOutcome === 'grant') return Promise.resolve(true);
          if (permOutcome === 'deny') return Promise.resolve(false);
          return Promise.reject(new Error('Non-optional host permission in Chrome'));
        },
        onAdded: { addListener: (fn) => { onPermAdded = fn; } },
        onRemoved: { addListener: () => {} },
      },
      scripting: {
        executeScript: async () => {
          injected = true;
          return [];
        },
      },
      tabs: {
        ...base.chromeApi.tabs,
        get: (async () => ytTab) as unknown as ChromeApiSubset['tabs']['get'],
        query: (async () => [ytTab]) as unknown as ChromeApiSubset['tabs']['query'],
        sendMessage: (async (_tabId: number, msg: unknown) => {
          const typed = msg as { type?: string };
          if (typed.type === 'floatplay:ping') {
            return injected ? { ok: true } : undefined;
          }
          if (typed.type === 'floatplay:getVideoState') {
            if (!injected) throw new Error('Not injected');
            return {
              hasVideo: true,
              currentTime: 33,
              duration: 212,
              paused: false,
              title: 'Popout Target',
              subtitles: [],
            };
          }
          if (typed.type === 'floatplay:captureContextVideo') {
            if (!injected) throw new Error('Not injected');
            return {
              ok: true,
              currentTimeSec: 33,
              durationSec: 212,
              isLive: false,
              pageTitle: 'Popout Target',
            };
          }
          return { ok: true };
        }) as unknown as ChromeApiSubset['tabs']['sendMessage'],
      },
      contextMenus: {
        removeAll: (cb?: () => void) => cb?.(),
        create: () => 'id',
        onClicked: {
          addListener: (fn: NonNullable<typeof onClicked>) => {
            onClicked = fn;
          },
        } as unknown as NonNullable<ChromeApiSubset['contextMenus']>['onClicked'],
      },
    };
    const rpc = createMockBackgroundRpc({ available: true });
    const ctrl = createBackgroundController({ chromeApi, rpcClient: rpc.rpcClient });
    ctrl.registerListeners();
    await ctrl.ready;

    // 2a. Armed pending action runs on permissions.onAdded and prevents duplicate clear.
    let clearResp: { ok?: boolean; cleared?: boolean } | undefined;
    onMessage?.(
      {
        type: 'floatplay:armPendingPermissionAction',
        pending: {
          nonce: 'n-123',
          action: 'popOut',
          tabId: 88,
          originPattern: 'https://www.youtube.com/*',
          expiresAt: Date.now() + 30_000,
        },
      },
      {},
      () => {},
    );
    onPermAdded?.({ origins: ['https://www.youtube.com/*'] });
    await flushAsync(40);
    assert.equal(rpc.opened.length, 1);
    assert.equal(rpc.opened[0]?.payload.url, ytTab.url);
    assert.equal(rpc.opened[0]?.payload.title, 'Popout Target');
    assert.equal(rpc.opened[0]?.payload.startTimeSec, 33);

    onMessage?.({ type: 'floatplay:clearPendingPermissionAction', nonce: 'n-123' }, {}, (res) => {
      clearResp = res as { ok?: boolean; cleared?: boolean };
    });
    assert.deepEqual(clearResp, { ok: true, cleared: false });

    // 2b. Universal "Pop out to FloatPlay" context menu synchronously calls permissions.request on ungranted site,
    //     respects explicit Deny, and falls back to activeTab on Chrome API error.
    rpc.opened.length = 0;
    injected = false;
    permOutcome = 'deny';
    const beforeDenyCalls = permReqCalls;
    const ungrantedCtrl = createBackgroundController({
      chromeApi: {
        ...chromeApi,
        permissions: {
          ...chromeApi.permissions!,
          getAll: async () => ({ origins: [] }),
        },
      },
      rpcClient: rpc.rpcClient,
    });
    ungrantedCtrl.registerListeners();
    await ungrantedCtrl.ready;

    onClicked?.(
      { menuItemId: POPOUT_CONTEXT_MENU_ID, editable: false, pageUrl: ytTab.url! },
      ytTab,
    );
    assert.equal(permReqCalls, beforeDenyCalls + 1, 'permissions.request must fire synchronously inside onClicked');
    await flushAsync(30);
    assert.equal(rpc.opened.length, 0, 'explicit Deny must stop pop-out');

    permOutcome = 'error';
    onClicked?.(
      { menuItemId: POPOUT_CONTEXT_MENU_ID, editable: false, pageUrl: ytTab.url! },
      ytTab,
    );
    assert.equal(permReqCalls, beforeDenyCalls + 2);
    await flushAsync(40);
    assert.equal(rpc.opened.length, 1, 'Chrome API error must fall back seamlessly via activeTab');
    assert.equal(rpc.opened[0]?.payload.title, 'Popout Target');

    // 3. Popup.tsx always keeps "Pop out to FloatPlay" and "+ Queue" clickable without host permission
    //    and calls requestHostPermissionDetailed synchronously before any await.
    const popupSource = fs.readFileSync(
      fileURLToPath(new URL('../src/popup/Popup.tsx', import.meta.url)),
      'utf8',
    );
    assert.match(popupSource, /Pop out to FloatPlay/);
    assert.doesNotMatch(popupSource, /Pop out Current Tab/);
    assert.match(popupSource, /Site access not granted yet — click to allow on/);
    assert.match(popupSource, /Allow all sites/);
    assert.match(popupSource, /floatplay:armPendingPermissionAction/);
    assert.match(popupSource, /requestHostPermissionDetailed\(getBrowserApi\(\), origins\)/);
    assert.doesNotMatch(popupSource, /disabled=\{[^}]*hostPermissionMissing/);
  });
});
