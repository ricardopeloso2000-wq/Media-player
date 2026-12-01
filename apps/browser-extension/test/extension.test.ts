import { describe, it } from 'node:test';
import assert from 'node:assert/strict';

import {
  TabStreamRingBuffer,
  classifyStreamUrl,
  extractPlaybackHeaders,
  isYtdlpPreferredSite,
} from '../src/lib/sniffer.ts';
import {
  buildStremioOpenMediaPayload,
  isStremioWebUrl,
  parseStremioWebHash,
} from '../src/lib/stremio.ts';
import { resolvePopOutPayload } from '../src/lib/popoutResolver.ts';
import { isEligibleVideoSize } from '../src/lib/videoUtils.ts';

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
});
