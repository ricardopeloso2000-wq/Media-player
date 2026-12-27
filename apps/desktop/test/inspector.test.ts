import { describe, it } from 'node:test';
import assert from 'node:assert/strict';

import {
  EQ_PRESETS,
  getEqPresetBands,
  groupStreamsByAddon,
  resolveTargetPlayerEpisode,
  resolveVisibleStremioTabs,
} from '../src/lib/inspector.ts';
import type { StremioAddonStream, StremioEpisodeItem } from '../src/lib/ipc.ts';

function makeStream(overrides: Partial<StremioAddonStream>): StremioAddonStream {
  return {
    addonId: 'torrentio',
    addonName: 'Torrentio',
    name: '1080p',
    streamKey: 'key-default',
    ...overrides,
  };
}

describe('groupStreamsByAddon', () => {
  it('returns an empty array for empty input', () => {
    assert.deepEqual(groupStreamsByAddon([]), []);
  });

  it('groups streams by addonId preserving first-seen addon and stream order', () => {
    const s1 = makeStream({
      addonId: 'torrentio',
      addonName: 'Torrentio RD',
      streamKey: 't1',
      url: 'https://cdn.example/1.mkv',
    });
    const s2 = makeStream({
      addonId: 'mediafusion',
      addonName: 'MediaFusion',
      streamKey: 'm1',
      url: null,
      infoHash: 'abc123',
    });
    const s3 = makeStream({
      addonId: 'torrentio',
      addonName: 'Torrentio RD',
      streamKey: 't2',
      url: '   ',
      infoHash: 'def456',
    });
    const s4 = makeStream({
      addonId: 'comet',
      addonName: 'Comet',
      streamKey: 'c1',
      url: 'https://cdn.example/2.mkv',
    });
    const s5 = makeStream({
      addonId: 'mediafusion',
      addonName: 'MediaFusion',
      streamKey: 'm2',
      url: 'https://cdn.example/3.mkv',
    });

    const input = [s1, s2, s3, s4, s5];
    const groups = groupStreamsByAddon(input);

    assert.equal(groups.length, 3);
    assert.deepEqual(
      groups.map((g) => g.key),
      ['torrentio', 'mediafusion', 'comet'],
    );
    assert.equal(groups[0]?.addonId, 'torrentio');
    assert.equal(groups[0]?.addonName, 'Torrentio RD');
    assert.deepEqual(groups[0]?.streams, [s1, s3]);
    assert.equal(groups[0]?.directCount, 1);
    assert.equal(groups[0]?.p2pCount, 1);

    assert.equal(groups[1]?.addonId, 'mediafusion');
    assert.deepEqual(groups[1]?.streams, [s2, s5]);
    assert.equal(groups[1]?.directCount, 1);
    assert.equal(groups[1]?.p2pCount, 1);

    assert.equal(groups[2]?.addonId, 'comet');
    assert.deepEqual(groups[2]?.streams, [s4]);
    assert.equal(groups[2]?.directCount, 1);
    assert.equal(groups[2]?.p2pCount, 0);

    // Input array is untouched.
    assert.equal(input.length, 5);
  });

  it('falls back to addonName as group key when addonId is empty', () => {
    const s1 = makeStream({
      addonId: '',
      addonName: 'Fallback Addon',
      streamKey: 'f1',
      url: 'https://cdn.example/f1.mkv',
    });
    const s2 = makeStream({
      addonId: '',
      addonName: 'Fallback Addon',
      streamKey: 'f2',
      url: undefined,
    });
    const s3 = makeStream({
      addonId: '',
      addonName: 'Other Addon',
      streamKey: 'o1',
      url: '',
    });

    const groups = groupStreamsByAddon([s1, s2, s3]);
    assert.equal(groups.length, 2);
    assert.equal(groups[0]?.key, 'Fallback Addon');
    assert.equal(groups[0]?.addonName, 'Fallback Addon');
    assert.equal(groups[0]?.directCount, 1);
    assert.equal(groups[0]?.p2pCount, 1);
    assert.equal(groups[1]?.key, 'Other Addon');
    assert.equal(groups[1]?.directCount, 0);
    assert.equal(groups[1]?.p2pCount, 1);
  });
});

function makeEpisode(overrides: Partial<StremioEpisodeItem>): StremioEpisodeItem {
  return {
    id: 'tt1234567:1:1',
    season: 1,
    episode: 1,
    title: 'Episode 1',
    isCurrent: false,
    watched: false,
    ...overrides,
  };
}

describe('resolveTargetPlayerEpisode', () => {
  const ep1 = makeEpisode({ id: 'tt1:1:1', season: 1, episode: 1, title: 'Pilot' });
  const ep2 = makeEpisode({
    id: 'tt1:1:2',
    season: 1,
    episode: 2,
    title: 'Second',
    isCurrent: true,
  });
  const ep3 = makeEpisode({ id: 'tt1:2:1', season: 2, episode: 1, title: 'Premiere' });

  it('returns null when episodes list is empty', () => {
    assert.equal(resolveTargetPlayerEpisode([], 'tt1:1:1', 1, 1), null);
  });

  it('prefers selectedEpisodeId over isCurrent and active season/episode', () => {
    assert.equal(
      resolveTargetPlayerEpisode([ep1, ep2, ep3], 'tt1:2:1', 1, 1),
      ep3,
    );
  });

  it('falls back to ep.isCurrent when selectedEpisodeId is missing or unmatched', () => {
    assert.equal(
      resolveTargetPlayerEpisode([ep1, ep2, ep3], null, 2, 1),
      ep2,
    );
    assert.equal(
      resolveTargetPlayerEpisode([ep1, ep2, ep3], 'tt1:9:9', 2, 1),
      ep2,
    );
  });

  it('falls back to matching (activeSeason, activeEpisode) when no episode has isCurrent', () => {
    const noCurrent = [
      makeEpisode({ id: 'tt1:1:1', season: 1, episode: 1 }),
      makeEpisode({ id: 'tt1:2:1', season: 2, episode: 1 }),
    ];
    assert.equal(
      resolveTargetPlayerEpisode(noCurrent, null, 2, 1),
      noCurrent[1],
    );
  });

  it('falls back to the first episode when nothing else matches', () => {
    const noCurrent = [
      makeEpisode({ id: 'tt1:1:1', season: 1, episode: 1 }),
      makeEpisode({ id: 'tt1:2:1', season: 2, episode: 1 }),
    ];
    assert.equal(
      resolveTargetPlayerEpisode(noCurrent, 'missing', 9, 9),
      noCurrent[0],
    );
    assert.equal(
      resolveTargetPlayerEpisode(noCurrent, null, null, null),
      noCurrent[0],
    );
  });
});

describe('resolveVisibleStremioTabs', () => {
  const sampleEpisode = makeEpisode({ id: 'tt1:1:1', season: 1, episode: 1 });

  it('hides both tabs when disconnected or when context is null', () => {
    assert.deepEqual(
      resolveVisibleStremioTabs(false, { mediaType: 'series', episodes: [sampleEpisode] }),
      { showEpisodesTab: false, showPlayersTab: false },
    );
    assert.deepEqual(
      resolveVisibleStremioTabs(false, { mediaType: 'movie', episodes: [] }),
      { showEpisodesTab: false, showPlayersTab: false },
    );
    assert.deepEqual(resolveVisibleStremioTabs(true, null), {
      showEpisodesTab: false,
      showPlayersTab: false,
    });
  });

  it('shows only Players tab for a Stremio movie', () => {
    assert.deepEqual(
      resolveVisibleStremioTabs(true, { mediaType: 'movie', episodes: [] }),
      { showEpisodesTab: false, showPlayersTab: true },
    );
    assert.deepEqual(
      resolveVisibleStremioTabs(true, { mediaType: 'movie', episodes: [sampleEpisode] }),
      { showEpisodesTab: false, showPlayersTab: true },
    );
  });

  it('shows both tabs for a series with episodes and only Players when series has 0 episodes', () => {
    assert.deepEqual(
      resolveVisibleStremioTabs(true, { mediaType: 'series', episodes: [sampleEpisode] }),
      { showEpisodesTab: true, showPlayersTab: true },
    );
    assert.deepEqual(
      resolveVisibleStremioTabs(true, { episodes: [sampleEpisode] }),
      { showEpisodesTab: true, showPlayersTab: true },
    );
    assert.deepEqual(
      resolveVisibleStremioTabs(true, { mediaType: 'series', episodes: [] }),
      { showEpisodesTab: false, showPlayersTab: true },
    );
  });

  it('includes cinema EQ preset with 10 bands', () => {
    assert.ok(EQ_PRESETS.some((p) => p.id === 'cinema'));
    const bands = getEqPresetBands('cinema');
    assert.equal(bands.length, 10);
    assert.ok(bands.every((b) => Number.isFinite(b)));
  });
});
