import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  buildDefaultCommandList,
  filterAndRankCommands,
  fuzzyMatchScore,
  type CommandHandlers,
} from '../src/lib/commands.ts';
import {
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
    autoCrop: noop,
    clearCrop: noop,
    setAspectRatio: noop,
    rotate90: noop,
    toggleFlipH: noop,
    toggleFlipV: noop,
    resetZoomPan: noop,
    setShaderPreset: noop,
    resetModifiers: noop,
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
    const scattered = fuzzyMatchScore('anime4k', 'Any Mode 4k Item');
    assert.ok(direct > 0);
    assert.ok(direct > scattered);
    assert.equal(fuzzyMatchScore('zzzzzz', 'Toggle Pause'), -1);
  });

  it('builds complete registry and filters shaders, crop, and games', () => {
    const state = createDemoPlaybackState();
    const commands = buildDefaultCommandList(
      createNoopHandlers(),
      state,
      createDemoGames(),
    );

    assert.equal(filterAndRankCommands(commands, '').length, commands.length);

    const shaderHits = filterAndRankCommands(commands, 'anime4k');
    assert.ok(shaderHits.some((c) => c.id === 'shaders.preset.anime4k-hq'));
    assert.ok(shaderHits.some((c) => c.id === 'shaders.preset.anime4k-fast'));

    const cropHits = filterAndRankCommands(commands, 'black bar');
    assert.equal(cropHits[0]?.id, 'transform.auto-crop');

    const gameHits = filterAndRankCommands(commands, 'Cyberpunk2077');
    assert.ok(gameHits.some((c) => c.id === 'window.attach.14820' && !c.disabled));

    const blockedHits = filterAndRankCommands(commands, 'ELDENRING');
    assert.ok(blockedHits.some((c) => c.id === 'window.attach.31044' && c.disabled));
  });

  it('includes audio EQ presets, subtitles, queue, opacity/player config, profiles, and watch-together commands', () => {
    const state = {
      ...createDemoPlaybackState(),
      opacity: 0.7,
      secondarySubId: 5,
    };
    const noop = () => undefined;
    const commands = buildDefaultCommandList(
      {
        ...createNoopHandlers(),
        toggleNightMode: noop,
        setEqPreset: noop,
        adjustAudioDelay: noop,
        togglePipSubAutoScale: noop,
        clearSecondarySubtitle: noop,
        openInspectorTab: noop,
        playNextInQueue: noop,
        clearQueue: noop,
        setOpacity: noop,
        resetColor: noop,
        toggleDeband: noop,
        applyProfile: noop,
        createWatchTogetherRoom: noop,
        leaveWatchTogetherRoom: noop,
      },
      state,
      [],
      {
        queueCount: 2,
        watchTogetherConnected: true,
        profiles: [
          {
            id: 'p1',
            keyType: 'domain',
            key: 'youtube.com',
            name: 'YouTube Study',
            modifiers: { speed: 1.5 },
            updatedAt: '2026-12-25T00:00:00Z',
          },
        ],
        activeProfileId: 'p1',
      },
    );

    assert.equal(commands.some((c) => c.id.startsWith('chapters.jump.')), false);
    assert.equal(commands.some((c) => c.id.startsWith('queue.sleep.')), false);
    assert.ok(commands.some((c) => c.id === 'audio.eq.cinema' && c.category === 'audio'));
    assert.ok(commands.some((c) => c.id === 'audio.night-mode'));
    assert.ok(commands.some((c) => c.id === 'subtitles.secondary-off'));
    assert.ok(commands.some((c) => c.id === 'queue.play-next'));
    assert.ok(commands.some((c) => c.id === 'queue.clear'));
    assert.ok(commands.some((c) => c.id === 'window.open-player-config'));
    assert.ok(commands.some((c) => c.id === 'window.opacity.70' && c.active));
    assert.ok(commands.some((c) => c.id === 'window.opacity.100' && !c.active));
    assert.ok(commands.some((c) => c.id === 'shaders.reset-color'));
    assert.ok(commands.some((c) => c.id === 'shaders.toggle-deband'));
    assert.ok(commands.some((c) => c.id === 'modifiers.profile.p1' && c.active));
    assert.ok(commands.some((c) => c.id === 'room.create' && c.category === 'room'));
    assert.ok(commands.some((c) => c.id === 'room.join' && c.promptKind === 'joinRoom'));
    assert.ok(commands.some((c) => c.id === 'room.leave'));
  });
});
