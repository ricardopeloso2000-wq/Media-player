import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  buildDefaultCommandList,
  filterAndRankCommands,
  fuzzyMatchScore,
  type CommandHandlers,
} from '../src/lib/commands.ts';
import {
  createDemoBookmarks,
  createDemoGames,
  createDemoPlaybackState,
} from '../src/lib/ipc.ts';

function createNoopHandlers(): CommandHandlers {
  const noop = () => undefined;
  return {
    togglePause: noop,
    seekRelative: noop,
    seekAbsolute: noop,
    frameStep: noop,
    closeMedia: noop,
    setSpeed: noop,
    toggleSilenceSkip: noop,
    setAbPoint: noop,
    autoCrop: noop,
    clearCrop: noop,
    setAspectRatio: noop,
    rotate90: noop,
    toggleFlipH: noop,
    toggleFlipV: noop,
    resetZoomPan: noop,
    setShaderPreset: noop,
    toggleDeband: noop,
    resetModifiers: noop,
    toggleNightMode: noop,
    applyEqPreset: noop,
    toggleMute: noop,
    setWindowMode: noop,
    toggleInspector: noop,
    toggleAlwaysOnTop: noop,
    openGamePicker: noop,
    attachToGame: noop,
    detachFromGame: noop,
  };
}

describe('CommandPalette fuzzy search & registry', () => {
  it('ranks direct substring matches higher than scattered fuzzy matches', () => {
    const direct = fuzzyMatchScore('anime4k', 'Shader: Anime4K HQ');
    const scattered = fuzzyMatchScore('anime4k', 'Add Bookmark 4k Item');
    assert.ok(direct > 0);
    assert.ok(direct > scattered);
    assert.equal(fuzzyMatchScore('zzzzzz', 'Toggle Pause'), -1);
  });

  it('builds complete registry and filters shaders, crop, bookmarks, and games', () => {
    const state = createDemoPlaybackState();
    const commands = buildDefaultCommandList(
      createNoopHandlers(),
      state,
      createDemoBookmarks(),
      createDemoGames(),
    );

    assert.equal(filterAndRankCommands(commands, '').length, commands.length);

    const shaderHits = filterAndRankCommands(commands, 'anime4k');
    assert.ok(shaderHits.some((c) => c.id === 'shaders.preset.anime4k-hq'));
    assert.ok(shaderHits.some((c) => c.id === 'shaders.preset.anime4k-fast'));

    const cropHits = filterAndRankCommands(commands, 'black bar');
    assert.equal(cropHits[0]?.id, 'transform.auto-crop');

    const bmHits = filterAndRankCommands(commands, 'dialogue');
    assert.ok(bmHits.some((c) => c.title.includes('Key dialogue')));

    const gameHits = filterAndRankCommands(commands, 'Cyberpunk2077');
    assert.ok(gameHits.some((c) => c.id === 'window.attach.14820' && !c.disabled));

    const blockedHits = filterAndRankCommands(commands, 'ELDENRING');
    assert.ok(blockedHits.some((c) => c.id === 'window.attach.31044' && c.disabled));
  });
});
