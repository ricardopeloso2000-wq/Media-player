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
  isStremioWebUrl,
  parseStremioWebHash,
} from '../src/lib/stremio.ts';
import { resolvePopOutPayload } from '../src/lib/popoutResolver.ts';
import {
  disableNativePictureInPicture,
  extractBestPageTitle,
  isEligibleVideoSize,
  isLiveVideoElement,
  isYouTubeLiveBadgeActive,
  restoreNativePictureInPicture,
} from '../src/lib/videoUtils.ts';
import {
  FIREFOX_AMO_GECKO_ID,
  FIREFOX_MIN_VERSION,
  transformManifestForFirefox,
} from '../src/lib/firefoxManifest.ts';
import type {
  BackgroundRpcClient,
  ChromeApiSubset,
} from '../src/background.ts';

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
  STREMIO_CONTEXT_MENU_DOCUMENT_URL_PATTERNS,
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
          get: (key, cb) => {
            const result = { [key]: storageData[key] };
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

    const defaulted = transformManifestForFirefox({ manifest_version: 3, name: 'Test' });
    const defaultedSettings = defaulted.browser_specific_settings as typeof settings;
    assert.equal(defaultedSettings.gecko.id, 'floatplay@floatplay.app');
    assert.equal(defaultedSettings.gecko.strict_min_version, '142.0');
    assert.deepEqual(defaultedSettings.gecko.data_collection_permissions.required, ['none']);
    assert.equal(defaultedSettings.gecko_android.strict_min_version, '142.0');
  });
});

describe('@floatplay/browser-extension Stremio Web right-click pop-out', () => {
  it('registers Stremio-only contextMenus item, captures video on click, and ignores non-Stremio tabs', async () => {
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
          if (typed.type === 'floatplay:captureContextVideo') {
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
    assert.equal(createdMenus.length, 1);
    const menu = createdMenus[0]!;
    assert.equal(menu.id, STREMIO_CONTEXT_MENU_ID);
    assert.equal(menu.id, 'floatplay-stremio-popout');
    assert.equal(menu.title, STREMIO_CONTEXT_MENU_TITLE);
    assert.equal(menu.title, 'Pop out to FloatPlay');
    assert.deepEqual(menu.contexts, ['video', 'page', 'link']);
    assert.deepEqual(menu.documentUrlPatterns, [...STREMIO_CONTEXT_MENU_DOCUMENT_URL_PATTERNS]);
    assert.deepEqual(menu.documentUrlPatterns, [
      '*://web.stremio.com/*',
      '*://app.stremio.com/*',
      '*://strem.io/*',
      '*://*.strem.io/*',
    ]);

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

    // Non-Stremio tabs (e.g., YouTube) and unrelated menu IDs must be ignored completely
    onClickedListener?.(
      {
        menuItemId: 'floatplay-stremio-popout',
        editable: false,
        pageUrl: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
      },
      {
        id: 77,
        url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
        title: 'YouTube',
      } as chrome.tabs.Tab,
    );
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
      assert.equal(captureRes!.pageTitle, 'Game of Thrones S01E04 - Stremio');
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
      assert.equal(popMsg!.pageTitle, 'Game of Thrones S01E04 - Stremio');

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
    } finally {
      (globalThis as Record<string, unknown>).window = prevGlobals.window;
      (globalThis as Record<string, unknown>).document = prevGlobals.document;
      (globalThis as Record<string, unknown>).chrome = prevGlobals.chrome;
      (globalThis as Record<string, unknown>).HTMLVideoElement = prevGlobals.HTMLVideoElement;
      (globalThis as Record<string, unknown>).Element = prevGlobals.Element;
      (globalThis as Record<string, unknown>).MutationObserver = prevGlobals.MutationObserver;
    }
  });
});
