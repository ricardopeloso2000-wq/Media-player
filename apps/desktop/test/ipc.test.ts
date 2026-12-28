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
  computeStremioPlayerSignature,
  createDemoGames,
  createDemoPlaybackState,
  createStremioPlayerPreference,
  detectInitialInspectorTab,
  detectInitialWindowLabel,
  findNextStremioEpisode,
  matchStremioPlayerPath,
  pickBestStremioAddonStream,
  resolveEffectiveSubLang,
  type AvailableAudioTrackDto,
  type AvailableSubtitleDto,
  type DesktopBridgeSnapshot,
  type NextStremioEpisodeResult,
  type OpenSubtitlesCandidate,
  type ResumeEntryDto,
  type StremioAddonStream,
  type StremioAuthState,
  type StremioDesktopIntegrationStatus,
  type StremioEpisodeStreamsPartialDto,
  type StremioEpisodeStreamsResponse,
  type StremioPlayerFallback,
  type StremioSeriesContext,
  type StremioUserAddon,
  type TauriApiAdapter,
  type UserPreferencesDto,
} from '../src/lib/ipc.ts';
import {
  formatEpisodeTag,
  formatResumeProgress,
  formatResumeTitle,
  isResumeWatched,
} from '../src/lib/resume.ts';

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
    assert.equal(shouldKeepHudVisible({ ...base, hasPlayerFallbackToast: true }), true);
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
        introDbEnabled: true,
        chapterAutoSkipEnabled: false,
        autoSkipEnabled: true,
        autoSkipCategories: ['sponsor', 'op'],
        nextEpisodePromptEnabled: true,
        autoPlayNextEpisode: true,
      },
      bufferPreset: 'low_internet',
      preferredSubLang: 'pt-br',
      systemSubLang: 'en',
      autoRestoreLastMedia: false,
    };
    const hydratedSubtitles: AvailableSubtitleDto[] = [
      {
        id: 'sub-ptbr-1',
        url: 'https://subs.example.org/pt-br.vtt',
        lang: 'pt-br',
        label: 'Portuguese (Brazil)',
        source: 'stremio',
        isAuto: false,
        addonName: 'OpenSubtitles v3',
        loadedTrackId: null,
      },
    ];
    const desktopIntegration: StremioDesktopIntegrationStatus = {
      stremioInstalled: true,
      serverJsPaths: ['C:\\Users\\Test\\AppData\\Local\\Programs\\LNV\\Stremio-4\\server.js'],
      installed: false,
      m3uAssociated: false,
      needsStremioRestart: false,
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
            } else if (command === 'get_available_subtitles') {
              resolve(hydratedSubtitles as unknown as T);
            } else if (command === 'get_stremio_desktop_integration') {
              resolve(desktopIntegration as unknown as T);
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
    assert.deepEqual(bridge.getSnapshot().skipPrefs.autoSkipCategories, [
      'sponsor',
      'op',
      'intro',
      'recap',
      'outro',
      'ed',
      'credits',
    ]);
    assert.equal(bridge.getSnapshot().bufferPreset, 'balanced');

    const startPromise = bridge.start();
    // Yield a microtask tick so all parallel calls inside initTauri() have started
    await Promise.resolve();

    // All 20 listeners + initial state/prefs/settings/stremio/subtitle/audio/resume/v0.8 fetches must be dispatched in parallel before any resolve
    assert.equal(listenedEvents.length, 20);
    assert.ok(listenedEvents.includes('floatplay://prefs-changed'));
    assert.ok(listenedEvents.includes('floatplay://stremio-auth'));
    assert.ok(listenedEvents.includes('floatplay://stremio-addons'));
    assert.ok(listenedEvents.includes('floatplay://stremio-context'));
    assert.ok(listenedEvents.includes('floatplay://stremio-player-fallback'));
    assert.ok(listenedEvents.includes('floatplay://subtitles'));
    assert.ok(listenedEvents.includes('floatplay://audio-tracks'));
    assert.ok(listenedEvents.includes('floatplay://open-command-palette'));
    assert.ok(listenedEvents.includes('floatplay://stremio-episode-streams-partial'));
    assert.ok(listenedEvents.includes('floatplay://resumes-changed'));
    assert.ok(listenedEvents.includes('floatplay://queue-changed'));
    assert.ok(listenedEvents.includes('floatplay://profiles-changed'));
    assert.ok(listenedEvents.includes('floatplay://watch-together'));
    assert.equal(listenedEvents.includes('floatplay://sleep-timer'), false);
    assert.equal(listenedEvents.includes('floatplay://thumbnails'), false);
    assert.deepEqual(invokedCommands, [
      'get_playback_state',
      'get_user_preferences',
      'get_bookmarks',
      'get_keybinds',
      'get_platform_capabilities',
      'get_stremio_auth_state',
      'list_stremio_addons',
      'get_stremio_series_context',
      'get_stremio_player_fallback',
      'get_available_subtitles',
      'get_available_audio_tracks',
      'get_stremio_desktop_integration',
      'get_recent_resumes',
      'get_queue',
      'list_context_profiles',
      'get_watch_together_state',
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
    assert.equal(bridge.getSnapshot().preferredSubLang, 'pt-br');
    assert.equal(bridge.getSnapshot().systemSubLang, 'en');
    assert.equal(bridge.getSnapshot().availableSubtitles.length, 1);
    assert.deepEqual(bridge.getSnapshot().stremioDesktopIntegration, desktopIntegration);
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
      'list_stremio_addons',
      'get_stremio_series_context',
      'get_stremio_player_fallback',
      'get_available_subtitles',
      'get_available_audio_tracks',
      'get_stremio_desktop_integration',
      'get_recent_resumes',
      'get_queue',
      'list_context_profiles',
      'get_watch_together_state',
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

  it('lazily loads game processes when opening Overlay tab in Tauri mode', async () => {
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

    // Switching to 'transform' or 'sync' tab does not trigger game process scan
    bridge.setInspectorTab('transform');
    await Promise.resolve();
    assert.equal(invokedCommands.includes('list_game_processes'), false);

    bridge.setInspectorTab('sync');
    await Promise.resolve();
    assert.equal(invokedCommands.includes('list_game_processes'), false);

    // Switching to 'overlay' tab triggers lazy game process scan
    bridge.setInspectorTab('overlay');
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

  it('enforces strict Stremio sign-in gate, addon toggling, stream fetch/play, and Tauri IPC events', async () => {
    const demoBridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: true,
    });

    // Strict sign-in gate in demo mode: disconnected => no context, no addons, no fallback
    assert.equal(demoBridge.getSnapshot().stremioAuth.connected, false);
    assert.equal(demoBridge.getSnapshot().stremioContext, null);
    assert.deepEqual(demoBridge.getSnapshot().stremioAddons, []);
    assert.equal(demoBridge.getSnapshot().stremioPlayerFallback, null);
    await assert.rejects(
      () => demoBridge.fetchStremioEpisodeStreams('tt12590266', 1, 1),
      /Sign in to Stremio/i,
    );
    const blockedNext = await demoBridge.playNextStremioEpisode();
    assert.equal(blockedNext.switched, false);
    assert.equal(blockedNext.nextEpisode, null);

    // Sign in hydrates addons & series context immediately
    const loggedIn = await demoBridge.loginStremio('user@stremio.example', 'secret123');
    assert.equal(loggedIn.connected, true);
    assert.equal(loggedIn.email, 'user@stremio.example');
    assert.equal(loggedIn.syncProgressEnabled, true);
    assert.ok(demoBridge.getSnapshot().stremioContext !== null);
    assert.ok(demoBridge.getSnapshot().stremioAddons.length >= 3);

    const toggledOff = await demoBridge.setStremioSyncEnabled(false);
    assert.equal(toggledOff.syncProgressEnabled, false);

    // Disconnect clears addons, context, and fallback immediately
    const disconnected = await demoBridge.disconnectStremio();
    assert.equal(disconnected.connected, false);
    assert.equal(disconnected.email, null);
    assert.equal(demoBridge.getSnapshot().stremioContext, null);
    assert.deepEqual(demoBridge.getSnapshot().stremioAddons, []);
    assert.equal(demoBridge.getSnapshot().stremioPlayerFallback, null);

    // Auth key reconnect re-hydrates addons & context
    const keyConnected = await demoBridge.connectStremioAuthKey('demo-auth-key-xyz');
    assert.equal(keyConnected.connected, true);
    const ctx = demoBridge.getSnapshot().stremioContext;
    assert.ok(ctx !== null);
    assert.equal(ctx.activeEpisode, 1);

    // Addon listing & toggling filters fetched streams to enabled addons only
    const listedAddons = await demoBridge.listStremioAddons(true);
    assert.ok(listedAddons.some((a) => a.name === 'Torrentio' && a.supportsSeriesStreams));
    assert.ok(listedAddons.some((a) => a.name === 'MediaFusion' && a.supportsSeriesStreams));
    assert.ok(listedAddons.some((a) => a.name === 'Cinemeta' && !a.supportsSeriesStreams));

    await demoBridge.setStremioAddonEnabled('https://mediafusion.elfhosted.com', false);
    const torrentioOnly = await demoBridge.fetchStremioEpisodeStreams(ctx.imdbId, 1, 4);
    assert.equal(torrentioOnly.queriedAddons, 1);
    assert.ok(torrentioOnly.streams.length >= 1);
    assert.ok(torrentioOnly.streams.every((s) => s.addonName === 'Torrentio'));

    // Re-enable MediaFusion and confirm both stream addons are queried
    await demoBridge.setStremioAddonEnabled('https://mediafusion.elfhosted.com', true);
    const allStreamsResp = await demoBridge.fetchStremioEpisodeStreams(ctx.imdbId, 1, 4);
    assert.equal(allStreamsResp.queriedAddons, 2);
    assert.ok(allStreamsResp.streams.some((s) => s.addonName === 'MediaFusion'));
    assert.ok(allStreamsResp.streams.some((s) => s.addonName === 'Torrentio'));

    // Local Tier 1 episode switch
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

    // Tier 2 addon stream play locks activePlayer
    const httpStream = allStreamsResp.streams.find((s) => Boolean(s.url))!;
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
    assert.equal(
      demoBridge.getSnapshot().stremioContext?.activePlayer?.addonId,
      httpStream.addonId,
    );

    // Clear active player works in demo mode
    await demoBridge.clearStremioActivePlayer();
    assert.equal(demoBridge.getSnapshot().stremioContext?.activePlayer, null);

    demoBridge.dispose();

    // Tauri mode IPC wiring + all 4 Stremio events + new commands
    const eventHandlers = new Map<string, (ev: { payload: unknown }) => void>();
    const tauriCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const mockAuth: StremioAuthState = {
      connected: true,
      email: 'tauri@stremio.example',
      syncProgressEnabled: true,
      statusMessage: 'Connected',
    };
    const mockAddons: StremioUserAddon[] = [
      {
        id: 'https://torrentio.strem.fun',
        manifestId: 'com.stremio.torrentio.addon',
        name: 'Torrentio',
        transportUrl: 'https://torrentio.strem.fun/manifest.json',
        source: 'account',
        enabled: true,
        supportsSeriesStreams: true,
      },
    ];
    const mockContext: StremioSeriesContext = {
      imdbId: 'tt0944947',
      seriesTitle: 'Game of Thrones',
      activeInfoHash: 'hash123',
      activeFileIndex: 0,
      activeSeason: 1,
      activeEpisode: 1,
      seasons: [1],
      addonStreamsAvailable: true,
      activePlayer: null,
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
    const mockStreamsResponse: StremioEpisodeStreamsResponse = {
      imdbId: 'tt0944947',
      season: 1,
      episode: 2,
      queriedAddons: 1,
      errors: [],
      streams: [
        {
          addonId: 'https://torrentio.strem.fun',
          addonName: 'Torrentio',
          name: 'Torrentio 1080p',
          title: 'Game.of.Thrones.S01E02.1080p',
          infoHash: 'addonhash',
          fileIdx: 0,
          streamKey: 'torrentio|hash:addonhash:0',
        },
      ],
    };
    const mockFallback: StremioPlayerFallback = {
      imdbId: 'tt0944947',
      season: 1,
      episode: 2,
      episodeTitle: 'The Kingsroad',
      reasonKind: 'path_not_found',
      message: 'Locked player unavailable for S01E02.',
      failedAddonId: 'https://torrentio.strem.fun',
      failedAddonName: 'Torrentio',
      failedPlayerLabel: 'Torrentio 4K',
      sameAddonStreams: mockStreamsResponse.streams,
      otherAddonStreams: [],
      hasDisabledAddons: false,
    };

    const mockTauriApi: TauriApiAdapter = {
      invoke: async <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
        tauriCalls.push({ command, args });
        if (command === 'get_playback_state') {
          return createInitialPlaybackState() as unknown as T;
        }
        if (command === 'get_stremio_auth_state') {
          return { connected: false, syncProgressEnabled: true } as unknown as T;
        }
        if (command === 'list_stremio_addons') {
          return mockAddons as unknown as T;
        }
        if (command === 'set_stremio_addon_enabled') {
          return mockAddons.map((a) =>
            a.id === args?.addonId ? { ...a, enabled: Boolean(args?.enabled) } : a,
          ) as unknown as T;
        }
        if (command === 'get_stremio_series_context') {
          return null as unknown as T;
        }
        if (command === 'get_stremio_player_fallback') {
          return null as unknown as T;
        }
        if (command === 'clear_stremio_active_player') {
          return { ...mockContext, activePlayer: null } as unknown as T;
        }
        if (command === 'login_stremio') {
          return mockAuth as unknown as T;
        }
        if (command === 'fetch_stremio_episode_streams') {
          return mockStreamsResponse as unknown as T;
        }
        if (command === 'play_next_stremio_episode') {
          const res: NextStremioEpisodeResult = {
            switched: false,
            nextEpisode: mockContext.episodes[1]!,
            fallback: mockFallback,
            message: mockFallback.message,
          };
          return res as unknown as T;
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

    eventHandlers.get('floatplay://stremio-auth')?.({ payload: mockAuth });
    eventHandlers.get('floatplay://stremio-addons')?.({ payload: mockAddons });
    eventHandlers.get('floatplay://stremio-context')?.({ payload: mockContext });
    assert.equal(tauriBridge.getSnapshot().stremioAuth.connected, true);
    assert.equal(tauriBridge.getSnapshot().stremioAddons.length, 1);
    assert.equal(tauriBridge.getSnapshot().stremioContext?.imdbId, 'tt0944947');

    const toggledAddons = await tauriBridge.setStremioAddonEnabled(
      'https://torrentio.strem.fun',
      false,
    );
    assert.equal(toggledAddons[0]?.enabled, false);

    const fetchedStreamsResp = await tauriBridge.fetchStremioEpisodeStreams('tt0944947', 1, 2);
    assert.equal(fetchedStreamsResp.streams.length, 1);
    assert.equal(fetchedStreamsResp.streams[0]?.addonName, 'Torrentio');

    await tauriBridge.playStremioAddonStream(
      fetchedStreamsResp.streams[0]!,
      'tt0944947',
      1,
      2,
      'Game of Thrones · S01E02 — The Kingsroad',
    );
    assert.equal(tauriBridge.getSnapshot().state.media?.episode, 2);

    const nextResult = await tauriBridge.playNextStremioEpisode();
    assert.equal(nextResult.switched, false);
    assert.equal(tauriBridge.getSnapshot().stremioPlayerFallback?.reasonKind, 'path_not_found');

    await tauriBridge.dismissStremioPlayerFallback();
    assert.equal(tauriBridge.getSnapshot().stremioPlayerFallback, null);

    eventHandlers.get('floatplay://stremio-player-fallback')?.({ payload: mockFallback });
    assert.equal(tauriBridge.getSnapshot().stremioPlayerFallback?.failedAddonName, 'Torrentio');

    await tauriBridge.clearStremioActivePlayer();
    assert.equal(tauriBridge.getSnapshot().stremioContext?.activePlayer, null);

    // Signing out via floatplay://stremio-auth clears context & fallback
    eventHandlers.get('floatplay://stremio-auth')?.({
      payload: { connected: false, email: null, syncProgressEnabled: true },
    });
    assert.equal(tauriBridge.getSnapshot().stremioContext, null);
    assert.equal(tauriBridge.getSnapshot().stremioPlayerFallback, null);

    assert.ok(tauriCalls.some((c) => c.command === 'list_stremio_addons'));
    assert.ok(tauriCalls.some((c) => c.command === 'set_stremio_addon_enabled'));
    assert.ok(tauriCalls.some((c) => c.command === 'fetch_stremio_episode_streams'));
    assert.ok(tauriCalls.some((c) => c.command === 'play_stremio_addon_stream'));
    assert.ok(tauriCalls.some((c) => c.command === 'play_next_stremio_episode'));
    assert.ok(tauriCalls.some((c) => c.command === 'dismiss_stremio_player_fallback'));
    assert.ok(tauriCalls.some((c) => c.command === 'clear_stremio_active_player'));

    tauriBridge.dispose();
  });

  it('orders next episodes strictly by (season, episode), matches locked player paths, and surfaces fallback suggestions', async () => {
    // 1. Strict ordering & activeSeason/activeEpisode precedence over stale isCurrent flags
    const ctx: StremioSeriesContext = {
      imdbId: 'tt0944947',
      seriesTitle: 'Game of Thrones',
      activeInfoHash: 'hash-s1',
      activeFileIndex: 1,
      activeSeason: 1,
      activeEpisode: 2,
      activeBingeGroup: 'torrentio|1080p-group',
      seasons: [0, 1, 2],
      addonStreamsAvailable: true,
      episodes: [
        // Out of order + Season 0 special + stale isCurrent on S01E01
        {
          id: 'tt0944947:2:1',
          season: 2,
          episode: 1,
          title: 'The North Remembers',
          localFileIndex: null,
          isCurrent: false,
          watched: false,
        },
        {
          id: 'tt0944947:0:1',
          season: 0,
          episode: 1,
          title: 'Special Making Of',
          localFileIndex: null,
          isCurrent: false,
          watched: false,
        },
        {
          id: 'tt0944947:1:1',
          season: 1,
          episode: 1,
          title: 'Winter Is Coming',
          localFileIndex: 0,
          isCurrent: true, // stale collision from fileIdx: 0!
          watched: true,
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

    // Must prioritize (activeSeason=1, activeEpisode=2) over stale isCurrent on S01E01 -> returns S02E01!
    const nextEp = findNextStremioEpisode(ctx);
    assert.equal(nextEp?.id, 'tt0944947:2:1');

    // Falls back to isCurrent only when activeSeason/activeEpisode are null
    const fallbackCurrent = findNextStremioEpisode({
      ...ctx,
      activeSeason: null,
      activeEpisode: null,
    });
    assert.equal(fallbackCurrent?.id, 'tt0944947:1:2');

    // Includes Season 0 only when activeSeason === 0
    const fromSpecial = findNextStremioEpisode({
      ...ctx,
      activeSeason: 0,
      activeEpisode: 1,
    });
    assert.equal(fromSpecial?.id, 'tt0944947:1:1');

    const finale = findNextStremioEpisode({
      ...ctx,
      activeSeason: 2,
      activeEpisode: 1,
    });
    assert.equal(finale, null);

    // Movies never produce a next episode
    const movieNext = findNextStremioEpisode({
      ...ctx,
      mediaType: 'movie',
      activeSeason: null,
      activeEpisode: null,
    });
    assert.equal(movieNext, null);

    // 2. Player signature & strict same-addon path matching
    assert.equal(
      computeStremioPlayerSignature('Torrentio 1080p S01E02', null),
      computeStremioPlayerSignature('Torrentio 1080p S01E03', null),
    );
    assert.equal(
      computeStremioPlayerSignature(null, 'Anime 1x04 1080p\nExtra info'),
      computeStremioPlayerSignature(null, 'Anime Ep 05 1080p\nOther info'),
    );

    const lockedStream: StremioAddonStream = {
      addonId: 'https://torrentio.strem.fun',
      addonName: 'Torrentio',
      name: 'Torrentio 1080p',
      title: 'Show.S01E01.1080p.WEB-DL-NTb.mkv',
      infoHash: 'packhash',
      fileIdx: 0,
      bingeGroup: 'torrentio|1080p-group',
      streamKey: 'k-locked',
    };
    const pref = createStremioPlayerPreference(lockedStream);

    // Never crosses to a different addon even if bingeGroup matches
    const crossAddonOnly = matchStremioPlayerPath(
      [
        {
          addonId: 'https://other.addon',
          addonName: 'Other',
          name: 'Other 1080p',
          url: 'https://other.example/1.mp4',
          bingeGroup: 'torrentio|1080p-group',
          streamKey: 'k-other',
        },
      ],
      pref,
    );
    assert.equal(crossAddonOnly, null);

    // Matches same addon by bingeGroup and respects failedKeys exclusion
    const candidateBinge: StremioAddonStream = {
      addonId: 'https://torrentio.strem.fun',
      addonName: 'Torrentio',
      name: 'Torrentio 1080p',
      title: 'Show.S01E02.1080p.WEB-DL-NTb.mkv',
      infoHash: 'newhash',
      fileIdx: 0,
      bingeGroup: 'torrentio|1080p-group',
      streamKey: 'k-ep2-binge',
    };
    assert.equal(
      matchStremioPlayerPath([candidateBinge], pref)?.streamKey,
      'k-ep2-binge',
    );
    assert.equal(
      matchStremioPlayerPath([candidateBinge], pref, null, ['k-ep2-binge']),
      null,
    );

    // Matches same addon by playerSignature when bingeGroup is omitted
    const sigOnlyPref = createStremioPlayerPreference({
      addonId: 'https://torrentio.strem.fun',
      addonName: 'Torrentio',
      name: 'Torrentio RD+ 1080p S01E01',
      title: 'Show.S01E01.1080p.WEB-DL-NTb.mkv',
      url: 'https://rd.example/ep1.mkv',
      streamKey: 'k-sig-1',
    });
    const sigCandidate: StremioAddonStream = {
      addonId: 'https://torrentio.strem.fun',
      addonName: 'Torrentio',
      name: 'Torrentio RD+ 1080p S01E02',
      title: 'Show.S01E02.1080p.WEB-DL-NTb.mkv',
      url: 'https://rd.example/ep2.mkv',
      streamKey: 'k-sig-2',
    };
    assert.equal(
      matchStremioPlayerPath([sigCandidate], sigOnlyPref)?.streamKey,
      'k-sig-2',
    );

    // Matches same addon by infoHash (season pack) when bingeGroup & signature differ
    const hashCandidate: StremioAddonStream = {
      addonId: 'https://torrentio.strem.fun',
      addonName: 'Torrentio',
      name: 'Pack Stream',
      infoHash: 'PACKHASH',
      fileIdx: 1,
      streamKey: 'k-pack-ep2',
    };
    assert.equal(
      matchStremioPlayerPath([hashCandidate], pref, 'packhash')?.streamKey,
      'k-pack-ep2',
    );

    // Matches same addon by unambiguous (resolution, releaseGroup, preferDirectHttp)
    const profileCandidate: StremioAddonStream = {
      addonId: 'https://torrentio.strem.fun',
      addonName: 'Torrentio',
      name: 'Different Label',
      title: 'Show.S01E02.1080p.WEB-DL-NTb.mkv',
      infoHash: 'otherhash',
      fileIdx: 0,
      streamKey: 'k-profile-ep2',
    };
    assert.equal(
      matchStremioPlayerPath([profileCandidate], pref)?.streamKey,
      'k-profile-ep2',
    );

    const picked = pickBestStremioAddonStream(
      [
        {
          addonId: 'https://other.addon',
          addonName: 'Other',
          url: 'https://other.example/1.mp4',
          bingeGroup: 'other',
          streamKey: 'k-1',
        },
        {
          addonId: 'https://torrentio.strem.fun',
          addonName: 'Torrentio',
          infoHash: 'abc',
          bingeGroup: 'torrentio|1080p-group',
          streamKey: 'k-2',
        },
      ],
      ctx.activeBingeGroup,
    );
    assert.equal(picked?.addonName, 'Torrentio');

    // 3. Demo-mode playNextStremioEpisode parity: local -> auto-pick & lock -> reuse -> fallback
    const demoBridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: true,
    });
    await demoBridge.loginStremio('binge@stremio.example', 'secret');

    // E01 -> E02 (local instant)
    const step2 = await demoBridge.playNextStremioEpisode();
    assert.equal(step2.switched, true);
    assert.equal(step2.nextEpisode?.episode, 2);
    assert.equal(demoBridge.getSnapshot().state.media?.episode, 2);
    assert.equal(demoBridge.getSnapshot().stremioContext?.activePlayer, null);

    // E02 -> E03 (local instant)
    const step3 = await demoBridge.playNextStremioEpisode();
    assert.equal(step3.switched, true);
    assert.equal(step3.nextEpisode?.episode, 3);

    // E03 -> E04 (non-local first switch: auto-picks best direct HTTP & locks activePlayer)
    const step4 = await demoBridge.playNextStremioEpisode();
    assert.equal(step4.switched, true);
    assert.equal(step4.nextEpisode?.episode, 4);
    assert.equal(
      demoBridge.getSnapshot().stremioContext?.activePlayer?.addonName,
      'MediaFusion',
    );
    assert.equal(
      demoBridge.getSnapshot().stremioContext?.activePlayer?.streamName,
      'MediaFusion Direct',
    );

    // E04 -> E05 (reuses locked MediaFusion Direct path seamlessly)
    const step5 = await demoBridge.playNextStremioEpisode();
    assert.equal(step5.switched, true);
    assert.equal(step5.nextEpisode?.episode, 5);
    assert.equal(
      demoBridge.getSnapshot().stremioContext?.activePlayer?.streamName,
      'MediaFusion Direct',
    );

    // Switch back to E04 using MediaFusion 4K HDR (not available on E05) -> Next triggers path_not_found fallback
    const ep4Streams = await demoBridge.fetchStremioEpisodeStreams('tt12590266', 1, 4);
    const mf4k = ep4Streams.streams.find((s) => s.name === 'MediaFusion 4K HDR')!;
    assert.ok(mf4k);
    await demoBridge.playStremioAddonStream(
      mf4k,
      'tt12590266',
      1,
      4,
      'Cyberpunk: Edgerunners · S01E04 — Lucky You',
    );
    const missingPathRes = await demoBridge.playNextStremioEpisode();
    assert.equal(missingPathRes.switched, false);
    assert.equal(missingPathRes.fallback?.reasonKind, 'path_not_found');
    assert.equal(missingPathRes.fallback?.failedAddonName, 'MediaFusion');
    assert.ok((missingPathRes.fallback?.sameAddonStreams.length ?? 0) >= 1);
    assert.ok((missingPathRes.fallback?.otherAddonStreams.length ?? 0) >= 1);
    assert.equal(
      demoBridge.getSnapshot().stremioPlayerFallback?.reasonKind,
      'path_not_found',
    );

    // Disable locked addon -> Next triggers addon_disabled fallback with otherAddonStreams
    await demoBridge.setStremioAddonEnabled('https://mediafusion.elfhosted.com', false);
    const disabledRes = await demoBridge.playNextStremioEpisode();
    assert.equal(disabledRes.switched, false);
    assert.equal(disabledRes.fallback?.reasonKind, 'addon_disabled');
    assert.equal(disabledRes.fallback?.hasDisabledAddons, true);
    assert.equal(disabledRes.fallback?.sameAddonStreams.length, 0);
    assert.ok((disabledRes.fallback?.otherAddonStreams.length ?? 0) >= 1);

    // Custom addon add/remove syncs with both stremioAuth.customAddons and stremioAddons
    await demoBridge.addStremioAddon('https://comet.elfhosted.com/manifest.json');
    assert.deepEqual(demoBridge.getSnapshot().stremioAuth.customAddons, [
      'https://comet.elfhosted.com/manifest.json',
    ]);
    assert.ok(
      demoBridge
        .getSnapshot()
        .stremioAddons.some((a) => a.source === 'custom' && a.name === 'comet.elfhosted.com'),
    );
    await demoBridge.removeStremioAddon('https://comet.elfhosted.com/manifest.json');
    assert.deepEqual(demoBridge.getSnapshot().stremioAuth.customAddons, []);
    assert.equal(
      demoBridge.getSnapshot().stremioAddons.some((a) => a.name === 'comet.elfhosted.com'),
      false,
    );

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
    assert.deepEqual(bridge.getSnapshot().skipPrefs.autoSkipCategories, [
      'sponsor',
      'op',
      'intro',
      'recap',
      'outro',
      'ed',
      'credits',
    ]);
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
    await bridge.setSkipPreferences({
      autoSkipEnabled: true,
      introDbEnabled: false,
      nextEpisodePromptEnabled: false,
      autoPlayNextEpisode: false,
    });

    assert.equal(bridge.getSnapshot().holdBoostMultiplier, 3.5);
    assert.equal(bridge.getSnapshot().bufferPreset, 'fast_start');
    assert.equal(bridge.getSnapshot().skipPrefs.autoSkipEnabled, true);
    assert.equal(bridge.getSnapshot().skipPrefs.introDbEnabled, false);
    assert.equal(bridge.getSnapshot().skipPrefs.nextEpisodePromptEnabled, false);
    assert.equal(bridge.getSnapshot().skipPrefs.autoPlayNextEpisode, false);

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
          introDbEnabled: true,
          chapterAutoSkipEnabled: false,
          autoSkipEnabled: false,
          autoSkipCategories: ['op'],
          nextEpisodePromptEnabled: true,
          autoPlayNextEpisode: true,
        },
        bufferPreset: 'low_internet',
        preferredSubLang: 'es',
        systemSubLang: 'en',
        autoRestoreLastMedia: false,
      } satisfies UserPreferencesDto,
    });
    assert.equal(bridge.getSnapshot().alwaysOnTop, false);
    assert.equal(bridge.getSnapshot().holdBoostMultiplier, 2.0);
    assert.equal(bridge.getSnapshot().skipPrefs.autoSkipEnabled, false);
    assert.equal(bridge.getSnapshot().skipPrefs.sponsorBlockEnabled, false);
    assert.equal(bridge.getSnapshot().skipPrefs.introDbEnabled, true);
    assert.equal(bridge.getSnapshot().skipPrefs.nextEpisodePromptEnabled, true);
    assert.equal(bridge.getSnapshot().skipPrefs.autoPlayNextEpisode, true);
    assert.equal(bridge.getSnapshot().bufferPreset, 'low_internet');
    assert.equal(bridge.getSnapshot().preferredSubLang, 'es');

    bridge.dispose();
  });

  it('initializes inspectorTab from URL query parameter ?window=inspector&tab=episodes', () => {
    const g = globalThis as { window?: unknown };
    const hadWindow = Object.prototype.hasOwnProperty.call(g, 'window');
    const prevWindow = g.window;

    try {
      g.window = {
        location: {
          search: '?window=inspector&tab=episodes',
          hash: '',
        },
      };
      assert.equal(detectInitialWindowLabel(), 'inspector');
      assert.equal(detectInitialInspectorTab(), 'episodes');

      const bridge = new FloatPlayDesktopBridge({
        enableWebSocket: false,
        enableBroadcastSync: false,
        seedDemoMedia: false,
      });
      assert.equal(bridge.getSnapshot().inspectorTab, 'episodes');
      bridge.dispose();

      // Accepts 'players' query tab
      g.window = {
        location: {
          search: '?window=inspector&tab=players',
          hash: '',
        },
      };
      assert.equal(detectInitialInspectorTab(), 'players');

      // Accepts 'tracks' and 'overlay' query tabs
      g.window = {
        location: {
          search: '?window=inspector&tab=tracks',
          hash: '',
        },
      };
      assert.equal(detectInitialInspectorTab(), 'tracks');

      g.window = {
        location: {
          search: '?window=inspector&tab=overlay',
          hash: '',
        },
      };
      assert.equal(detectInitialInspectorTab(), 'overlay');

      // Invalid or missing tab falls back to 'speed'
      g.window = {
        location: {
          search: '?window=inspector&tab=unknown',
          hash: '',
        },
      };
      assert.equal(detectInitialInspectorTab(), 'speed');
    } finally {
      if (hadWindow) {
        g.window = prevWindow;
      } else {
        delete g.window;
      }
    }
  });

  it('validates bufferingReason on PlaybackState', () => {
    const initial = createInitialPlaybackState();
    assert.equal(
      isPlaybackState({
        ...initial,
        buffering: true,
        bufferingReason: 'Seeking…',
      }),
      true,
    );
    assert.equal(
      isPlaybackState({
        ...initial,
        bufferingReason: 42,
      }),
      false,
    );
  });

  it('supports setPreferredSubLang, loadAvailableSubtitle, openCommandPalette, and searchOpenSubtitles lang parameter', async () => {
    const tauriCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const eventHandlers = new Map<string, (ev: { payload: unknown }) => void>();

    const mockSubtitles: AvailableSubtitleDto[] = [
      {
        id: 'sub-pt-br',
        url: 'https://subs.example.org/pt-br.vtt',
        lang: 'pt-br',
        label: 'Portuguese (Brazil)',
        source: 'stremio',
        isAuto: false,
        addonName: 'OpenSubtitles v3',
        loadedTrackId: null,
      },
      {
        id: 'sub-ja-auto',
        url: 'https://subs.example.org/ja-auto.vtt',
        lang: 'ja',
        label: 'Japanese (Auto)',
        source: 'ytdlp',
        isAuto: true,
        loadedTrackId: null,
      },
    ];

    const mockTauriApi: TauriApiAdapter = {
      invoke: async <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
        tauriCalls.push({ command, args });
        if (command === 'get_playback_state') {
          return {
            ...createInitialPlaybackState(),
            idle: false,
            media: { url: 'https://example.com/movie.mkv', title: 'Movie', imdbId: 'tt1234567' },
          } as unknown as T;
        }
        if (command === 'get_user_preferences') {
          return {
            alwaysOnTop: true,
            holdBoostMultiplier: 2.5,
            skipPrefs: {
              sponsorBlockEnabled: true,
              aniSkipEnabled: true,
              introDbEnabled: true,
              chapterAutoSkipEnabled: false,
              autoSkipEnabled: false,
              autoSkipCategories: ['sponsor', 'op', 'intro'],
              nextEpisodePromptEnabled: true,
              autoPlayNextEpisode: true,
            },
            bufferPreset: 'balanced',
            preferredSubLang: 'system',
            systemSubLang: 'fr',
            autoRestoreLastMedia: false,
          } satisfies UserPreferencesDto as unknown as T;
        }
        if (command === 'set_preferred_sub_lang') {
          return {
            alwaysOnTop: true,
            holdBoostMultiplier: 2.5,
            skipPrefs: {
              sponsorBlockEnabled: true,
              aniSkipEnabled: true,
              introDbEnabled: true,
              chapterAutoSkipEnabled: false,
              autoSkipEnabled: false,
              autoSkipCategories: ['sponsor', 'op', 'intro'],
              nextEpisodePromptEnabled: true,
              autoPlayNextEpisode: true,
            },
            bufferPreset: 'balanced',
            preferredSubLang: String(args?.lang ?? 'system'),
            systemSubLang: 'fr',
            autoRestoreLastMedia: false,
          } satisfies UserPreferencesDto as unknown as T;
        }
        if (command === 'load_available_subtitle') {
          return {
            ...createInitialPlaybackState(),
            idle: false,
            tracks: [
              {
                id: 9,
                type: 'sub',
                title: 'Portuguese (Brazil)',
                lang: 'pt-br',
                external: true,
                selected: true,
              },
            ],
          } as unknown as T;
        }
        if (command === 'search_opensubtitles') {
          const usedLang = String(args?.lang ?? 'en');
          const candidates: OpenSubtitlesCandidate[] = [
            {
              id: `os-${usedLang}`,
              title: `Movie (${usedLang})`,
              lang: usedLang,
              label: `${usedLang.toUpperCase()} Subtitle`,
              url: `https://opensubtitles.example.org/${usedLang}.srt`,
              downloads: 420,
              hashMatched: false,
            },
          ];
          return candidates as unknown as T;
        }
        if (command === 'install_stremio_desktop_integration') {
          return {
            stremioInstalled: true,
            serverJsPaths: ['C:\\Stremio\\server.js'],
            installed: true,
            m3uAssociated: true,
            needsStremioRestart: true,
            message: 'Installed',
          } satisfies StremioDesktopIntegrationStatus as unknown as T;
        }
        if (command === 'uninstall_stremio_desktop_integration') {
          return {
            stremioInstalled: true,
            serverJsPaths: ['C:\\Stremio\\server.js'],
            installed: false,
            m3uAssociated: false,
            needsStremioRestart: true,
            message: 'Removed',
          } satisfies StremioDesktopIntegrationStatus as unknown as T;
        }
        if (command === 'fetch_stremio_episode_streams') {
          return {
            imdbId: String(args?.imdbId ?? 'tt1234567'),
            season: Number(args?.season ?? 1),
            episode: Number(args?.episode ?? 1),
            streams: [],
            queriedAddons: 0,
            errors: [],
          } satisfies StremioEpisodeStreamsResponse as unknown as T;
        }
        return undefined as unknown as T;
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
    await bridge.start();

    assert.equal(resolveEffectiveSubLang('system', 'fr'), 'fr');
    assert.equal(resolveEffectiveSubLang('pt-br', 'fr'), 'pt-br');
    assert.equal(resolveEffectiveSubLang('off', 'fr'), 'fr');
    assert.equal(resolveEffectiveSubLang('pt-br', 'fr', 'ja'), 'ja');

    // searchOpenSubtitles defaults to systemSubLang ('fr') instead of hardcoded 'eng'
    const defaultLangResults = await bridge.searchOpenSubtitles('Movie');
    assert.equal(defaultLangResults[0]?.lang, 'fr');
    assert.ok(
      tauriCalls.some(
        (c) => c.command === 'search_opensubtitles' && c.args?.lang === 'fr',
      ),
    );

    // setPreferredSubLang updates preference and searchOpenSubtitles honors it
    const updatedPrefs = await bridge.setPreferredSubLang('pt-br');
    assert.equal(updatedPrefs.preferredSubLang, 'pt-br');
    assert.equal(bridge.getSnapshot().preferredSubLang, 'pt-br');
    assert.ok(
      tauriCalls.some(
        (c) => c.command === 'set_preferred_sub_lang' && c.args?.lang === 'pt-br',
      ),
    );

    const prefLangResults = await bridge.searchOpenSubtitles('Movie');
    assert.equal(prefLangResults[0]?.lang, 'pt-br');

    // Explicit lang parameter overrides preferredSubLang
    const explicitLangResults = await bridge.searchOpenSubtitles('Movie', 'ja');
    assert.equal(explicitLangResults[0]?.lang, 'ja');
    assert.ok(
      tauriCalls.some(
        (c) => c.command === 'search_opensubtitles' && c.args?.lang === 'ja',
      ),
    );

    // floatplay://subtitles populates availableSubtitles and loadAvailableSubtitle loads by subId
    eventHandlers.get('floatplay://subtitles')?.({ payload: mockSubtitles });
    assert.equal(bridge.getSnapshot().availableSubtitles.length, 2);

    const loadedState = await bridge.loadAvailableSubtitle('sub-pt-br');
    assert.ok(loadedState.tracks.some((t) => t.id === 9 && t.selected));
    assert.ok(
      tauriCalls.some(
        (c) => c.command === 'load_available_subtitle' && c.args?.subId === 'sub-pt-br',
      ),
    );

    // openCommandPalette invokes IPC and onOpenCommandPalette fires on Tauri event
    let paletteCalls = 0;
    const unsubPalette = bridge.onOpenCommandPalette(() => {
      paletteCalls += 1;
    });
    await bridge.openCommandPalette();
    assert.ok(tauriCalls.some((c) => c.command === 'open_command_palette'));
    assert.equal(paletteCalls, 0);
    eventHandlers.get('floatplay://open-command-palette')?.({ payload: undefined });
    assert.equal(paletteCalls, 1);
    unsubPalette();

    // Progressive episode stream partial listener + forceRefresh argument
    const partials: StremioEpisodeStreamsPartialDto[] = [];
    const unsubPartial = bridge.onStremioEpisodeStreamsPartial((p) => {
      partials.push(p);
    });
    eventHandlers.get('floatplay://stremio-episode-streams-partial')?.({
      payload: {
        imdbId: 'tt1234567',
        season: 1,
        episode: 2,
        streams: [],
        queriedAddons: 1,
        totalAddons: 2,
        done: false,
        errors: [],
      } satisfies StremioEpisodeStreamsPartialDto,
    });
    assert.equal(partials.length, 1);
    assert.equal(partials[0]?.queriedAddons, 1);
    assert.equal(partials[0]?.done, false);
    unsubPartial();

    await bridge.fetchStremioEpisodeStreams('tt1234567', 1, 2, undefined, true);
    assert.ok(
      tauriCalls.some(
        (c) =>
          c.command === 'fetch_stremio_episode_streams' &&
          c.args?.forceRefresh === true,
      ),
    );

    // Movie mediaType forwarding for fetchStremioEpisodeStreams & playStremioAddonStream
    await bridge.fetchStremioEpisodeStreams('tt15239678', 0, 0, undefined, true, 'movie');
    assert.ok(
      tauriCalls.some(
        (c) =>
          c.command === 'fetch_stremio_episode_streams' &&
          c.args?.imdbId === 'tt15239678' &&
          c.args?.mediaType === 'movie',
      ),
    );

    const movieCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const movieListeners = new Map<string, (ev: { payload: unknown }) => void>();
    const movieBridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
      tauriApi: {
        invoke: async <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
          movieCalls.push({ command, args });
          if (command === 'play_stremio_addon_stream') {
            return {
              ...createInitialPlaybackState(),
              idle: false,
              media: {
                url: 'https://cdn.example.com/dune2.mkv',
                title: 'Dune: Part Two',
                imdbId: 'tt15239678',
              },
            } as unknown as T;
          }
          return undefined as unknown as T;
        },
        listen: async <T>(event: string, handler: (ev: { payload: T }) => void) => {
          movieListeners.set(event, handler as (ev: { payload: unknown }) => void);
          return () => undefined;
        },
      },
    });
    await movieBridge.start();
    movieListeners.get('floatplay://stremio-context')?.({
      payload: {
        imdbId: 'tt15239678',
        seriesTitle: 'Dune: Part Two',
        mediaType: 'movie',
        seasons: [],
        episodes: [],
        addonStreamsAvailable: true,
      },
    });
    await movieBridge.playStremioAddonStream(
      {
        addonId: 'https://movie-addon.example.com',
        addonName: 'MovieAddon',
        name: 'MovieAddon 4K',
        url: 'https://cdn.example.com/dune2.mkv',
        streamKey: 'movie-4k',
        sources: [],
      },
      'tt15239678',
      0,
      0,
      'Dune: Part Two',
      'movie',
    );
    assert.ok(
      movieCalls.some(
        (c) =>
          c.command === 'play_stremio_addon_stream' &&
          c.args?.imdbId === 'tt15239678' &&
          c.args?.mediaType === 'movie',
      ),
    );
    assert.equal(movieBridge.getSnapshot().stremioContext?.mediaType, 'movie');
    assert.equal(movieBridge.getSnapshot().stremioContext?.activeSeason, null);
    assert.equal(movieBridge.getSnapshot().stremioContext?.activeEpisode, null);
    movieBridge.dispose();

    // Stremio Desktop integration install & uninstall
    const installedStatus = await bridge.installStremioDesktopIntegration();
    assert.equal(installedStatus.installed, true);
    assert.equal(bridge.getSnapshot().stremioDesktopIntegration?.installed, true);
    const removedStatus = await bridge.uninstallStremioDesktopIntegration();
    assert.equal(removedStatus.installed, false);
    assert.equal(bridge.getSnapshot().stremioDesktopIntegration?.installed, false);

    bridge.dispose();

    // Demo mode checks for openCommandPalette, setPreferredSubLang, loadAvailableSubtitle, searchOpenSubtitles
    const demoBridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: true,
    });
    let demoPaletteCount = 0;
    demoBridge.onOpenCommandPalette(() => {
      demoPaletteCount += 1;
    });
    await demoBridge.openCommandPalette();
    assert.equal(demoPaletteCount, 1);

    await demoBridge.setPreferredSubLang('es');
    const demoSubResults = await demoBridge.searchOpenSubtitles('Edgerunners');
    assert.equal(demoSubResults[0]?.lang, 'es');

    await demoBridge.loadAvailableSubtitle('demo-sub-ptbr-1');
    assert.ok(
      demoBridge
        .getSnapshot()
        .state.tracks.some((t) => t.type === 'sub' && t.lang === 'pt-br' && t.selected),
    );

    await demoBridge.setPreferredSubLang('off');
    assert.equal(
      demoBridge.getSnapshot().state.tracks.some((t) => t.type === 'sub' && t.selected),
      false,
    );

    demoBridge.dispose();
  });

  it('auto-expires undoSkipToast in Tauri mode via expiresAtMs without clearing replacement toasts', async () => {
    const tauriCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const eventHandlers = new Map<string, (ev: { payload: unknown }) => void>();

    const mockTauriApi: TauriApiAdapter = {
      invoke: <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
        tauriCalls.push({ command, args });
        if (command === 'get_playback_state') {
          return Promise.resolve({
            ...createInitialPlaybackState(),
            idle: false,
            durationSec: 1300,
          } as unknown as T);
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
    await bridge.start();

    const seg1 = {
      id: 'seg-intro-1',
      startSec: 10,
      endSec: 85,
      category: 'intro' as const,
      source: 'introdb' as const,
    };
    const seg2 = {
      id: 'seg-outro-2',
      startSec: 1200,
      endSec: 1280,
      category: 'outro' as const,
      source: 'introdb' as const,
    };

    // 1. Live Tauri floatplay://skip-toast auto-clears after expiresAtMs
    eventHandlers.get('floatplay://skip-toast')?.({
      payload: {
        segment: seg1,
        fromSec: 12,
        toSec: 85,
        expiresAtMs: Date.now() + 30,
      },
    });
    assert.equal(bridge.getSnapshot().undoSkipToast?.segment.id, 'seg-intro-1');
    await new Promise((r) => setTimeout(r, 80));
    assert.equal(bridge.getSnapshot().undoSkipToast, null);

    // 2. Expiring toast #1 timer must not wipe out replacement toast #2
    eventHandlers.get('floatplay://skip-toast')?.({
      payload: {
        segment: seg1,
        fromSec: 12,
        toSec: 85,
        expiresAtMs: Date.now() + 25,
      },
    });
    eventHandlers.get('floatplay://skip-toast')?.({
      payload: {
        segment: seg2,
        fromSec: 1201,
        toSec: 1280,
        expiresAtMs: Date.now() + 120,
      },
    });
    await new Promise((r) => setTimeout(r, 55));
    assert.equal(bridge.getSnapshot().undoSkipToast?.segment.id, 'seg-outro-2');
    await new Promise((r) => setTimeout(r, 110));
    assert.equal(bridge.getSnapshot().undoSkipToast, null);

    // 3. Manual triggerSkipSegment invokes skip_segment in Tauri mode and populates toast
    await bridge.triggerSkipSegment(seg1);
    assert.ok(
      tauriCalls.some((c) => c.command === 'skip_segment' && c.args?.segmentId === 'seg-intro-1'),
    );
    assert.equal(bridge.getSnapshot().undoSkipToast?.segment.id, 'seg-intro-1');

    bridge.dispose();
  });

  it('hydrates fast Tauri context immediately before slow addons and never clobbers live events during initTauri', async () => {
    const eventHandlers = new Map<string, (ev: { payload: unknown }) => void>();
    const pendingInvokes = new Map<string, (value: unknown) => void>();

    const mockTauriApi: TauriApiAdapter = {
      invoke: <T>(command: string): Promise<T> =>
        new Promise<T>((resolve) => {
          pendingInvokes.set(command, (v) => resolve(v as T));
        }),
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

    const startPromise = bridge.start();
    await Promise.resolve();
    await Promise.resolve();

    // Live events arrive before initial invokes resolve
    const liveSegment = {
      id: 'live-intro',
      startSec: 15,
      endSec: 95,
      category: 'intro' as const,
      source: 'introdb' as const,
    };
    eventHandlers.get('floatplay://stremio-auth')?.({
      payload: {
        connected: true,
        email: 'user@example.com',
        syncProgressEnabled: true,
        customAddons: [],
      },
    });
    eventHandlers.get('floatplay://stremio-context')?.({
      payload: {
        imdbId: 'tt0944947',
        seriesTitle: 'Game of Thrones',
        activeSeason: 1,
        activeEpisode: 2,
        seasons: [1],
        episodes: [],
        addonStreamsAvailable: false,
      },
    });
    eventHandlers.get('floatplay://state')?.({
      payload: {
        ...createInitialPlaybackState(),
        idle: false,
        loading: false,
        durationSec: 1400,
        timePosSec: 20,
        skipSegments: [liveSegment],
      },
    });
    eventHandlers.get('floatplay://time-pos')?.({
      payload: { timePosSec: 95, durationSec: 1400, bufferedSec: 180 },
    });

    // Stale initial invokes resolve afterwards (while list_stremio_addons is still pending)
    pendingInvokes.get('get_stremio_auth_state')?.({
      connected: false,
      email: null,
      syncProgressEnabled: true,
      customAddons: [],
    });
    pendingInvokes.get('get_stremio_series_context')?.(null);
    pendingInvokes.get('get_playback_state')?.({
      ...createInitialPlaybackState(),
      idle: false,
      loading: true,
      durationSec: 0,
      timePosSec: 0,
      skipSegments: [],
    });
    await Promise.resolve();
    await Promise.resolve();

    assert.equal(bridge.getSnapshot().stremioAuth.connected, true);
    assert.equal(bridge.getSnapshot().stremioContext?.imdbId, 'tt0944947');
    assert.equal(bridge.getSnapshot().state.loading, false);
    assert.equal(bridge.getSnapshot().state.skipSegments.length, 1);
    assert.equal(bridge.getSnapshot().state.timePosSec, 95);

    // Resolve remaining invokes
    for (const [cmd, resolve] of pendingInvokes.entries()) {
      if (
        cmd !== 'get_stremio_auth_state' &&
        cmd !== 'get_stremio_series_context' &&
        cmd !== 'get_playback_state'
      ) {
        resolve(undefined);
      }
    }
    await startPromise;
    assert.equal(bridge.getSnapshot().stremioContext?.imdbId, 'tt0944947');
    bridge.dispose();

    // Second scenario: fast auth/context hydrate before slow list_stremio_addons,
    // and time-pos before get_playback_state is preserved when initial state hydrates
    const handlers2 = new Map<string, (ev: { payload: unknown }) => void>();
    const pending2 = new Map<string, (value: unknown) => void>();
    const bridge2 = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
      tauriApi: {
        invoke: <T>(command: string): Promise<T> =>
          new Promise<T>((resolve) => {
            pending2.set(command, (v) => resolve(v as T));
          }),
        listen: async <T>(event: string, handler: (ev: { payload: T }) => void) => {
          handlers2.set(event, handler as (ev: { payload: unknown }) => void);
          return () => undefined;
        },
      },
    });
    const start2 = bridge2.start();
    await Promise.resolve();
    await Promise.resolve();

    handlers2.get('floatplay://time-pos')?.({
      payload: { timePosSec: 77, durationSec: 1200, bufferedSec: 150 },
    });
    pending2.get('get_playback_state')?.({
      ...createInitialPlaybackState(),
      idle: false,
      loading: false,
      timePosSec: 0,
      durationSec: 0,
      skipSegments: [liveSegment],
    });
    pending2.get('get_stremio_series_context')?.({
      imdbId: 'tt0903747',
      seriesTitle: 'Breaking Bad',
      activeSeason: 1,
      activeEpisode: 1,
      seasons: [1],
      episodes: [],
      addonStreamsAvailable: false,
    });
    pending2.get('get_stremio_auth_state')?.({
      connected: true,
      email: 'user@example.com',
      syncProgressEnabled: true,
      customAddons: [],
    });
    await Promise.resolve();
    await Promise.resolve();

    // Available immediately while list_stremio_addons is still pending
    assert.equal(bridge2.getSnapshot().stremioAuth.connected, true);
    assert.equal(bridge2.getSnapshot().stremioContext?.imdbId, 'tt0903747');
    assert.equal(bridge2.getSnapshot().state.skipSegments.length, 1);
    assert.equal(bridge2.getSnapshot().state.timePosSec, 77);
    assert.equal(bridge2.getSnapshot().state.durationSec, 1200);
    assert.equal(bridge2.getSnapshot().state.bufferedSec, 150);

    for (const [cmd, resolve] of pending2.entries()) {
      if (
        cmd !== 'get_playback_state' &&
        cmd !== 'get_stremio_series_context' &&
        cmd !== 'get_stremio_auth_state'
      ) {
        resolve(cmd === 'list_stremio_addons' ? [] : undefined);
      }
    }
    await start2;
    bridge2.dispose();
  });

  it('hydrates recentResumes without clobbering live events, handles resumeMedia success/failure, remove/clear, and autoRestoreLastMedia', async () => {
    const tauriCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const eventHandlers = new Map<string, (ev: { payload: unknown }) => void>();
    const pendingInvokes = new Map<string, (value: unknown) => void>();

    const liveEntry: ResumeEntryDto = {
      mediaKey: 'youtube:dQw4w9WgXcQ',
      url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
      title: 'Live Resume Video',
      timePosSec: 125,
      durationSec: 600,
      updatedAt: '2026-12-17T10:00:00Z',
      resolveWithYtdlp: true,
    };
    const staleEntry: ResumeEntryDto = {
      mediaKey: 'url:stale',
      url: 'https://example.com/old.mp4',
      title: 'Stale Video',
      timePosSec: 10,
      durationSec: 100,
      updatedAt: '2026-12-16T10:00:00Z',
    };

    const bridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
      tauriApi: {
        invoke: <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
          tauriCalls.push({ command, args });
          return new Promise<T>((resolve) => {
            pendingInvokes.set(command, (v) => resolve(v as T));
          });
        },
        listen: async <T>(event: string, handler: (ev: { payload: T }) => void) => {
          eventHandlers.set(event, handler as (ev: { payload: unknown }) => void);
          return () => undefined;
        },
      },
    });

    // Defaults autoRestoreLastMedia to false and recentResumes to []
    assert.equal(bridge.getSnapshot().autoRestoreLastMedia, false);
    assert.deepEqual(bridge.getSnapshot().recentResumes, []);

    const startPromise = bridge.start();
    await Promise.resolve();
    await Promise.resolve();

    // Live floatplay://resumes-changed arrives BEFORE initial get_recent_resumes resolves
    eventHandlers.get('floatplay://resumes-changed')?.({
      payload: [liveEntry],
    });
    pendingInvokes.get('get_recent_resumes')?.([staleEntry]);
    pendingInvokes.get('get_user_preferences')?.({
      alwaysOnTop: true,
      holdBoostMultiplier: 2.5,
      skipPrefs: {
        sponsorBlockEnabled: true,
        aniSkipEnabled: true,
        introDbEnabled: true,
        chapterAutoSkipEnabled: false,
        autoSkipEnabled: false,
        autoSkipCategories: ['sponsor', 'op', 'intro', 'recap', 'outro', 'ed', 'credits'],
        nextEpisodePromptEnabled: true,
        autoPlayNextEpisode: true,
      },
      bufferPreset: 'balanced',
      preferredSubLang: 'system',
      systemSubLang: 'en',
    } as unknown as UserPreferencesDto);
    for (const [cmd, resolve] of pendingInvokes.entries()) {
      if (cmd !== 'get_recent_resumes' && cmd !== 'get_user_preferences') {
        resolve(undefined);
      }
    }
    await startPromise;

    assert.ok(
      tauriCalls.some(
        (c) => c.command === 'get_recent_resumes' && c.args?.limit === 5,
      ),
    );
    // Live resume entry must NOT be clobbered by stale initial invoke
    assert.deepEqual(bridge.getSnapshot().recentResumes, [liveEntry]);
    // Missing autoRestoreLastMedia in preferences normalizes to false
    assert.equal(bridge.getSnapshot().autoRestoreLastMedia, false);
    bridge.dispose();

    // Action lifecycle: refreshRecentResumes, resumeMedia success & failure, removeResume, clearResumes, setAutoRestoreLastMedia
    const actionCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    let shouldFailResume = false;
    const pausedInitial = {
      ...createInitialPlaybackState(),
      idle: true,
      paused: true,
    };
    const bridgeActions = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
      tauriApi: {
        invoke: async <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
          actionCalls.push({ command, args });
          if (command === 'get_playback_state') {
            return pausedInitial as unknown as T;
          }
          if (command === 'get_recent_resumes') {
            return [liveEntry, staleEntry] as unknown as T;
          }
          if (command === 'resume_media') {
            if (shouldFailResume) {
              throw new Error('Stream unavailable');
            }
            return {
              ...createInitialPlaybackState(),
              idle: false,
              loading: false,
              paused: false,
              timePosSec: 125,
              durationSec: 600,
              media: { url: liveEntry.url, title: liveEntry.title },
            } as unknown as T;
          }
          if (command === 'remove_resume') {
            return [staleEntry] as unknown as T;
          }
          if (command === 'set_auto_restore_last_media') {
            return {
              alwaysOnTop: true,
              holdBoostMultiplier: 2.5,
              skipPrefs: bridgeActions.getSnapshot().skipPrefs,
              bufferPreset: 'balanced',
              preferredSubLang: 'system',
              systemSubLang: 'en',
              autoRestoreLastMedia: Boolean(args?.enabled),
            } satisfies UserPreferencesDto as unknown as T;
          }
          return undefined as unknown as T;
        },
        listen: async () => () => undefined,
      },
    });
    await bridgeActions.start();
    assert.equal(bridgeActions.getSnapshot().recentResumes.length, 2);

    // resumeMedia success: optimistic loading without forcing paused=false before resolve
    const resumePromise = bridgeActions.resumeMedia(liveEntry.mediaKey, false);
    assert.equal(bridgeActions.getSnapshot().state.loading, true);
    assert.equal(bridgeActions.getSnapshot().state.paused, true);
    assert.equal(bridgeActions.getSnapshot().state.error, null);
    const resumedState = await resumePromise;
    assert.equal(resumedState?.loading, false);
    assert.equal(bridgeActions.getSnapshot().state.timePosSec, 125);

    // resumeMedia failure: restores loading=false, idle=true, error set, entry preserved
    shouldFailResume = true;
    const failedState = await bridgeActions.resumeMedia(liveEntry.mediaKey, false);
    assert.equal(failedState, null);
    assert.equal(bridgeActions.getSnapshot().state.loading, false);
    assert.equal(bridgeActions.getSnapshot().state.idle, true);
    assert.equal(bridgeActions.getSnapshot().state.error, 'Stream unavailable');
    assert.equal(bridgeActions.getSnapshot().recentResumes.length, 2);

    // removeResume & clearResumes
    await bridgeActions.removeResume(liveEntry.mediaKey);
    assert.deepEqual(bridgeActions.getSnapshot().recentResumes, [staleEntry]);
    await bridgeActions.clearResumes();
    assert.deepEqual(bridgeActions.getSnapshot().recentResumes, []);

    // setAutoRestoreLastMedia
    await bridgeActions.setAutoRestoreLastMedia(true);
    assert.equal(bridgeActions.getSnapshot().autoRestoreLastMedia, true);
    assert.ok(
      actionCalls.some(
        (c) => c.command === 'set_auto_restore_last_media' && c.args?.enabled === true,
      ),
    );

    bridgeActions.dispose();
  });

  it('formats Play Again titles, episode tags, and progress cleanly via resume.ts helpers', () => {
    assert.equal(
      formatResumeTitle({ title: '  Breaking Bad  ', url: 'http://127.0.0.1:11470/abc/0' }),
      'Breaking Bad',
    );
    assert.equal(
      formatResumeTitle({ url: 'file:///C:/Videos/Pilot%20Episode.mkv' }),
      'Pilot Episode.mkv',
    );
    assert.equal(
      formatResumeTitle({ url: 'http://127.0.0.1:11470/e126d449000ba2cb/0' }),
      'Stremio Stream',
    );
    assert.equal(
      formatResumeTitle({ url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ' }),
      'YouTube · dQw4w9WgXcQ',
    );

    assert.equal(formatEpisodeTag({ season: 1, episode: 3 }), 'S01E03');
    assert.equal(formatEpisodeTag({ season: undefined, episode: 3 }), null);

    assert.deepEqual(formatResumeProgress({ timePosSec: 754, durationSec: 2700 }), {
      percent: 28,
      label: '12:34 / 45:00',
      compactLabel: '12:34',
    });
    assert.deepEqual(formatResumeProgress({ timePosSec: 3730, durationSec: 6300 }), {
      percent: 59,
      label: '1:02:10 / 1:45:00',
      compactLabel: '1:02:10',
    });
    assert.deepEqual(formatResumeProgress({ timePosSec: 754, durationSec: 0 }), {
      percent: 0,
      label: '12:34',
      compactLabel: '12:34',
    });
    assert.deepEqual(
      formatResumeProgress({ timePosSec: 96, durationSec: 100 }),
      { percent: 100, label: 'Watched', compactLabel: 'Watched' },
    );
    assert.deepEqual(
      formatResumeProgress({ timePosSec: 10, durationSec: 100, completed: true }),
      { percent: 100, label: 'Watched', compactLabel: 'Watched' },
    );
    assert.deepEqual(formatResumeProgress({ timePosSec: 0, durationSec: 2700 }), {
      percent: 0,
      label: 'Saved',
      compactLabel: 'Saved',
    });
    assert.equal(isResumeWatched({ timePosSec: 95, durationSec: 100 }), true);
    assert.equal(isResumeWatched({ timePosSec: 94, durationSec: 100 }), false);
  });

  it('hydrates availableAudioTracks without clobbering live events and supports loadAvailableAudioTrack switching in Tauri and non-Tauri modes', async () => {
    const eventHandlers = new Map<string, (ev: { payload: unknown }) => void>();
    const pendingInvokes = new Map<string, (value: unknown) => void>();

    const liveAudioTracks: AvailableAudioTrackDto[] = [
      {
        id: 'yt-audio:en.4',
        url: 'https://rr1.googlevideo.com/orig.webm',
        lang: 'en',
        label: 'English original',
        isDefault: false,
        isOriginal: true,
        isAutoDubbed: false,
        codec: 'opus',
        bitrateBps: 128000,
        selected: true,
        loadedTrackId: 1,
      },
      {
        id: 'yt-audio:pt-br.3',
        url: 'https://rr1.googlevideo.com/dub.webm',
        lang: 'pt-BR',
        label: 'Portuguese (Brazil)',
        isDefault: true,
        isOriginal: false,
        isAutoDubbed: true,
        codec: 'opus',
        bitrateBps: 160000,
        selected: false,
        loadedTrackId: null,
      },
    ];
    const staleAudioTracks: AvailableAudioTrackDto[] = [
      {
        id: 'yt-audio:stale',
        url: 'https://rr1.googlevideo.com/stale.webm',
        lang: 'es',
        label: 'Spanish',
        isDefault: false,
        isOriginal: false,
        isAutoDubbed: false,
        selected: true,
      },
    ];

    const bridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
      tauriApi: {
        invoke: <T>(command: string): Promise<T> =>
          new Promise<T>((resolve) => {
            pendingInvokes.set(command, (v) => resolve(v as T));
          }),
        listen: async <T>(event: string, handler: (ev: { payload: T }) => void) => {
          eventHandlers.set(event, handler as (ev: { payload: unknown }) => void);
          return () => undefined;
        },
      },
    });

    const startPromise = bridge.start();
    await Promise.resolve();
    await Promise.resolve();

    eventHandlers.get('floatplay://audio-tracks')?.({ payload: liveAudioTracks });
    pendingInvokes.get('get_available_audio_tracks')?.(staleAudioTracks);
    for (const [cmd, resolve] of pendingInvokes.entries()) {
      if (cmd !== 'get_available_audio_tracks') resolve(undefined);
    }
    await startPromise;

    assert.deepEqual(bridge.getSnapshot().availableAudioTracks, liveAudioTracks);
    bridge.dispose();

    // Tauri mode loadAvailableAudioTrack invokes load_available_audio_track and updates state
    const tauriCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const tauriBridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
      tauriApi: {
        invoke: async <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
          tauriCalls.push({ command, args });
          if (command === 'get_available_audio_tracks') {
            return liveAudioTracks as unknown as T;
          }
          if (command === 'load_available_audio_track') {
            return {
              ...createInitialPlaybackState(),
              idle: false,
              tracks: [
                { id: 1, type: 'audio', title: 'English original', lang: 'en', selected: false },
                { id: 100, type: 'audio', title: 'Portuguese (Brazil)', lang: 'pt-BR', selected: true },
              ],
            } as unknown as T;
          }
          return undefined as unknown as T;
        },
        listen: async () => () => undefined,
      },
    });
    await tauriBridge.start();
    const afterTauriLoad = await tauriBridge.loadAvailableAudioTrack('yt-audio:pt-br.3');
    assert.ok(
      tauriCalls.some(
        (c) =>
          c.command === 'load_available_audio_track' &&
          c.args?.audioId === 'yt-audio:pt-br.3',
      ),
    );
    assert.equal(afterTauriLoad.tracks[1]?.selected, true);
    tauriBridge.dispose();

    // Non-Tauri mode reuses loadedTrackId after attaching once and syncs selectTrack
    const demoBridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: true,
    });
    const initialAudioId =
      demoBridge.getSnapshot().state.tracks.find((tr) => tr.type === 'audio')?.id ?? 2;
    const prevTracks = demoBridge.getSnapshot().state.tracks.length;
    (demoBridge as unknown as {
      updateSnapshot: (fn: (s: DesktopBridgeSnapshot) => DesktopBridgeSnapshot, b?: boolean) => void;
    }).updateSnapshot((s) => ({
      ...s,
      availableAudioTracks: liveAudioTracks.map((t, i) => ({
        ...t,
        loadedTrackId: i === 0 ? initialAudioId : null,
      })),
    }));
    await demoBridge.loadAvailableAudioTrack('yt-audio:pt-br.3');
    assert.equal(demoBridge.getSnapshot().state.tracks.length, prevTracks + 1);
    const ptEntry = demoBridge
      .getSnapshot()
      .availableAudioTracks.find((t) => t.id === 'yt-audio:pt-br.3');
    assert.ok(ptEntry?.loadedTrackId != null);
    assert.equal(ptEntry?.selected, true);

    await demoBridge.loadAvailableAudioTrack('yt-audio:pt-br.3');
    assert.equal(demoBridge.getSnapshot().state.tracks.length, prevTracks + 1);

    await demoBridge.selectTrack('audio', initialAudioId);
    assert.equal(demoBridge.getSnapshot().availableAudioTracks[0]?.selected, true);
    assert.equal(demoBridge.getSnapshot().availableAudioTracks[1]?.selected, false);
    demoBridge.dispose();
  });

  it('routes selectTrack, addSubtitle, setModifiers, and resetModifiers through injected tauriApi and syncs returned modifiers', async () => {
    const tauriCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const eventHandlers = new Map<string, (ev: { payload: unknown }) => void>();
    const initialState: PlaybackState = {
      ...createInitialPlaybackState(),
      idle: false,
      tracks: [
        { id: 1, type: 'audio', title: 'English', lang: 'eng', selected: true },
        { id: 2, type: 'audio', title: 'Japanese', lang: 'jpn', selected: false },
        { id: 3, type: 'sub', title: 'English', lang: 'eng', selected: true },
      ],
    };

    const bridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
      tauriApi: {
        invoke: async <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
          tauriCalls.push({ command, args });
          if (command === 'get_playback_state') {
            return initialState as unknown as T;
          }
          if (command === 'set_modifiers') {
            return {
              ...initialState.modifiers,
              subDelayMs: 350,
              audio: { ...initialState.modifiers.audio, delayMs: -150 },
            } as unknown as T;
          }
          if (command === 'reset_modifiers') {
            return {
              ...initialState.modifiers,
              subDelayMs: 0,
              audio: { ...initialState.modifiers.audio, delayMs: 0 },
            } as unknown as T;
          }
          if (command === 'add_subtitle') {
            // Simulate backend emitting floatplay://state before add_subtitle resolves
            eventHandlers.get('floatplay://state')?.({
              payload: {
                ...bridge.getSnapshot().state,
                tracks: [
                  ...bridge.getSnapshot().state.tracks.map((tr) =>
                    tr.type === 'sub' ? { ...tr, selected: false } : tr,
                  ),
                  {
                    id: 99,
                    type: 'sub',
                    title: 'Portuguese (BR)',
                    lang: 'pt-br',
                    external: true,
                    selected: true,
                  },
                ],
              },
            });
            return undefined as unknown as T;
          }
          return undefined as unknown as T;
        },
        listen: async <T>(event: string, handler: (ev: { payload: T }) => void) => {
          eventHandlers.set(event, handler as (ev: { payload: unknown }) => void);
          return () => undefined;
        },
      },
    });

    await bridge.start();

    await bridge.setModifiers({ subDelayMs: 250 });
    assert.ok(
      tauriCalls.some(
        (c) =>
          c.command === 'set_modifiers' &&
          (c.args?.modifiers as { subDelayMs?: number } | undefined)?.subDelayMs === 250,
      ),
    );
    // Uses canonical VideoModifiers returned by Tauri backend
    assert.equal(bridge.getSnapshot().state.modifiers.subDelayMs, 350);
    assert.equal(bridge.getSnapshot().state.modifiers.audio.delayMs, -150);

    await bridge.selectTrack('audio', 2);
    assert.ok(
      tauriCalls.some(
        (c) =>
          c.command === 'select_track' &&
          c.args?.trackType === 'audio' &&
          c.args?.trackId === 2,
      ),
    );
    assert.equal(bridge.getSnapshot().state.tracks.find((t) => t.id === 2)?.selected, true);

    await bridge.selectTrack('sub', null);
    assert.ok(
      tauriCalls.some(
        (c) =>
          c.command === 'select_track' &&
          c.args?.trackType === 'sub' &&
          c.args?.trackId === null,
      ),
    );
    assert.equal(
      bridge.getSnapshot().state.tracks.some((t) => t.type === 'sub' && t.selected),
      false,
    );

    await bridge.addSubtitle({
      url: 'https://subs.example/pt-br.srt',
      lang: 'pt-BR',
      label: 'Portuguese (BR)',
      source: 'opensubtitles',
    });
    assert.ok(tauriCalls.some((c) => c.command === 'add_subtitle'));
    // Must not duplicate the external track already synced via floatplay://state even when lang casing differs
    const ptSubs = bridge
      .getSnapshot()
      .state.tracks.filter(
        (t) => t.type === 'sub' && (t.lang ?? '').toLowerCase() === 'pt-br',
      );
    assert.equal(ptSubs.length, 1);
    assert.equal(ptSubs[0]?.id, 99);

    await bridge.resetModifiers();
    assert.ok(tauriCalls.some((c) => c.command === 'reset_modifiers'));
    assert.equal(bridge.getSnapshot().state.modifiers.subDelayMs, 0);
    assert.equal(bridge.getSnapshot().state.modifiers.audio.delayMs, 0);

    bridge.dispose();
  });

  it('optimistically clears stale availableSubtitles and availableAudioTracks on Stremio episode/stream switches', async () => {
    const eventHandlers = new Map<string, (ev: { payload: unknown }) => void>();
    const staleSubs: AvailableSubtitleDto[] = [
      {
        id: 'ep1-sub-ptbr',
        url: 'https://subs.example/ep1-ptbr.srt',
        lang: 'pt-br',
        label: 'EP1 Portuguese (BR)',
        source: 'stremio',
        isAuto: false,
        loadedTrackId: 5,
      },
    ];
    const staleAudio: AvailableAudioTrackDto[] = [
      {
        id: 'ep1-aud-jpn',
        url: 'https://cdn.example/ep1-jpn.m4a',
        lang: 'jpn',
        label: 'EP1 Japanese',
        isDefault: true,
        isOriginal: true,
        isAutoDubbed: false,
        selected: true,
        loadedTrackId: 2,
      },
    ];
    const freshEp2Subs: AvailableSubtitleDto[] = [
      {
        id: 'ep2-sub-ptbr',
        url: 'https://subs.example/ep2-ptbr.srt',
        lang: 'pt-br',
        label: 'EP2 Portuguese (BR)',
        source: 'stremio',
        isAuto: false,
        loadedTrackId: null,
      },
    ];

    const localDeferred: { resolve?: () => void } = {};
    let shouldFailAddon = false;
    let nextEpResult: NextStremioEpisodeResult = {
      switched: true,
      nextEpisode: {
        id: 'tt0944947:1:3',
        season: 1,
        episode: 3,
        title: 'Episode 3',
        isCurrent: true,
        watched: false,
      },
      fallback: null,
      message: null,
    };

    const bridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
      tauriApi: {
        invoke: <T>(command: string): Promise<T> => {
          if (command === 'get_available_subtitles') {
            return Promise.resolve(staleSubs as unknown as T);
          }
          if (command === 'get_available_audio_tracks') {
            return Promise.resolve(staleAudio as unknown as T);
          }
          if (command === 'play_stremio_local_episode') {
            return new Promise<T>((resolve) => {
              localDeferred.resolve = () =>
                resolve({
                  ...createInitialPlaybackState(),
                  idle: false,
                  media: {
                    url: 'http://127.0.0.1:11470/abc/1',
                    imdbId: 'tt0944947',
                    season: 1,
                    episode: 2,
                  },
                } as unknown as T);
            });
          }
          if (command === 'play_stremio_addon_stream') {
            if (shouldFailAddon) {
              return Promise.reject(new Error('Stream dead'));
            }
            return Promise.resolve({
              ...createInitialPlaybackState(),
              idle: false,
              media: {
                url: 'https://cdn.debrid.example/ep2.mkv',
                imdbId: 'tt0944947',
                season: 1,
                episode: 2,
              },
            } as unknown as T);
          }
          if (command === 'play_next_stremio_episode') {
            return Promise.resolve(nextEpResult as unknown as T);
          }
          return Promise.resolve(undefined as unknown as T);
        },
        listen: async <T>(event: string, handler: (ev: { payload: T }) => void) => {
          eventHandlers.set(event, handler as (ev: { payload: unknown }) => void);
          return () => undefined;
        },
      },
    });

    await bridge.start();
    assert.equal(bridge.getSnapshot().availableSubtitles.length, 1);
    assert.equal(bridge.getSnapshot().availableAudioTracks.length, 1);

    // 1. playStremioLocalEpisode clears immediately while in-flight and preserves fresh events emitted mid-switch
    const localPromise = bridge.playStremioLocalEpisode(
      'abc',
      1,
      'Show · S01E02',
      'tt0944947',
      1,
      2,
    );
    assert.deepEqual(bridge.getSnapshot().availableSubtitles, []);
    assert.deepEqual(bridge.getSnapshot().availableAudioTracks, []);
    eventHandlers.get('floatplay://subtitles')?.({ payload: freshEp2Subs });
    localDeferred.resolve?.();
    await localPromise;
    assert.deepEqual(bridge.getSnapshot().availableSubtitles, freshEp2Subs);

    // 2. playStremioAddonStream restores previous lists if switching fails, and clears when it succeeds
    eventHandlers.get('floatplay://audio-tracks')?.({ payload: staleAudio });
    shouldFailAddon = true;
    await assert.rejects(
      () =>
        bridge.playStremioAddonStream(
          {
            addonId: 'torrentio',
            addonName: 'Torrentio',
            streamKey: 'k1',
            url: 'https://cdn.debrid.example/dead.mkv',
          },
          'tt0944947',
          1,
          2,
          'Show · S01E02',
        ),
      /Stream dead/,
    );
    assert.deepEqual(bridge.getSnapshot().availableSubtitles, freshEp2Subs);
    assert.deepEqual(bridge.getSnapshot().availableAudioTracks, staleAudio);

    shouldFailAddon = false;
    await bridge.playStremioAddonStream(
      {
        addonId: 'torrentio',
        addonName: 'Torrentio',
        streamKey: 'k2',
        url: 'https://cdn.debrid.example/ep2.mkv',
      },
      'tt0944947',
      1,
      2,
      'Show · S01E02',
    );
    assert.deepEqual(bridge.getSnapshot().availableSubtitles, []);
    assert.deepEqual(bridge.getSnapshot().availableAudioTracks, []);

    // 3. playNextStremioEpisode keeps tracks on fallback (switched: false), clears on switched: true (even with fallback: null)
    eventHandlers.get('floatplay://subtitles')?.({ payload: freshEp2Subs });
    eventHandlers.get('floatplay://audio-tracks')?.({ payload: staleAudio });
    nextEpResult = {
      switched: false,
      nextEpisode: null,
      fallback: {
        imdbId: 'tt0944947',
        season: 1,
        episode: 3,
        episodeTitle: 'Episode 3',
        reasonKind: 'path_not_found',
        message: 'No match',
        sameAddonStreams: [],
        otherAddonStreams: [],
        hasDisabledAddons: false,
      },
      message: 'No match',
    };
    await bridge.playNextStremioEpisode();
    assert.deepEqual(bridge.getSnapshot().availableSubtitles, freshEp2Subs);
    assert.deepEqual(bridge.getSnapshot().availableAudioTracks, staleAudio);

    nextEpResult = {
      switched: true,
      nextEpisode: {
        id: 'tt0944947:1:3',
        season: 1,
        episode: 3,
        title: 'Episode 3',
        isCurrent: true,
        watched: false,
      },
      fallback: null,
      message: null,
    };
    await bridge.playNextStremioEpisode();
    assert.deepEqual(bridge.getSnapshot().availableSubtitles, []);
    assert.deepEqual(bridge.getSnapshot().availableAudioTracks, []);
    assert.equal(bridge.getSnapshot().stremioPlayerFallback, null);

    bridge.dispose();
  });

  it('supports v0.8 dual subtitles, dropped subtitles, dialogue search, queue, profiles, and watch-together rooms', async () => {
    const tauriCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const bridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: true,
    });

    // Dual subtitle mutual exclusion in demo mode
    const firstSubId =
      bridge.getSnapshot().state.tracks.find((t) => t.type === 'sub')?.id ?? 1;
    await bridge.selectSecondarySubtitle(firstSubId);
    assert.equal(bridge.getSnapshot().state.secondarySubId, firstSubId);
    assert.equal(
      bridge.getSnapshot().state.tracks.find((t) => t.id === firstSubId)?.selected,
      false,
    );

    // Queue CRUD & reorder
    await bridge.addToQueue({ url: 'https://example.com/a.mp4', title: 'A' });
    await bridge.addToQueue(
      { url: 'https://example.com/b.mp4', title: 'B' },
      { playNext: true },
    );
    assert.deepEqual(
      bridge.getSnapshot().queueState.items.map((i) => i.payload.title),
      ['B', 'A'],
    );
    const secondId = bridge.getSnapshot().queueState.items[1]!.id;
    await bridge.reorderQueueItem(secondId, 0);
    assert.deepEqual(
      bridge.getSnapshot().queueState.items.map((i) => i.payload.title),
      ['A', 'B'],
    );
    await bridge.removeFromQueue(secondId);
    assert.equal(bridge.getSnapshot().queueState.items.length, 1);
    await bridge.setQueueAutoAdvance(false);
    assert.equal(bridge.getSnapshot().queueState.autoAdvance, false);
    await bridge.clearQueue(false);
    assert.equal(bridge.getSnapshot().queueState.items.length, 0);

    // Context profiles CRUD
    const afterSave = await bridge.saveContextProfile({
      keyType: 'domain',
      key: 'youtube.com',
      name: 'Study Mode',
      modifiers: { speed: 1.75 },
    });
    assert.equal(afterSave.profiles.length, 1);
    assert.equal(afterSave.activeProfileId, afterSave.profiles[0]!.id);
    await bridge.deleteContextProfile(afterSave.profiles[0]!.id);
    assert.equal(bridge.getSnapshot().contextProfilesState.profiles.length, 0);

    // Watch-Together room create/control/leave
    await bridge.createWatchTogetherRoom({ displayName: 'Alex', controlMode: 'anyone' });
    assert.equal(bridge.getSnapshot().watchTogether.status, 'connected');
    assert.equal(bridge.getSnapshot().watchTogether.isHost, true);
    await bridge.setWatchTogetherControlMode('host_only');
    assert.equal(bridge.getSnapshot().watchTogether.controlMode, 'host_only');
    await bridge.leaveWatchTogetherRoom();
    assert.equal(bridge.getSnapshot().watchTogether.status, 'disconnected');

    bridge.dispose();

    // Tauri forwarding smoke check
    const tauriBridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
      tauriApi: {
        invoke: async <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
          tauriCalls.push({ command, args });
          if (command === 'search_subtitle_dialogue') {
            return {
              searchable: true,
              trackLabel: 'English',
              totalCues: 100,
              hits: [{ index: 4, startSec: 12.5, endSec: 15.0, text: 'Hello world' }],
            } as unknown as T;
          }
          if (command === 'join_watch_together_room') {
            return {
              ...bridge.getSnapshot().watchTogether,
              status: 'connected',
              roomCode: 'AB12CD',
            } as unknown as T;
          }
          return undefined as unknown as T;
        },
        listen: async () => () => undefined,
      },
    });
    await tauriBridge.start();
    await tauriBridge.attachDroppedSubtitleFile('/tmp/movie.pt-br.srt');
    assert.ok(
      tauriCalls.some(
        (c) =>
          c.command === 'attach_dropped_subtitle_file' &&
          c.args?.path === '/tmp/movie.pt-br.srt',
      ),
    );
    const searchRes = await tauriBridge.searchSubtitleDialogue('hello', 'primary');
    assert.equal(searchRes.hits.length, 1);
    assert.equal(searchRes.hits[0]?.startSec, 12.5);
    await tauriBridge.joinWatchTogetherRoom({ inviteOrCode: 'AB12CD', displayName: 'Sam' });
    assert.ok(tauriCalls.some((c) => c.command === 'join_watch_together_room'));
    tauriBridge.dispose();
  });

  it('rolls back optimistic openMedia and seek state on Tauri invoke failure and refreshes stale seeks', async () => {
    let failSeek = true;
    let getStateCalls = 0;
    const eventSink: {
      emitState: ((ev: { payload: PlaybackState }) => void) | null;
    } = { emitState: null };
    const initialState: PlaybackState = {
      ...createInitialPlaybackState(),
      idle: false,
      loading: false,
      buffering: false,
      timePosSec: 12,
      durationSec: 300,
      bufferedSec: 20,
      media: { url: 'https://cdn.example.com/movie.mp4', title: 'Movie' },
    };

    const bridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
      tauriApi: {
        invoke: async <T>(command: string) => {
          if (command === 'get_playback_state') {
            getStateCalls += 1;
            return { ...initialState, timePosSec: 120, buffering: false } as unknown as T;
          }
          if (command === 'open_media') {
            throw new Error('open failed');
          }
          if (command === 'seek_media') {
            if (failSeek) {
              throw new Error('seek failed');
            }
            return undefined as unknown as T;
          }
          return undefined as unknown as T;
        },
        listen: async <T>(event: string, handler: (ev: { payload: T }) => void) => {
          if (event === 'floatplay://state') {
            eventSink.emitState = handler as unknown as (ev: { payload: PlaybackState }) => void;
          }
          return () => undefined;
        },
      },
    });
    await bridge.start();
    eventSink.emitState?.({ payload: initialState });

    // openMedia rejects and restores prior state + records error
    await assert.rejects(
      () => bridge.openMedia({ url: 'file:///C:/bad.mkv', title: 'Bad' }, false),
      /open failed/,
    );
    assert.equal(bridge.getSnapshot().state.loading, false);
    assert.equal(bridge.getSnapshot().state.buffering, false);
    assert.equal(bridge.getSnapshot().state.media?.title, 'Movie');
    assert.equal(bridge.getSnapshot().state.error, 'open failed');

    // seek rejection rolls back optimistic buffering + timePosSec
    await bridge.seek(180, false);
    assert.equal(bridge.getSnapshot().state.timePosSec, 12);
    assert.equal(bridge.getSnapshot().state.buffering, false);
    assert.equal(bridge.getSnapshot().state.bufferingReason, undefined);

    // seek resolving without StateChanged triggers fallback get_playback_state refresh
    failSeek = false;
    const callsBefore = getStateCalls;
    await bridge.seek(120, false);
    assert.equal(bridge.getSnapshot().state.buffering, true);
    await new Promise((resolve) => setTimeout(resolve, 820));
    assert.ok(getStateCalls > callsBefore);
    assert.equal(bridge.getSnapshot().state.timePosSec, 120);
    assert.equal(bridge.getSnapshot().state.buffering, false);
    bridge.dispose();
  });

  it('caps demo queue at 20 items, tracks lastPlayedAt, evicts oldest-played first, and promotes re-queued played URLs', async () => {
    const bridge = new FloatPlayDesktopBridge({
      enableWebSocket: false,
      enableBroadcastSync: false,
      seedDemoMedia: false,
    });
    for (let i = 1; i <= 20; i += 1) {
      await bridge.addToQueue({ url: `https://example.com/v${i}.mp4`, title: `V${i}` });
    }
    assert.equal(bridge.getSnapshot().queueState.items.length, 20);
    const firstId = bridge.getSnapshot().queueState.items[0]!.id;
    const secondId = bridge.getSnapshot().queueState.items[1]!.id;
    await bridge.playQueueItem(firstId);
    assert.ok(
      bridge.getSnapshot().queueState.items.find((i) => i.id === firstId)?.lastPlayedAt,
    );
    await new Promise((resolve) => setTimeout(resolve, 5));
    await bridge.playQueueItem(secondId);

    // Adding a 21st item evicts the oldest non-active played item (firstId) and keeps activeItemId (secondId)
    await bridge.addToQueue({ url: 'https://example.com/v21.mp4', title: 'V21' });
    const afterCap = bridge.getSnapshot().queueState.items;
    assert.equal(afterCap.length, 20);
    assert.equal(afterCap.some((i) => i.id === firstId), false);
    assert.equal(afterCap.some((i) => i.id === secondId), true);

    // Re-queueing a played non-active URL promotes it back to unplayed without duplicating
    const thirdId = afterCap.find((i) => !i.played)!.id;
    await bridge.playQueueItem(thirdId);
    await bridge.addToQueue({ url: 'https://example.com/v2.mp4', title: 'V2' });
    const afterPromote = bridge.getSnapshot().queueState.items;
    assert.equal(afterPromote.length, 20);
    const promoted = afterPromote.find((i) => i.id === secondId);
    assert.ok(promoted);
    assert.equal(promoted.played, false);
    assert.equal(promoted.lastPlayedAt, null);
    bridge.dispose();
  });
});
