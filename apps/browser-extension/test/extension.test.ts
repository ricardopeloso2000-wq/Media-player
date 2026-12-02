import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { registerHooks } from 'node:module';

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
  isPrefetchableYouTubeUrl,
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
  isEligibleVideoSize,
  restoreNativePictureInPicture,
} from '../src/lib/videoUtils.ts';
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

const { createBackgroundController } = await import('../src/background.ts');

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
});
