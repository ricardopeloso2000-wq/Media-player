import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  createInitialPlaybackState,
  isPlaybackState,
  type Bookmark,
  type GameProcessInfo,
  type PlatformCapabilities,
  type PlaybackState,
} from '@floatplay/protocol';
import { shouldKeepHudVisible } from '../src/lib/hudState.ts';
import {
  formatDelayMs,
  getEqPresetBands,
  parseCropInputs,
  stepDelayMs,
} from '../src/lib/inspector.ts';
import {
  FloatPlayDesktopBridge,
  createDemoGames,
  createDemoPlaybackState,
  findNextStremioEpisode,
  pickBestStremioAddonStream,
  type StremioAddonStream,
  type StremioAuthState,
  type StremioSeriesContext,
  type TauriApiAdapter,
  type UserPreferencesDto,
} from '../src/lib/ipc.ts';

describe('IPC Bridge, state helpers & HUD visibility', () => {
  it('produces valid protocol-compliant demo PlaybackState', () => {
    const state = createDemoPlaybackState();
    assert.equal(isPlaybackState(state), true);
  });

  it('merges modifiers, preserves base speed during Hold-to-Boost & Silence Skip', async () => {
    const bridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: true,
    });

    await bridge.setModifiers({
      speed: 1.5,
      silenceSkip: { enabled: true, skipSpeed: 3.2 },
    });
    assert.equal(bridge.getSnapshot().state.effectiveSpeed, 1.5);

    bridge.setSilenceSimulatedActive(true);
    assert.equal(bridge.getSnapshot().state.effectiveSpeed, 3.2);

    await bridge.setHoldBoost(true, 2.5);
    assert.equal(bridge.getSnapshot().state.holdBoostActive, true);
    assert.equal(bridge.getSnapshot().state.effectiveSpeed, 3.75);

    // Releasing Hold-to-Boost cleanly restores silence skip or base speed
    await bridge.setHoldBoost(false);
    assert.equal(bridge.getSnapshot().state.holdBoostActive, false);
    assert.equal(bridge.getSnapshot().state.effectiveSpeed, 3.2);

    bridge.setSilenceSimulatedActive(false);
    assert.equal(bridge.getSnapshot().state.effectiveSpeed, 1.5);

    await bridge.resetModifiers();
    assert.equal(bridge.getSnapshot().state.modifiers.speed, 1.0);
    assert.equal(bridge.getSnapshot().state.effectiveSpeed, 1.0);

    bridge.dispose();
  });

  it('supports A-B loop, bookmarks, Undo Skip toast, RPC auth, and anti-cheat guard', async () => {
    const bridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: true,
    });

    // A-B loop
    await bridge.setAbLoopPoint('a', 120);
    const loop = await bridge.setAbLoopPoint('b', 240);
    assert.deepEqual(loop, { aSec: 120, bSec: 240, enabled: true });
    const cleared = await bridge.setAbLoopPoint('clear');
    assert.deepEqual(cleared, { aSec: null, bSec: null, enabled: false });

    // Bookmarks
    const created = await bridge.addBookmark('Boss fight', 420);
    assert.ok(bridge.getSnapshot().bookmarks.some((b) => b.id === created.id));
    await bridge.removeBookmark(created.id);
    assert.equal(
      bridge.getSnapshot().bookmarks.some((b) => b.id === created.id),
      false,
    );

    // Skip + Undo Skip restores pre-skip timestamp
    await bridge.seek(96, false);
    const opSeg = bridge.getSnapshot().state.skipSegments[0]!;
    await bridge.triggerSkipSegment(opSeg);
    assert.equal(bridge.getSnapshot().state.timePosSec, opSeg.endSec);
    assert.ok(bridge.getSnapshot().undoSkipToast !== null);
    await bridge.undoLastSkip();
    assert.equal(bridge.getSnapshot().state.timePosSec, 96);
    assert.equal(bridge.getSnapshot().undoSkipToast, null);

    // RPC Auth prompt
    bridge.triggerAuthPrompt('app.example.com');
    assert.equal(bridge.getSnapshot().authPrompt?.origin, 'app.example.com');
    await bridge.respondAuthPrompt('app.example.com', true);
    assert.equal(bridge.getSnapshot().authPrompt, null);

    // Anti-cheat blocked game vs safe DX12 game
    const blockedRes = await bridge.attachToGame(31044); // ELDENRING (EasyAntiCheat)
    assert.equal(blockedRes.ok, false);
    assert.equal(bridge.getSnapshot().state.attachedGame, null);

    const safeRes = await bridge.attachToGame(14820); // Cyberpunk2077 (DX12 safe)
    assert.equal(safeRes.ok, true);
    assert.equal(bridge.getSnapshot().state.windowMode, 'game_hook');
    assert.equal(bridge.getSnapshot().state.attachedGame?.exeName, 'Cyberpunk2077.exe');

    await bridge.detachFromGame();
    assert.equal(bridge.getSnapshot().state.windowMode, 'overlay');
    assert.equal(bridge.getSnapshot().state.attachedGame, null);

    bridge.dispose();
  });

  it('evaluates HUD idle auto-hide visibility rules and inspector helpers', () => {
    const base = {
      idleMedia: false,
      pointerActive: false,
      hoveringControls: false,
      paused: false,
      menuOpen: false,
      paletteOpen: false,
      inspectorOpen: false,
      hasApprovalToast: false,
      hasUndoToast: false,
    };

    // Idle after 1.8s with active media -> hidden (opacity-0 cursor-none)
    assert.equal(shouldKeepHudVisible(base), false);
    assert.equal(shouldKeepHudVisible({ ...base, hoveringControls: true }), true);
    assert.equal(shouldKeepHudVisible({ ...base, paused: true, menuOpen: true }), true);
    assert.equal(shouldKeepHudVisible({ ...base, hasApprovalToast: true }), true);
    assert.equal(shouldKeepHudVisible({ ...base, hasUndoToast: true }), true);
    assert.equal(shouldKeepHudVisible({ ...base, idleMedia: true }), true);

    assert.deepEqual(parseCropInputs('1920', '800', '0', '140'), {
      w: 1920,
      h: 800,
      x: 0,
      y: 140,
    });
    assert.equal(parseCropInputs('0', '800', '0', '0'), null);
    assert.equal(stepDelayMs(50, -100, -10000, 10000), -50);
    assert.equal(formatDelayMs(150), '+150 ms');
    assert.equal(getEqPresetBands('vocal').length, 10);
  });

  it('runs initTauri listeners and initial fetches concurrently without invoking list_game_processes at startup', async () => {
    const invokedCommands: string[] = [];
    const listenedEvents: string[] = [];
    const deferredResolvers: Array<() => void> = [];

    const hydratedState: PlaybackState = {
      ...createInitialPlaybackState(),
      idle: false,
      paused: true,
      timePosSec: 42,
      durationSec: 600,
    };
    const hydratedBookmarks: Bookmark[] = [
      {
        id: 'bm-tauri-1',
        mediaKey: 'tt999',
        timeSec: 42,
        label: 'Saved spot',
        createdAt: '2026-12-01T00:00:00Z',
      },
    ];
    const hydratedPrefs: UserPreferencesDto = {
      alwaysOnTop: false,
      holdBoostMultiplier: 3.25,
      skipPrefs: {
        sponsorBlockEnabled: true,
        aniSkipEnabled: false,
        chapterAutoSkipEnabled: false,
        autoSkipEnabled: true,
        autoSkipCategories: ['sponsor', 'op'],
      },
      bufferPreset: 'low_internet',
    };
    const gameList: GameProcessInfo[] = createDemoGames();

    const mockTauriApi: TauriApiAdapter = {
      invoke: <T>(command: string): Promise<T> => {
        invokedCommands.push(command);
        return new Promise<T>((resolve) => {
          deferredResolvers.push(() => {
            if (command === 'get_playback_state') {
              resolve(hydratedState as unknown as T);
            } else if (command === 'get_user_preferences') {
              resolve(hydratedPrefs as unknown as T);
            } else if (command === 'get_bookmarks') {
              resolve(hydratedBookmarks as unknown as T);
            } else if (command === 'list_game_processes') {
              resolve(gameList as unknown as T);
            } else {
              resolve(undefined as unknown as T);
            }
          });
        });
      },
      listen: <T>(
        event: string,
        _handler: (event: { payload: T }) => void,
      ): Promise<() => void> => {
        listenedEvents.push(event);
        return new Promise<() => void>((resolve) => {
          deferredResolvers.push(() => resolve(() => undefined));
        });
      },
    };

    const bridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
      tauriApi: mockTauriApi,
    });

    assert.deepEqual(bridge.getSnapshot().games, []);
    assert.equal(bridge.getSnapshot().skipPrefs.autoSkipEnabled, false);
    assert.equal(bridge.getSnapshot().bufferPreset, 'balanced');

    const startPromise = bridge.start();
    // Yield a microtask tick so all parallel calls inside initTauri() have started
    await Promise.resolve();

    // All 9 listeners + initial state/prefs/settings/stremio fetches must be dispatched in parallel before any resolve
    assert.equal(listenedEvents.length, 9);
    assert.ok(listenedEvents.includes('floatplay://prefs-changed'));
    assert.deepEqual(invokedCommands, [
      'get_playback_state',
      'get_user_preferences',
      'get_bookmarks',
      'get_keybinds',
      'get_platform_capabilities',
      'get_stremio_auth_state',
      'get_stremio_series_context',
    ]);
    assert.equal(invokedCommands.includes('list_game_processes'), false);

    // Resolve all pending startup promises
    while (deferredResolvers.length > 0) {
      deferredResolvers.shift()?.();
    }
    await startPromise;

    assert.equal(invokedCommands.includes('list_game_processes'), false);
    assert.equal(bridge.getSnapshot().mode, 'tauri');
    assert.equal(bridge.getSnapshot().state.timePosSec, 42);
    assert.equal(bridge.getSnapshot().alwaysOnTop, false);
    assert.equal(bridge.getSnapshot().holdBoostMultiplier, 3.25);
    assert.equal(bridge.getSnapshot().skipPrefs.autoSkipEnabled, true);
    assert.equal(bridge.getSnapshot().skipPrefs.aniSkipEnabled, false);
    assert.equal(bridge.getSnapshot().bufferPreset, 'low_internet');
    assert.equal(bridge.getSnapshot().bookmarks.length, 1);
    assert.equal(bridge.getSnapshot().games.length, 0);

    // Lazy game load (singleflight across concurrent calls)
    const p1 = bridge.ensureGameProcessesLoaded();
    const p2 = bridge.refreshGameProcesses();
    assert.deepEqual(invokedCommands, [
      'get_playback_state',
      'get_user_preferences',
      'get_bookmarks',
      'get_keybinds',
      'get_platform_capabilities',
      'get_stremio_auth_state',
      'get_stremio_series_context',
      'list_game_processes',
    ]);
    while (deferredResolvers.length > 0) {
      deferredResolvers.shift()?.();
    }
    const [res1, res2] = await Promise.all([p1, p2]);
    assert.equal(res1.length, gameList.length);
    assert.equal(res2.length, gameList.length);
    assert.equal(bridge.getSnapshot().games.length, gameList.length);

    // Subsequent ensureGameProcessesLoaded() returns cached games without re-invoking IPC
    const cached = await bridge.ensureGameProcessesLoaded();
    assert.equal(cached.length, gameList.length);
    assert.equal(
      invokedCommands.filter((c) => c === 'list_game_processes').length,
      1,
    );

    // Explicit refreshGameProcesses() still re-queries OS processes on demand
    const p3 = bridge.refreshGameProcesses();
    while (deferredResolvers.length > 0) {
      deferredResolvers.shift()?.();
    }
    await p3;
    assert.equal(
      invokedCommands.filter((c) => c === 'list_game_processes').length,
      2,
    );

    bridge.dispose();
  });

  it('lazily loads game processes when opening Sync tab in Tauri mode', async () => {
    const invokedCommands: string[] = [];
    const gameList = createDemoGames();

    const mockTauriApi: TauriApiAdapter = {
      invoke: async <T>(command: string): Promise<T> => {
        invokedCommands.push(command);
        if (command === 'get_playback_state') {
          return createInitialPlaybackState() as unknown as T;
        }
        if (command === 'get_bookmarks') {
          return [] as unknown as T;
        }
        if (command === 'list_game_processes') {
          return gameList as unknown as T;
        }
        return undefined as unknown as T;
      },
      listen: async () => () => undefined,
    };

    const bridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
      tauriApi: mockTauriApi,
    });

    await bridge.start();
    assert.equal(invokedCommands.includes('list_game_processes'), false);

    // Switching to 'transform' tab does not trigger game process scan
    bridge.setInspectorTab('transform');
    await Promise.resolve();
    assert.equal(invokedCommands.includes('list_game_processes'), false);

    // Switching to 'sync' tab triggers lazy game process scan
    bridge.setInspectorTab('sync');
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(invokedCommands.includes('list_game_processes'), true);
    assert.equal(bridge.getSnapshot().games.length, gameList.length);

    bridge.dispose();
  });

  it('toggles setExcludeFromCapture and setScreenShareMode with mutual exclusion and supports closeWebPlayer', async () => {
    const calls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const mockTauriApi: TauriApiAdapter = {
      invoke: async <T>(
        command: string,
        args?: Record<string, unknown>,
      ): Promise<T> => {
        calls.push({ command, args });
        return undefined as unknown as T;
      },
      listen: async () => () => undefined,
    };

    const bridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: true,
      tauriApi: mockTauriApi,
    });

    await bridge.setExcludeFromCapture(true);
    assert.equal(bridge.getSnapshot().state.excludeFromCapture, true);
    assert.equal(bridge.getSnapshot().state.screenShareMode, false);

    // Enabling single-window share mode clears excludeFromCapture
    await bridge.setScreenShareMode(true);
    assert.equal(bridge.getSnapshot().state.screenShareMode, true);
    assert.equal(bridge.getSnapshot().state.excludeFromCapture, false);

    // Re-enabling excludeFromCapture clears screenShareMode
    await bridge.setExcludeFromCapture(true);
    assert.equal(bridge.getSnapshot().state.excludeFromCapture, true);
    assert.equal(bridge.getSnapshot().state.screenShareMode, false);

    await bridge.closeWebPlayer();
    assert.equal(bridge.getSnapshot().state.playbackBackend, 'mpv');

    assert.deepEqual(calls, [
      { command: 'set_exclude_from_capture', args: { excluded: true } },
      { command: 'set_screen_share_mode', args: { enabled: true } },
      { command: 'set_exclude_from_capture', args: { excluded: true } },
      { command: 'close_web_player', args: undefined },
    ]);

    // Demo mode openMedia with playbackBackend: 'webview' + closeWebPlayer
    const demoBridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
    });
    await demoBridge.openMedia({
      url: 'https://www.netflix.com/watch/80057281',
      title: 'Netflix Stream',
      playbackBackend: 'webview',
    });
    assert.equal(demoBridge.getSnapshot().state.playbackBackend, 'webview');
    await demoBridge.closeWebPlayer();
    assert.equal(demoBridge.getSnapshot().state.playbackBackend, 'mpv');

    bridge.dispose();
    demoBridge.dispose();
  });

  it('returns default Windows capabilities in demo mode and hydrates OS capabilities in Tauri mode', async () => {
    const demoBridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
    });
    const defaultCaps = await demoBridge.getPlatformCapabilities();
    assert.deepEqual(defaultCaps, {
      os: 'windows',
      displayServer: 'win32',
      supportsExcludeFromCapture: true,
      supportsScreenShareMode: true,
      supportsGameHook: true,
      webviewDrmSupport: 'full',
      primaryModifierLabel: 'Ctrl',
    });
    demoBridge.dispose();

    const macCaps: PlatformCapabilities = {
      os: 'macos',
      displayServer: 'cocoa',
      supportsExcludeFromCapture: true,
      supportsScreenShareMode: false,
      supportsGameHook: false,
      webviewDrmSupport: 'fairplay',
      primaryModifierLabel: 'Cmd',
    };
    const mockTauriApi: TauriApiAdapter = {
      invoke: async <T>(command: string): Promise<T> => {
        if (command === 'get_platform_capabilities') {
          return macCaps as unknown as T;
        }
        return undefined as unknown as T;
      },
      listen: async () => () => undefined,
    };

    const tauriBridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
      tauriApi: mockTauriApi,
    });
    const fetched = await tauriBridge.getPlatformCapabilities();
    assert.deepEqual(fetched, macCaps);
    assert.deepEqual(tauriBridge.getSnapshot().platformCapabilities, macCaps);
    tauriBridge.dispose();
  });

  it('manages Stremio auth, local episode switch, and addon stream fetch/play in demo and Tauri modes', async () => {
    const demoBridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: true,
    });

    // Stremio auth transitions in demo mode
    assert.equal(demoBridge.getSnapshot().stremioAuth.connected, false);
    const loggedIn = await demoBridge.loginStremio('user@stremio.example', 'secret123');
    assert.equal(loggedIn.connected, true);
    assert.equal(loggedIn.email, 'user@stremio.example');
    assert.equal(loggedIn.syncProgressEnabled, true);

    const toggledOff = await demoBridge.setStremioSyncEnabled(false);
    assert.equal(toggledOff.syncProgressEnabled, false);

    const disconnected = await demoBridge.disconnectStremio();
    assert.equal(disconnected.connected, false);
    assert.equal(disconnected.email, null);

    const keyConnected = await demoBridge.connectStremioAuthKey('demo-auth-key-xyz');
    assert.equal(keyConnected.connected, true);

    // Local Tier 1 episode switch
    const ctx = demoBridge.getSnapshot().stremioContext;
    assert.ok(ctx !== null);
    assert.equal(ctx.activeEpisode, 1);

    const localState = await demoBridge.playStremioLocalEpisode(
      ctx.activeInfoHash!,
      1,
      'Cyberpunk: Edgerunners · S01E02 — Like A Boy',
      ctx.imdbId,
      1,
      2,
    );
    assert.equal(localState.media?.episode, 2);
    assert.equal(localState.media?.url, `http://127.0.0.1:11470/${ctx.activeInfoHash}/1`);
    assert.equal(demoBridge.getSnapshot().stremioContext?.activeEpisode, 2);
    assert.equal(
      demoBridge
        .getSnapshot()
        .stremioContext?.episodes.find((e) => e.episode === 2)?.isCurrent,
      true,
    );

    // Tier 2 addon stream fetch & play
    const streams = await demoBridge.fetchStremioEpisodeStreams(ctx.imdbId, 1, 4);
    assert.ok(streams.length >= 2);
    const httpStream = streams.find((s) => Boolean(s.url))!;
    const addonState = await demoBridge.playStremioAddonStream(
      httpStream,
      ctx.imdbId,
      1,
      4,
      'Cyberpunk: Edgerunners · S01E04 — Lucky You',
    );
    assert.equal(addonState.media?.url, httpStream.url);
    assert.equal(addonState.media?.episode, 4);
    assert.equal(demoBridge.getSnapshot().stremioContext?.activeEpisode, 4);

    demoBridge.dispose();

    // Tauri mode IPC wiring + floatplay://stremio-context event
    const eventHandlers = new Map<string, (ev: { payload: unknown }) => void>();
    const tauriCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const mockAuth: StremioAuthState = {
      connected: true,
      email: 'tauri@stremio.example',
      syncProgressEnabled: true,
      statusMessage: 'Connected',
    };
    const mockContext: StremioSeriesContext = {
      imdbId: 'tt0944947',
      seriesTitle: 'Game of Thrones',
      activeInfoHash: 'hash123',
      activeFileIndex: 0,
      activeSeason: 1,
      activeEpisode: 1,
      seasons: [1],
      addonStreamsAvailable: true,
      episodes: [
        {
          id: 'tt0944947:1:1',
          season: 1,
          episode: 1,
          title: 'Winter Is Coming',
          localFileIndex: 0,
          isCurrent: true,
          watched: false,
        },
        {
          id: 'tt0944947:1:2',
          season: 1,
          episode: 2,
          title: 'The Kingsroad',
          localFileIndex: 1,
          isCurrent: false,
          watched: false,
        },
      ],
    };
    const mockAddonStreams: StremioAddonStream[] = [
      {
        addonName: 'Torrentio',
        name: '1080p',
        title: 'Game.of.Thrones.S01E02.1080p',
        infoHash: 'addonhash',
        fileIdx: 0,
      },
    ];

    const mockTauriApi: TauriApiAdapter = {
      invoke: async <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
        tauriCalls.push({ command, args });
        if (command === 'get_playback_state') {
          return createInitialPlaybackState() as unknown as T;
        }
        if (command === 'get_stremio_auth_state') {
          return { connected: false, syncProgressEnabled: true } as unknown as T;
        }
        if (command === 'get_stremio_series_context') {
          return null as unknown as T;
        }
        if (command === 'login_stremio') {
          return mockAuth as unknown as T;
        }
        if (command === 'fetch_stremio_episode_streams') {
          return mockAddonStreams as unknown as T;
        }
        if (command === 'play_stremio_addon_stream' || command === 'play_stremio_local_episode') {
          return {
            ...createInitialPlaybackState(),
            idle: false,
            media: {
              url: 'http://127.0.0.1:11470/hash123/1',
              title: String(args?.title ?? 'Episode'),
              imdbId: String(args?.imdbId ?? 'tt0944947'),
              season: Number(args?.season ?? 1),
              episode: Number(args?.episode ?? 2),
            },
          } as unknown as T;
        }
        return undefined as unknown as T;
      },
      listen: async <T>(event: string, handler: (ev: { payload: T }) => void) => {
        eventHandlers.set(event, handler as (ev: { payload: unknown }) => void);
        return () => undefined;
      },
    };

    const tauriBridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
      tauriApi: mockTauriApi,
    });
    await tauriBridge.start();

    eventHandlers.get('floatplay://stremio-context')?.({ payload: mockContext });
    assert.equal(tauriBridge.getSnapshot().stremioContext?.imdbId, 'tt0944947');

    const tauriLogin = await tauriBridge.loginStremio('tauri@stremio.example', 'pw');
    assert.equal(tauriLogin.connected, true);

    const fetchedStreams = await tauriBridge.fetchStremioEpisodeStreams('tt0944947', 1, 2);
    assert.equal(fetchedStreams.length, 1);
    assert.equal(fetchedStreams[0]?.addonName, 'Torrentio');

    await tauriBridge.playStremioAddonStream(
      fetchedStreams[0]!,
      'tt0944947',
      1,
      2,
      'Game of Thrones · S01E02 — The Kingsroad',
    );
    assert.equal(tauriBridge.getSnapshot().state.media?.episode, 2);
    assert.ok(tauriCalls.some((c) => c.command === 'login_stremio'));
    assert.ok(tauriCalls.some((c) => c.command === 'fetch_stremio_episode_streams'));
    assert.ok(tauriCalls.some((c) => c.command === 'play_stremio_addon_stream'));

    tauriBridge.dispose();
  });

  it('finds next episode across seasons and switches via local torrent or matching addon bingeGroup', async () => {
    const ctx: StremioSeriesContext = {
      imdbId: 'tt0944947',
      seriesTitle: 'Game of Thrones',
      activeInfoHash: 'hash-s1',
      activeFileIndex: 1,
      activeSeason: 1,
      activeEpisode: 2,
      activeBingeGroup: 'torrentio|1080p-group',
      seasons: [1, 2],
      addonStreamsAvailable: true,
      episodes: [
        {
          id: 'tt0944947:1:1',
          season: 1,
          episode: 1,
          title: 'Winter Is Coming',
          localFileIndex: 0,
          isCurrent: false,
          watched: true,
        },
        {
          id: 'tt0944947:1:2',
          season: 1,
          episode: 2,
          title: 'The Kingsroad',
          localFileIndex: 1,
          isCurrent: true,
          watched: false,
        },
        {
          id: 'tt0944947:2:1',
          season: 2,
          episode: 1,
          title: 'The North Remembers',
          localFileIndex: null,
          isCurrent: false,
          watched: false,
        },
      ],
    };

    const nextEp = findNextStremioEpisode(ctx);
    assert.equal(nextEp?.id, 'tt0944947:2:1');

    const picked = pickBestStremioAddonStream(
      [
        { addonName: 'Other', url: 'https://other.example/1.mp4', bingeGroup: 'other' },
        { addonName: 'Torrentio', infoHash: 'abc', bingeGroup: 'torrentio|1080p-group' },
      ],
      ctx.activeBingeGroup,
    );
    assert.equal(picked?.addonName, 'Torrentio');

    const finale = findNextStremioEpisode({
      ...ctx,
      activeSeason: 2,
      activeEpisode: 1,
      episodes: ctx.episodes.map((ep) => ({
        ...ep,
        isCurrent: ep.id === 'tt0944947:2:1',
      })),
    });
    assert.equal(finale, null);

    const demoBridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: true,
    });
    const nextRes = await demoBridge.playNextStremioEpisode();
    assert.equal(nextRes.switched, true);
    assert.equal(nextRes.nextEpisode?.episode, 2);
    assert.equal(demoBridge.getSnapshot().state.media?.episode, 2);

    await demoBridge.addStremioAddon('https://torrentio.strem.fun/manifest.json');
    assert.deepEqual(demoBridge.getSnapshot().stremioAuth.customAddons, [
      'https://torrentio.strem.fun/manifest.json',
    ]);
    await demoBridge.removeStremioAddon('https://torrentio.strem.fun/manifest.json');
    assert.deepEqual(demoBridge.getSnapshot().stremioAuth.customAddons, []);

    demoBridge.dispose();
  });

  it('defaults autoSkipEnabled to false and bufferPreset to balanced, sets optimistic loading on openMedia, and syncs preferences via Tauri IPC', async () => {
    const tauriCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const eventHandlers = new Map<string, (ev: { payload: unknown }) => void>();
    const openDeferred: { resolve?: (state: PlaybackState) => void } = {};

    const mockTauriApi: TauriApiAdapter = {
      invoke: <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
        tauriCalls.push({ command, args });
        if (command === 'get_playback_state') {
          return Promise.resolve(createInitialPlaybackState() as unknown as T);
        }
        if (command === 'open_media') {
          return new Promise<T>((resolve) => {
            openDeferred.resolve = (st) => resolve(st as unknown as T);
          });
        }
        return Promise.resolve(undefined as unknown as T);
      },
      listen: async <T>(event: string, handler: (ev: { payload: T }) => void) => {
        eventHandlers.set(event, handler as (ev: { payload: unknown }) => void);
        return () => undefined;
      },
    };

    const bridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
      tauriApi: mockTauriApi,
    });

    assert.equal(bridge.getSnapshot().skipPrefs.autoSkipEnabled, false);
    assert.equal(bridge.getSnapshot().bufferPreset, 'balanced');

    await bridge.start();

    // Optimistic loading state before open_media resolves
    const openPromise = bridge.openMedia(
      { url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ', title: 'Test Stream' },
      true,
    );
    assert.equal(bridge.getSnapshot().state.idle, false);
    assert.equal(bridge.getSnapshot().state.loading, true);
    assert.equal(bridge.getSnapshot().state.buffering, true);
    assert.equal(bridge.getSnapshot().state.error, null);

    openDeferred.resolve?.({
      ...createInitialPlaybackState(),
      idle: false,
      loading: false,
      buffering: false,
      durationSec: 212,
      media: { url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ', title: 'Test Stream' },
    });
    await openPromise;
    assert.equal(bridge.getSnapshot().state.loading, false);
    assert.equal(bridge.getSnapshot().state.durationSec, 212);

    // time-pos event merges bufferedSec
    eventHandlers.get('floatplay://time-pos')?.({
      payload: { timePosSec: 15, durationSec: 212, bufferedSec: 75 },
    });
    assert.equal(bridge.getSnapshot().state.timePosSec, 15);
    assert.equal(bridge.getSnapshot().state.bufferedSec, 75);

    // Setters invoke exact Tauri IPC commands
    await bridge.setHoldBoostMultiplier(3.5);
    await bridge.setBufferPreset('fast_start');
    await bridge.setSkipPreferences({ autoSkipEnabled: true });

    assert.equal(bridge.getSnapshot().holdBoostMultiplier, 3.5);
    assert.equal(bridge.getSnapshot().bufferPreset, 'fast_start');
    assert.equal(bridge.getSnapshot().skipPrefs.autoSkipEnabled, true);

    assert.ok(
      tauriCalls.some(
        (c) =>
          c.command === 'set_hold_boost_multiplier' &&
          c.args?.multiplier === 3.5,
      ),
    );
    assert.ok(
      tauriCalls.some(
        (c) => c.command === 'set_buffer_preset' && c.args?.preset === 'fast_start',
      ),
    );
    assert.ok(
      tauriCalls.some(
        (c) =>
          c.command === 'set_skip_preferences' &&
          (c.args?.prefs as { autoSkipEnabled?: boolean } | undefined)?.autoSkipEnabled === true,
      ),
    );

    // prefs-changed event syncs snapshot across windows
    eventHandlers.get('floatplay://prefs-changed')?.({
      payload: {
        alwaysOnTop: false,
        holdBoostMultiplier: 2.0,
        skipPrefs: {
          sponsorBlockEnabled: false,
          aniSkipEnabled: true,
          chapterAutoSkipEnabled: false,
          autoSkipEnabled: false,
          autoSkipCategories: ['op'],
        },
        bufferPreset: 'low_internet',
      } satisfies UserPreferencesDto,
    });
    assert.equal(bridge.getSnapshot().alwaysOnTop, false);
    assert.equal(bridge.getSnapshot().holdBoostMultiplier, 2.0);
    assert.equal(bridge.getSnapshot().skipPrefs.autoSkipEnabled, false);
    assert.equal(bridge.getSnapshot().skipPrefs.sponsorBlockEnabled, false);
    assert.equal(bridge.getSnapshot().bufferPreset, 'low_internet');

    bridge.dispose();
  });
});
