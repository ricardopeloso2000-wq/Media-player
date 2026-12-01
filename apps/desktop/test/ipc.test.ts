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
  type TauriApiAdapter,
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
    const gameList: GameProcessInfo[] = createDemoGames();

    const mockTauriApi: TauriApiAdapter = {
      invoke: <T>(command: string): Promise<T> => {
        invokedCommands.push(command);
        return new Promise<T>((resolve) => {
          deferredResolvers.push(() => {
            if (command === 'get_playback_state') {
              resolve(hydratedState as unknown as T);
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

    const startPromise = bridge.start();
    // Yield a microtask tick so all parallel calls inside initTauri() have started
    await Promise.resolve();

    // All 7 listeners + get_playback_state + get_bookmarks + get_keybinds + get_platform_capabilities must be dispatched in parallel before any resolve
    assert.equal(listenedEvents.length, 7);
    assert.deepEqual(invokedCommands, [
      'get_playback_state',
      'get_bookmarks',
      'get_keybinds',
      'get_platform_capabilities',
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
    assert.equal(bridge.getSnapshot().bookmarks.length, 1);
    assert.equal(bridge.getSnapshot().games.length, 0);

    // Lazy game load (singleflight across concurrent calls)
    const p1 = bridge.ensureGameProcessesLoaded();
    const p2 = bridge.refreshGameProcesses();
    assert.deepEqual(invokedCommands, [
      'get_playback_state',
      'get_bookmarks',
      'get_keybinds',
      'get_platform_capabilities',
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
});
