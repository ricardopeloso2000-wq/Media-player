import { describe, it } from 'node:test';
import assert from 'node:assert/strict';

import {
  BUFFER_PRESETS,
  DEFAULT_SUBTITLE_STYLE_SETTINGS,
  DISPLAY_SERVERS,
  DEFAULT_VIDEO_MODIFIERS,
  FLOATPLAY_RPC_HTTP_URL,
  FLOATPLAY_RPC_PORT,
  FLOATPLAY_RPC_WS_URL,
  FLOATPLAY_URI_WAKE,
  FLOATPLAY_WATCH_TOGETHER_PORT,
  PLATFORM_OS_VALUES,
  PLAYBACK_BACKENDS,
  STREMIO_STREAM_PORT,
  WEBVIEW_DRM_SUPPORTS,
  buildPlayUri,
  buildQueueUri,
  buildRoomUri,
  buildWakeUri,
  clampVideoModifiers,
  createDefaultVideoModifiers,
  createInitialPlaybackState,
  isBookmark,
  isBufferPreset,
  isChapterInfo,
  isContextProfile,
  isDisplayServer,
  isGameProcessInfo,
  isPlatformCapabilities,
  isPlatformOs,
  isPlaybackBackend,
  isPlaybackState,
  isRpcEvent,
  isRpcRequest,
  isSkipSegment,
  isTrackInfo,
  isValidHttpThumbnailUrl,
  isWatchTogetherMedia,
  isWebviewDrmSupport,
  isWindowMode,
  mergeVideoModifiers,
  parseFloatPlayUri,
  validateOpenMediaPayload,
  validatePartialVideoModifiers,
  validateRpcEvent,
  validateRpcRequest,
  validateVideoModifiers,
  validateWatchTogetherMedia,
} from '../src/index.ts';

describe('@floatplay/protocol constants & defaults', () => {
  it('exposes canonical ports and localhost endpoints', () => {
    assert.equal(FLOATPLAY_RPC_PORT, 21470);
    assert.equal(STREMIO_STREAM_PORT, 11470);
    assert.equal(FLOATPLAY_RPC_HTTP_URL, 'http://127.0.0.1:21470');
    assert.equal(FLOATPLAY_RPC_WS_URL, 'ws://127.0.0.1:21470/v1/ws');
    assert.equal(FLOATPLAY_URI_WAKE, 'floatplay://wake');
  });

  it('creates isolated mutable clones of DEFAULT_VIDEO_MODIFIERS', () => {
    const first = createDefaultVideoModifiers();
    const second = createDefaultVideoModifiers();

    first.speed = 2.5;
    first.color.brightness = 20;
    first.audio.eqBandsDb[0] = 6;
    first.silenceSkip.enabled = true;

    assert.equal(DEFAULT_VIDEO_MODIFIERS.speed, 1.0);
    assert.equal(second.speed, 1.0);
    assert.equal(second.color.brightness, 0);
    assert.equal(second.audio.eqBandsDb[0], 0);
    assert.equal(second.silenceSkip.enabled, false);
    assert.equal(validateVideoModifiers(second).ok, true);
  });

  it('merges partial updates and clamps numeric bounds safely', () => {
    const base = createDefaultVideoModifiers();
    const merged = mergeVideoModifiers(base, {
      speed: 12,
      rotateDeg: 450,
      color: { contrast: 150 },
      audio: { volume: 450, nightMode: true },
    });

    const clamped = clampVideoModifiers(merged);
    assert.equal(clamped.speed, 8.0);
    assert.equal(clamped.rotateDeg, 90);
    assert.equal(clamped.color.contrast, 100);
    assert.equal(clamped.color.brightness, 0);
    assert.equal(clamped.audio.volume, 300);
    assert.equal(clamped.audio.nightMode, true);
    assert.equal(validateVideoModifiers(clamped).ok, true);
  });
});

describe('@floatplay/protocol URI helpers', () => {
  it('builds and parses wake URIs', () => {
    assert.equal(buildWakeUri(), 'floatplay://wake');

    const wakeWithMeta = buildWakeUri({
      origin: 'https://web.stremio.com',
      client: 'browser-extension',
    });
    const parsed = parseFloatPlayUri(wakeWithMeta);
    assert.equal(parsed.ok, true);
    if (parsed.ok) {
      assert.deepEqual(parsed.value, {
        action: 'wake',
        origin: 'https://web.stremio.com',
        client: 'browser-extension',
      });
    }
  });

  it('round-trips full OpenMediaPayload through floatplay://play URIs', () => {
    const uri = buildPlayUri({
      url: 'http://127.0.0.1:11470/hash/0',
      title: 'Example Show S01E02',
      headers: {
        Cookie: 'session=abc',
        Referer: 'https://web.stremio.com/',
      },
      subtitles: [
        { url: 'https://subs.example/en.srt', lang: 'eng', label: 'English' },
      ],
      imdbId: 'tt0944947',
      season: 1,
      episode: 2,
      startTimeSec: 142.5,
      sourceOrigin: 'stremio-web',
    });

    const parsed = parseFloatPlayUri(uri);
    assert.equal(parsed.ok, true);
    if (parsed.ok && parsed.value.action === 'play') {
      assert.equal(parsed.value.payload.url, 'http://127.0.0.1:11470/hash/0');
      assert.equal(parsed.value.payload.title, 'Example Show S01E02');
      assert.equal(parsed.value.payload.imdbId, 'tt0944947');
      assert.equal(parsed.value.payload.season, 1);
      assert.equal(parsed.value.payload.episode, 2);
      assert.equal(parsed.value.payload.startTimeSec, 142.5);
      assert.equal(parsed.value.payload.sourceOrigin, 'stremio-web');
      assert.deepEqual(parsed.value.payload.headers, {
        Cookie: 'session=abc',
        Referer: 'https://web.stremio.com/',
      });
      assert.equal(parsed.value.payload.subtitles?.length, 1);
    }
  });

  it('supports t query alias and blocks file:// when allowFileUrl is false', () => {
    const withAlias = parseFloatPlayUri(
      'floatplay://open?url=https%3A%2F%2Fexample.com%2Fvideo.m3u8&t=35',
    );
    assert.equal(withAlias.ok, true);
    if (withAlias.ok && withAlias.value.action === 'open') {
      assert.equal(withAlias.value.payload.startTimeSec, 35);
    }

    const fileBlocked = parseFloatPlayUri(
      'floatplay://play?url=file%3A%2F%2F%2FC%3A%2Fmovie.mkv',
      { allowFileUrl: false },
    );
    assert.equal(fileBlocked.ok, false);

    const fileAllowed = parseFloatPlayUri(
      'floatplay://play?url=file%3A%2F%2F%2FC%3A%2Fmovie.mkv',
      { allowFileUrl: true },
    );
    assert.equal(fileAllowed.ok, true);
  });

  it('accepts and round-trips non-IMDb Stremio catalog IDs (kitsu:* and tmdb:*)', () => {
    for (const sample of [
      {
        url: 'https://cdn.debrid.example/anime-ep5.mkv',
        title: 'Frieren Ep 5',
        imdbId: 'kitsu:12345',
        season: 1,
        episode: 5,
        sourceOrigin: 'stremio-web',
      },
      {
        url: 'https://cdn.debrid.example/movie.mkv',
        title: 'The Matrix',
        imdbId: 'tmdb:603',
        sourceOrigin: 'stremio-web',
      },
      {
        url: 'https://cdn.debrid.example/series-s02e07.mkv',
        title: 'Breaking Bad S02E07',
        imdbId: 'tmdb:1396',
        season: 2,
        episode: 7,
        sourceOrigin: 'stremio-web',
      },
    ]) {
      const validated = validateOpenMediaPayload(sample);
      assert.equal(validated.ok, true);
      const uri = buildPlayUri(sample);
      const parsed = parseFloatPlayUri(uri);
      assert.equal(parsed.ok, true);
      if (parsed.ok && parsed.value.action === 'play') {
        assert.equal(parsed.value.payload.imdbId, sample.imdbId);
        assert.equal(parsed.value.payload.season, sample.season);
        assert.equal(parsed.value.payload.episode, sample.episode);
      }
    }
  });

  it('rejects malformed or wrong-scheme URIs', () => {
    assert.equal(parseFloatPlayUri('').ok, false);
    assert.equal(parseFloatPlayUri('https://example.com/watch').ok, false);
    assert.equal(parseFloatPlayUri('floatplay://play').ok, false);
    assert.equal(parseFloatPlayUri('floatplay://unknown?url=https://a.b/v.mp4').ok, false);
    assert.equal(
      parseFloatPlayUri('floatplay://play?url=https://a.b/v.mp4&headers=not-json').ok,
      false,
    );
  });
});

describe('@floatplay/protocol runtime validators', () => {
  it('validates WindowMode and OpenMediaPayload security constraints', () => {
    assert.equal(isWindowMode('overlay'), true);
    assert.equal(isWindowMode('game_hook'), true);
    assert.equal(isWindowMode('pip'), false);

    assert.equal(
      validateOpenMediaPayload({ url: 'javascript:alert(1)' }).ok,
      false,
    );
    assert.equal(
      validateOpenMediaPayload(
        { url: 'file:///C:/Users/Public/video.mkv' },
        { allowFileUrl: false },
      ).ok,
      false,
    );
    assert.equal(
      validateOpenMediaPayload({
        url: 'https://cdn.example.com/master.m3u8',
        headers: { Referer: 'https://example.com' },
        startTimeSec: 0,
      }).ok,
      true,
    );
  });

  it('validates VideoModifiers and PartialVideoModifiers bounds', () => {
    const validPartial = validatePartialVideoModifiers({
      speed: 1.75,
      crop: { w: 1920, h: 800, x: 0, y: 140 },
      shaderPreset: 'anime4k-hq',
      audio: { volume: 180 },
    });
    assert.equal(validPartial.ok, true);

    const badSpeed = validatePartialVideoModifiers({ speed: 15 });
    assert.equal(badSpeed.ok, false);

    const badEq = validatePartialVideoModifiers({
      audio: { eqBandsDb: [0, 1, 2] as unknown as VideoModifiersEq },
    });
    assert.equal(badEq.ok, false);

    const badCrop = validatePartialVideoModifiers({
      crop: { w: 0, h: 100, x: 0, y: 0 },
    });
    assert.equal(badCrop.ok, false);
  });

  it('validates media intelligence, overlay process, and PlaybackState records', () => {
    const segment = {
      id: 'sb-1',
      startSec: 12.5,
      endSec: 98.0,
      category: 'intro',
      source: 'sponsorblock',
      autoSkip: true,
    };
    assert.equal(isSkipSegment(segment), true);
    assert.equal(isSkipSegment({ ...segment, id: 'idb-1', source: 'introdb' }), true);
    assert.equal(isSkipSegment({ ...segment, endSec: 5 }), false);

    const track = {
      id: 1,
      type: 'audio',
      lang: 'jpn',
      title: 'Japanese 5.1',
      selected: true,
    };
    assert.equal(isTrackInfo(track), true);

    const chapter = { index: 0, title: 'Opening', startSec: 0, endSec: 90 };
    assert.equal(isChapterInfo(chapter), true);

    const bookmark = {
      id: 'bm-1',
      mediaKey: 'tt0944947:1:2',
      timeSec: 420,
      label: 'Key scene',
      createdAt: '2026-11-30T12:00:00Z',
    };
    assert.equal(isBookmark(bookmark), true);

    const profile = {
      id: 'prof-1',
      keyType: 'domain',
      key: 'youtube.com',
      name: 'YouTube Fast',
      modifiers: { speed: 1.5, silenceSkip: { enabled: true } },
      updatedAt: '2026-11-30T12:00:00Z',
    };
    assert.equal(isContextProfile(profile), true);

    const game = {
      pid: 4242,
      exeName: 'eldenring.exe',
      windowTitle: 'ELDEN RING',
      graphicsApi: 'dx12',
      blockedByAntiCheat: true,
      antiCheatReason: 'EasyAntiCheat service active',
    };
    assert.equal(isGameProcessInfo(game), true);

    const state = createInitialPlaybackState();
    assert.equal(isPlaybackState(state), true);
  });

  it('validates RpcRequest and RpcEvent discriminated unions', () => {
    assert.equal(
      isRpcRequest({
        type: 'openMedia',
        requestId: 'req-1',
        payload: { url: 'https://example.com/stream.mp4' },
        resolveWithYtdlp: false,
      }),
      true,
    );
    assert.equal(
      validateRpcRequest(
        {
          type: 'openMedia',
          payload: { url: 'file:///C:/secret.mp4' },
        },
        { allowFileUrl: false },
      ).ok,
      false,
    );
    assert.equal(isRpcRequest({ type: 'closeMedia', exitApp: true }), true);
    assert.equal(
      validateRpcRequest({ type: 'closeMedia', exitApp: 'yes' }).ok,
      false,
    );
    assert.equal(
      isRpcRequest({ type: 'seek', timeSec: -5, relative: false }),
      false,
    );
    assert.equal(
      isRpcRequest({ type: 'seek', timeSec: -5, relative: true }),
      true,
    );

    assert.equal(
      isRpcEvent({
        type: 'ready',
        version: '0.1.0',
        rpcPort: FLOATPLAY_RPC_PORT,
        authenticated: true,
      }),
      true,
    );
    assert.equal(
      isRpcEvent({
        type: 'state',
        state: createInitialPlaybackState(),
      }),
      true,
    );
    assert.equal(
      validateRpcEvent({ type: 'timePos', timePosSec: -1 }).ok,
      false,
    );
  });

  it('validates PlaybackBackend, screen-share flags, and webview URI round-trip', () => {
    assert.deepEqual(PLAYBACK_BACKENDS, ['mpv', 'webview']);
    assert.equal(isPlaybackBackend('mpv'), true);
    assert.equal(isPlaybackBackend('webview'), true);
    assert.equal(isPlaybackBackend('vlc'), false);

    assert.equal(
      validateOpenMediaPayload({
        url: 'https://www.netflix.com/watch/80057281',
        playbackBackend: 'webview',
      }).ok,
      true,
    );
    assert.equal(
      validateOpenMediaPayload({
        url: 'https://www.netflix.com/watch/80057281',
        playbackBackend: 'invalid',
      }).ok,
      false,
    );

    const uri = buildPlayUri({
      url: 'https://www.netflix.com/watch/80057281',
      title: 'Netflix Stream',
      startTimeSec: 120,
      playbackBackend: 'webview',
    });
    const parsed = parseFloatPlayUri(uri);
    assert.equal(parsed.ok, true);
    if (parsed.ok && parsed.value.action === 'play') {
      assert.equal(parsed.value.payload.playbackBackend, 'webview');
    }

    const state = createInitialPlaybackState();
    assert.equal(state.playbackBackend, 'mpv');
    assert.equal(state.excludeFromCapture, false);
    assert.equal(state.screenShareMode, false);
    assert.equal(isPlaybackState(state), true);
    assert.equal(
      isPlaybackState({
        ...state,
        playbackBackend: 'webview',
        excludeFromCapture: true,
        screenShareMode: false,
      }),
      true,
    );
    assert.equal(
      isPlaybackState({
        ...state,
        excludeFromCapture: 'yes',
      }),
      false,
    );
  });

  it('validates PlatformOs, DisplayServer, WebviewDrmSupport, and PlatformCapabilities', () => {
    assert.deepEqual(PLATFORM_OS_VALUES, ['windows', 'macos', 'linux']);
    assert.deepEqual(DISPLAY_SERVERS, ['win32', 'cocoa', 'x11', 'wayland', 'unknown']);
    assert.deepEqual(WEBVIEW_DRM_SUPPORTS, ['full', 'fairplay', 'none']);

    assert.equal(isPlatformOs('macos'), true);
    assert.equal(isPlatformOs('freebsd'), false);
    assert.equal(isDisplayServer('cocoa'), true);
    assert.equal(isDisplayServer('mir'), false);
    assert.equal(isWebviewDrmSupport('fairplay'), true);
    assert.equal(isWebviewDrmSupport('widevine'), false);

    assert.equal(
      isPlatformCapabilities({
        os: 'macos',
        displayServer: 'cocoa',
        supportsExcludeFromCapture: true,
        supportsScreenShareMode: false,
        supportsGameHook: false,
        webviewDrmSupport: 'fairplay',
        primaryModifierLabel: 'Cmd',
      }),
      true,
    );
    assert.equal(
      isPlatformCapabilities({
        os: 'linux',
        displayServer: 'x11',
        supportsExcludeFromCapture: false,
        supportsScreenShareMode: false,
        supportsGameHook: false,
        webviewDrmSupport: 'none',
        primaryModifierLabel: 'Win',
      }),
      false,
    );
  });

  it('validates optional audioUrl on OpenMediaPayload', () => {
    const valid = validateOpenMediaPayload({
      url: 'https://video.example.com/video.mp4',
      audioUrl: 'https://audio.example.com/audio.webm',
      title: 'Split DASH Stream',
    });
    assert.equal(valid.ok, true);
    if (valid.ok) {
      assert.equal(valid.value.audioUrl, 'https://audio.example.com/audio.webm');
    }

    const invalid = validateOpenMediaPayload({
      url: 'https://video.example.com/video.mp4',
      audioUrl: 'javascript:alert(1)',
    });
    assert.equal(invalid.ok, false);
  });

  it('validates BufferPreset, live stream URIs, loading/buffering state, and timePos bufferedSec', () => {
    assert.deepEqual(BUFFER_PRESETS, ['fast_start', 'balanced', 'low_internet']);
    assert.equal(isBufferPreset('fast_start'), true);
    assert.equal(isBufferPreset('balanced'), true);
    assert.equal(isBufferPreset('low_internet'), true);
    assert.equal(isBufferPreset('ultra'), false);
    assert.equal(isBufferPreset(null), false);

    assert.equal(
      validateOpenMediaPayload({
        url: 'https://www.twitch.tv/somechannel',
        isLive: true,
      }).ok,
      true,
    );
    assert.equal(
      validateOpenMediaPayload({
        url: 'https://www.twitch.tv/somechannel',
        isLive: 'yes',
      }).ok,
      false,
    );

    const liveUri = buildPlayUri({
      url: 'https://www.youtube.com/watch?v=live123',
      title: 'Live Stream',
      isLive: true,
    });
    assert.equal(liveUri.includes('isLive=true'), true);
    const parsedLive = parseFloatPlayUri(liveUri);
    assert.equal(parsedLive.ok, true);
    if (parsedLive.ok && parsedLive.value.action === 'play') {
      assert.equal(parsedLive.value.payload.isLive, true);
    }

    const vodUri = buildPlayUri({
      url: 'https://example.com/vod.mp4',
      isLive: false,
    });
    assert.equal(vodUri.includes('isLive='), false);

    const explicitFalse = parseFloatPlayUri(
      'floatplay://play?url=https%3A%2F%2Fexample.com%2Fvod.mp4&isLive=false',
    );
    assert.equal(explicitFalse.ok, true);
    if (explicitFalse.ok && explicitFalse.value.action === 'play') {
      assert.equal(explicitFalse.value.payload.isLive, false);
    }

    assert.equal(
      parseFloatPlayUri('floatplay://play?url=https%3A%2F%2Fexample.com%2Fvod.mp4&isLive=maybe')
        .ok,
      false,
    );

    const initial = createInitialPlaybackState();
    assert.equal(initial.loading, false);
    assert.equal(initial.isLive, false);
    assert.equal(initial.bufferedSec, 0);
    assert.equal('bufferingPercent' in initial, false);
    assert.equal(isPlaybackState(initial), true);

    assert.equal(
      isPlaybackState({
        ...initial,
        loading: true,
        isLive: true,
        bufferedSec: 42.5,
        bufferingPercent: 65,
      }),
      true,
    );
    assert.equal(isPlaybackState({ ...initial, bufferingPercent: 0 }), true);
    assert.equal(isPlaybackState({ ...initial, bufferingPercent: 100 }), true);
    assert.equal(isPlaybackState({ ...initial, loading: 'yes' }), false);
    assert.equal(isPlaybackState({ ...initial, isLive: 1 }), false);
    assert.equal(isPlaybackState({ ...initial, bufferedSec: -0.5 }), false);
    assert.equal(isPlaybackState({ ...initial, bufferedSec: Number.NaN }), false);
    assert.equal(isPlaybackState({ ...initial, bufferingPercent: -1 }), false);
    assert.equal(isPlaybackState({ ...initial, bufferingPercent: 101 }), false);
    assert.equal(isPlaybackState({ ...initial, bufferingPercent: Number.POSITIVE_INFINITY }), false);

    assert.equal(
      validateRpcEvent({
        type: 'timePos',
        timePosSec: 12.5,
        durationSec: 120,
        bufferedSec: 45.2,
      }).ok,
      true,
    );
    assert.equal(
      validateRpcEvent({
        type: 'timePos',
        timePosSec: 12.5,
        bufferedSec: -1,
      }).ok,
      false,
    );
    assert.equal(
      validateRpcEvent({
        type: 'timePos',
        timePosSec: 12.5,
        bufferedSec: Number.NaN,
      }).ok,
      false,
    );
  });

  it('validates v0.8 subtitle styling, secondarySubId, floatplay://queue, floatplay://room, and queue RPC', () => {
    assert.equal(FLOATPLAY_WATCH_TOGETHER_PORT, 21471);

    // Defaults & backward compatibility (older VideoModifiers without subtitle still valid)
    const defaults = createDefaultVideoModifiers();
    assert.deepEqual(defaults.subtitle, DEFAULT_SUBTITLE_STYLE_SETTINGS);
    assert.equal(validateVideoModifiers(defaults).ok, true);
    const { subtitle: _omitted, ...legacyMods } = defaults;
    assert.equal(validateVideoModifiers(legacyMods).ok, true);

    // Merge & clamp
    const merged = mergeVideoModifiers(defaults, {
      subtitle: { scale: 9, pos: -10, bgOpacity: 2, outlineSize: 20, autoScalePip: false },
    });
    const clamped = clampVideoModifiers(merged);
    assert.equal(clamped.subtitle?.scale, 3.0);
    assert.equal(clamped.subtitle?.pos, 0);
    assert.equal(clamped.subtitle?.bgOpacity, 1);
    assert.equal(clamped.subtitle?.outlineSize, 10);
    assert.equal(clamped.subtitle?.autoScalePip, false);

    // Reject bad color / range
    assert.equal(
      validatePartialVideoModifiers({ subtitle: { color: 'not-hex' } }).ok,
      false,
    );
    assert.equal(
      validatePartialVideoModifiers({ subtitle: { scale: 0.05 } }).ok,
      false,
    );

    // secondarySubId validation
    const st = createInitialPlaybackState();
    assert.equal(isPlaybackState({ ...st, secondarySubId: 4 }), true);
    assert.equal(isPlaybackState({ ...st, secondarySubId: null }), true);
    assert.equal(isPlaybackState({ ...st, secondarySubId: -1 }), false);

    // floatplay://queue round-trip
    const qUri = buildQueueUri(
      { url: 'https://www.youtube.com/watch?v=abc123', title: 'Queued Video' },
      { resolveWithYtdlp: true, playNext: true },
    );
    const parsedQ = parseFloatPlayUri(qUri);
    assert.equal(parsedQ.ok, true);
    if (parsedQ.ok && parsedQ.value.action === 'queue') {
      assert.equal(parsedQ.value.payload.title, 'Queued Video');
      assert.equal(parsedQ.value.resolveWithYtdlp, true);
      assert.equal(parsedQ.value.playNext, true);
    }

    // floatplay://room round-trip + shorthand path + ws/wss relay guard
    const roomUri = buildRoomUri({
      code: 'k7m- 9p2',
      relay: 'ws://192.168.1.42:21471/wt/ws',
      token: 'secret123',
      name: 'Alex',
    });
    const parsedRoom = parseFloatPlayUri(roomUri);
    assert.equal(parsedRoom.ok, true);
    if (parsedRoom.ok && parsedRoom.value.action === 'room') {
      assert.equal(parsedRoom.value.code, 'K7M9P2');
      assert.equal(parsedRoom.value.relay, 'ws://192.168.1.42:21471/wt/ws');
      assert.equal(parsedRoom.value.token, 'secret123');
      assert.equal(parsedRoom.value.name, 'Alex');
    }
    const shortRoom = parseFloatPlayUri('floatplay://room/AB-12 CD?relay=wss://relay.example/wt/ws');
    assert.equal(shortRoom.ok, true);
    if (shortRoom.ok && shortRoom.value.action === 'room') {
      assert.equal(shortRoom.value.code, 'AB12CD');
    }

    // Room display name sanitization (strip control chars, cap at 32 chars, drop blank)
    const longNameUri = buildRoomUri({
      code: 'AB12CD',
      name: `  Al\u0000\nex-${'x'.repeat(40)}  `,
    });
    const parsedLongName = parseFloatPlayUri(longNameUri);
    assert.equal(parsedLongName.ok, true);
    if (parsedLongName.ok && parsedLongName.value.action === 'room') {
      assert.equal(parsedLongName.value.name?.length, 32);
      assert.equal(parsedLongName.value.name?.startsWith('Alex-'), true);
    }
    const blankNameParsed = parseFloatPlayUri('floatplay://room?code=AB12CD&name=%20%0A%09');
    assert.equal(blankNameParsed.ok, true);
    if (blankNameParsed.ok && blankNameParsed.value.action === 'room') {
      assert.equal('name' in blankNameParsed.value, false);
    }

    // Relay URL hardening (reject non-ws, credentials, fragments, control chars, excessive length)
    assert.equal(
      parseFloatPlayUri('floatplay://room?code=AB12CD&relay=http://evil.example/wt').ok,
      false,
    );
    assert.equal(
      parseFloatPlayUri('floatplay://room?code=AB12CD&relay=ws://user:pass@relay.example/wt/ws').ok,
      false,
    );
    assert.equal(
      parseFloatPlayUri('floatplay://room?code=AB12CD&relay=wss://relay.example/wt/ws%23frag').ok,
      false,
    );
    assert.equal(
      parseFloatPlayUri('floatplay://room?code=AB12CD&relay=wss://relay.example/wt/ws%23').ok,
      false,
    );
    assert.equal(
      parseFloatPlayUri('floatplay://room?code=AB12CD&relay=wss://relay.example/wt/ws%0D%0A').ok,
      false,
    );
    assert.throws(() =>
      buildRoomUri({ code: 'AB12CD', relay: 'ws://user:pass@relay.example/wt/ws' }),
    );
    assert.throws(() =>
      buildRoomUri({ code: 'AB12CD', relay: 'ws://relay.example/wt/ws#' }),
    );
    assert.throws(() =>
      buildRoomUri({ code: 'AB12CD', relay: 'ws://relay.example/wt/ws\tbad' }),
    );
    assert.throws(() =>
      buildRoomUri({ code: 'AB12CD', relay: `wss://relay.example/${'a'.repeat(2050)}` }),
    );

    // Room token cap (<= 256 allowed, > 256 or control chars rejected)
    assert.equal(
      parseFloatPlayUri(`floatplay://room?code=AB12CD&token=${'a'.repeat(256)}`).ok,
      true,
    );
    assert.equal(
      parseFloatPlayUri(`floatplay://room?code=AB12CD&token=${'a'.repeat(257)}`).ok,
      false,
    );
    assert.throws(() => buildRoomUri({ code: 'AB12CD', token: 'a'.repeat(257) }));
    assert.throws(() => buildRoomUri({ code: 'AB12CD', token: 'bad\ntoken' }));

    assert.equal(parseFloatPlayUri('floatplay://room?code=---').ok, false);
    assert.equal(parseFloatPlayUri('floatplay://room?code=A1B').ok, false);
    assert.throws(() => buildRoomUri({ code: '---' }));
    assert.throws(() => buildRoomUri({ code: 'A1B' }));

    // audioUrl parsing in parseFloatPlayUri (respecting allowFileUrl)
    const parsedAudio = parseFloatPlayUri(
      'floatplay://play?url=https%3A%2F%2Fexample.com%2Fv.mp4&audioUrl=https%3A%2F%2Fexample.com%2Fa.m4a',
    );
    assert.equal(parsedAudio.ok, true);
    if (parsedAudio.ok && parsedAudio.value.action === 'play') {
      assert.equal(parsedAudio.value.payload.audioUrl, 'https://example.com/a.m4a');
    }
    const parsedBlankAudio = parseFloatPlayUri(
      'floatplay://play?url=https%3A%2F%2Fexample.com%2Fv.mp4&audioUrl=%20%20',
    );
    assert.equal(parsedBlankAudio.ok, true);
    if (parsedBlankAudio.ok && parsedBlankAudio.value.action === 'play') {
      assert.equal('audioUrl' in parsedBlankAudio.value.payload, false);
    }
    assert.equal(
      parseFloatPlayUri(
        'floatplay://play?url=https%3A%2F%2Fexample.com%2Fv.mp4&audioUrl=file%3A%2F%2F%2Fetc%2Fpasswd',
        { allowFileUrl: false },
      ).ok,
      false,
    );
    assert.equal(
      parseFloatPlayUri(
        'floatplay://play?url=https%3A%2F%2Fexample.com%2Fv.mp4&audioUrl=file%3A%2F%2F%2Ftmp%2Fa.m4a',
        { allowFileUrl: true },
      ).ok,
      true,
    );

    // WatchTogetherMedia stremio infoHash & fileIdx validation
    assert.equal(
      isWatchTogetherMedia({
        kind: 'stremio',
        imdbId: 'tt0903747',
        season: 1,
        episode: 2,
        infoHash: '0123456789abcdef0123456789abcdef01234567',
        fileIdx: 0,
      }),
      true,
    );
    assert.equal(
      validateWatchTogetherMedia({
        kind: 'stremio',
        imdbId: 'tt0903747',
        infoHash: null,
        fileIdx: null,
      }).ok,
      true,
    );
    assert.equal(
      validateWatchTogetherMedia({
        kind: 'stremio',
        imdbId: 'tt0903747',
        infoHash: 'not-hex!',
      }).ok,
      false,
    );
    assert.equal(
      validateWatchTogetherMedia({
        kind: 'stremio',
        imdbId: 'tt0903747',
        infoHash: 'a'.repeat(65),
      }).ok,
      false,
    );
    assert.equal(
      validateWatchTogetherMedia({
        kind: 'stremio',
        imdbId: 'tt0903747',
        fileIdx: -1,
      }).ok,
      false,
    );
    assert.equal(
      validateWatchTogetherMedia({
        kind: 'stremio',
        imdbId: 'tt0903747',
        fileIdx: 1.5,
      }).ok,
      false,
    );

    // addToQueue & queueChanged RPC validation
    assert.equal(
      isRpcRequest({
        type: 'addToQueue',
        payload: { url: 'https://example.com/video.mp4' },
        resolveWithYtdlp: false,
        playNext: true,
      }),
      true,
    );
    assert.equal(
      isRpcRequest({
        type: 'addToQueue',
        payload: { url: 'https://example.com/video.mp4' },
        thumbnailUrl: 'https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg',
        durationSec: 212.5,
      }),
      true,
    );
    assert.equal(
      validateRpcRequest({
        type: 'addToQueue',
        payload: { url: 'https://example.com/video.mp4' },
        thumbnailUrl: 'data:image/png;base64,abc',
      }).ok,
      false,
    );
    assert.equal(
      validateRpcRequest({
        type: 'addToQueue',
        payload: { url: 'https://example.com/video.mp4' },
        thumbnailUrl: `https://example.com/${'a'.repeat(2040)}.jpg`,
      }).ok,
      false,
    );
    assert.equal(
      validateRpcRequest({
        type: 'addToQueue',
        payload: { url: 'https://example.com/video.mp4' },
        durationSec: 0,
      }).ok,
      false,
    );
    assert.equal(
      validateRpcRequest({
        type: 'addToQueue',
        payload: { url: 'https://example.com/video.mp4' },
        durationSec: -5,
      }).ok,
      false,
    );
    assert.equal(
      validateRpcRequest({
        type: 'addToQueue',
        payload: { url: 'https://example.com/video.mp4' },
        durationSec: Number.NaN,
      }).ok,
      false,
    );
    assert.equal(validateRpcEvent({ type: 'queueChanged', queueLength: 3 }).ok, true);
    assert.equal(validateRpcEvent({ type: 'queueChanged', queueLength: -1 }).ok, false);
  });

  it('validates and round-trips optional thumbnailUrl and durationSec on floatplay://queue URIs', () => {
    assert.equal(
      isValidHttpThumbnailUrl('https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg'),
      true,
    );
    assert.equal(isValidHttpThumbnailUrl('http://127.0.0.1:8080/thumb.jpg'), true);
    assert.equal(isValidHttpThumbnailUrl('data:image/png;base64,abc'), false);
    assert.equal(isValidHttpThumbnailUrl('javascript:alert(1)'), false);
    assert.equal(isValidHttpThumbnailUrl('https://user:pass@example.com/a.jpg'), false);
    assert.equal(isValidHttpThumbnailUrl('https://example.com/a.jpg#frag'), false);
    assert.equal(isValidHttpThumbnailUrl('https://example.com/a.jpg\n'), false);
    assert.equal(isValidHttpThumbnailUrl('https://example.com/a.jpg '), false);
    assert.equal(isValidHttpThumbnailUrl(`https://example.com/${'x'.repeat(2040)}`), false);

    const legacyUri = buildQueueUri({ url: 'https://example.com/v.mp4' });
    assert.equal(legacyUri.includes('thumbnailUrl='), false);
    assert.equal(legacyUri.includes('durationSec='), false);
    const parsedLegacy = parseFloatPlayUri(legacyUri);
    assert.equal(parsedLegacy.ok, true);
    if (parsedLegacy.ok && parsedLegacy.value.action === 'queue') {
      assert.equal('thumbnailUrl' in parsedLegacy.value, false);
      assert.equal('durationSec' in parsedLegacy.value, false);
    }

    const uri = buildQueueUri(
      { url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ', title: 'Track' },
      {
        resolveWithYtdlp: true,
        playNext: true,
        thumbnailUrl: 'https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg',
        durationSec: 212.5,
      },
    );
    const parsed = parseFloatPlayUri(uri);
    assert.equal(parsed.ok, true);
    if (parsed.ok && parsed.value.action === 'queue') {
      assert.equal(
        parsed.value.thumbnailUrl,
        'https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg',
      );
      assert.equal(parsed.value.durationSec, 212.5);
    }

    assert.throws(() =>
      buildQueueUri(
        { url: 'https://example.com/v.mp4' },
        { thumbnailUrl: 'javascript:alert(1)' },
      ),
    );
    assert.throws(() =>
      buildQueueUri({ url: 'https://example.com/v.mp4' }, { durationSec: 0 }),
    );
    assert.equal(
      parseFloatPlayUri(
        'floatplay://queue?url=https%3A%2F%2Fexample.com%2Fv.mp4&thumbnailUrl=ftp%3A%2F%2Fexample.com%2Ft.jpg',
      ).ok,
      false,
    );
    assert.equal(
      parseFloatPlayUri(
        'floatplay://queue?url=https%3A%2F%2Fexample.com%2Fv.mp4&thumbnailUrl=https%3A%2F%2Fexample.com%2Ft.jpg%0A',
      ).ok,
      false,
    );
    assert.equal(
      parseFloatPlayUri(
        'floatplay://queue?url=https%3A%2F%2Fexample.com%2Fv.mp4&durationSec=-3',
      ).ok,
      false,
    );
    assert.equal(
      parseFloatPlayUri(
        'floatplay://queue?url=https%3A%2F%2Fexample.com%2Fv.mp4&durationSec=abc',
      ).ok,
      false,
    );
    assert.equal(
      parseFloatPlayUri(
        'floatplay://queue?url=https%3A%2F%2Fexample.com%2Fv.mp4&durationSec=',
      ).ok,
      false,
    );
  });

  it('validates and round-trips optional mediaType on OpenMediaPayload', () => {
    assert.equal(
      validateOpenMediaPayload({
        url: 'https://example.com/dune.mp4',
        imdbId: 'tt15239678',
        mediaType: 'movie',
      }).ok,
      true,
    );
    assert.equal(
      validateOpenMediaPayload({
        url: 'https://example.com/show.mp4',
        imdbId: 'tt0944947',
        mediaType: 'series',
        season: 1,
        episode: 2,
      }).ok,
      true,
    );
    assert.equal(
      validateOpenMediaPayload({
        url: 'https://example.com/anime.mp4',
        mediaType: 'anime',
      }).ok,
      false,
    );
    assert.equal(
      validateOpenMediaPayload({
        url: 'https://example.com/movie.mp4',
        mediaType: 'Movie',
      }).ok,
      false,
    );

    const movieUri = buildPlayUri({
      url: 'https://example.com/dune.mp4',
      title: 'Dune Part 2',
      imdbId: 'tt15239678',
      mediaType: 'movie',
    });
    assert.equal(movieUri.includes('mediaType=movie'), true);
    const parsedMovie = parseFloatPlayUri(movieUri);
    assert.equal(parsedMovie.ok, true);
    if (parsedMovie.ok && parsedMovie.value.action === 'play') {
      assert.equal(parsedMovie.value.payload.mediaType, 'movie');
    }

    const queueSeriesUri = buildQueueUri({
      url: 'https://example.com/show-s01e02.mp4',
      mediaType: 'series',
    });
    const parsedQueue = parseFloatPlayUri(queueSeriesUri);
    assert.equal(parsedQueue.ok, true);
    if (parsedQueue.ok && parsedQueue.value.action === 'queue') {
      assert.equal(parsedQueue.value.payload.mediaType, 'series');
    }

    assert.equal(
      parseFloatPlayUri('floatplay://play?url=https%3A%2F%2Fexample.com%2Fv.mp4&mediaType=anime').ok,
      false,
    );
  });
});

type VideoModifiersEq = [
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
