import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { isPlaybackState } from '@floatplay/protocol';
import { shouldKeepHudVisible } from '../src/lib/hudState.ts';
import {
  formatDelayMs,
  getEqPresetBands,
  parseCropInputs,
  stepDelayMs,
} from '../src/lib/inspector.ts';
import {
  FloatPlayDesktopBridge,
  createDemoPlaybackState,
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
});
