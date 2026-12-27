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

  it('includes dynamic chapters, audio EQ presets, subtitles, queue, sleep timer, profiles, and watch-together commands', () => {
    const state = {
      ...createDemoPlaybackState(),
      chapters: [
        { index: 0, title: 'Cold Open', startSec: 0, endSec: 60 },
        { index: 1, title: 'Title Card', startSec: 60, endSec: 120 },
      ],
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
        startSleepTimer: noop,
        cancelSleepTimer: noop,
        applyProfile: noop,
        createWatchTogetherRoom: noop,
        leaveWatchTogetherRoom: noop,
      },
      state,
      [],
      {
        queueCount: 2,
        sleepTimerActive: true,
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

    assert.ok(commands.some((c) => c.id === 'chapters.jump.1' && c.category === 'chapters'));
    assert.ok(commands.some((c) => c.id === 'audio.eq.cinema' && c.category === 'audio'));
    assert.ok(commands.some((c) => c.id === 'audio.night-mode'));
    assert.ok(commands.some((c) => c.id === 'subtitles.secondary-off'));
    assert.ok(commands.some((c) => c.id === 'queue.play-next'));
    assert.ok(commands.some((c) => c.id === 'queue.clear'));
    assert.ok(commands.some((c) => c.id === 'queue.sleep.end-of-episode'));
    assert.ok(commands.some((c) => c.id === 'queue.sleep.cancel'));
    assert.ok(commands.some((c) => c.id === 'modifiers.profile.p1' && c.active));
    assert.ok(commands.some((c) => c.id === 'room.create' && c.category === 'room'));
    assert.ok(commands.some((c) => c.id === 'room.join' && c.promptKind === 'joinRoom'));
    assert.ok(commands.some((c) => c.id === 'room.leave'));
  });
});
