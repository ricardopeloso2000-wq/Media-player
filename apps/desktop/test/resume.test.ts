import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  PLAY_AGAIN_MAX_ENTRIES,
  VOLUME_SLIDER_NORMAL_MAX,
  VOLUME_SLIDER_SPLIT_RATIO,
  formatEpisodeTag,
  formatResumeProgress,
  formatResumeTitle,
  isResumeWatched,
  partitionRecentResumes,
  sliderRatioToVolume,
  volumeToSliderRatio,
} from '../src/lib/resume.ts';

describe('volumeToSliderRatio / sliderRatioToVolume', () => {
  it('maps key volume anchor points on a 60/40 piecewise scale', () => {
    assert.equal(VOLUME_SLIDER_SPLIT_RATIO, 0.6);
    assert.equal(VOLUME_SLIDER_NORMAL_MAX, 100);

    assert.equal(volumeToSliderRatio(0), 0);
    assert.ok(Math.abs(volumeToSliderRatio(50) - 0.3) < 1e-12);
    assert.ok(Math.abs(volumeToSliderRatio(100) - 0.6) < 1e-12);
    assert.ok(Math.abs(volumeToSliderRatio(200) - 0.8) < 1e-12);
    assert.equal(volumeToSliderRatio(300), 1);

    assert.equal(sliderRatioToVolume(0), 0);
    assert.equal(sliderRatioToVolume(0.3), 50);
    assert.equal(sliderRatioToVolume(0.6), 100);
    assert.equal(sliderRatioToVolume(0.8), 200);
    assert.equal(sliderRatioToVolume(1), 300);
  });

  it('gives 3x finer track resolution for 0-100% than for 100-300% boost', () => {
    const normalSpan = volumeToSliderRatio(100) - volumeToSliderRatio(0);
    const boostSpan = volumeToSliderRatio(300) - volumeToSliderRatio(100);
    const normalPerPercent = normalSpan / 100;
    const boostPerPercent = boostSpan / 200;
    assert.ok(Math.abs(normalSpan - 0.6) < 1e-12);
    assert.ok(Math.abs(boostSpan - 0.4) < 1e-12);
    assert.ok(Math.abs(normalPerPercent / boostPerPercent - 3) < 1e-12);
  });

  it('round-trips every integer volume from 0 to 300', () => {
    for (let vol = 0; vol <= 300; vol += 1) {
      const ratio = volumeToSliderRatio(vol);
      assert.ok(ratio >= 0 && ratio <= 1, `ratio out of bounds for ${vol}: ${ratio}`);
      assert.equal(sliderRatioToVolume(ratio), vol, `round-trip failed for ${vol}`);
    }
  });

  it('clamps out-of-range and non-finite inputs safely', () => {
    assert.equal(volumeToSliderRatio(-50), 0);
    assert.equal(volumeToSliderRatio(500), 1);
    assert.equal(volumeToSliderRatio(Number.NaN), 0);
    assert.equal(volumeToSliderRatio(Number.POSITIVE_INFINITY), 0);
    assert.equal(volumeToSliderRatio(Number.NEGATIVE_INFINITY), 0);

    assert.equal(sliderRatioToVolume(-0.25), 0);
    assert.equal(sliderRatioToVolume(1.75), 300);
    assert.equal(sliderRatioToVolume(Number.NaN), 0);
    assert.equal(sliderRatioToVolume(Number.POSITIVE_INFINITY), 0);
  });

  it('supports custom step snapping', () => {
    assert.equal(sliderRatioToVolume(0.612, 0, 300, 100, 0.6, 5), 105);
    assert.equal(sliderRatioToVolume(0.31, 0, 300, 100, 0.6, 5), 50);
  });
});

describe('Play Again partitioning and helpers', () => {
  it('defaults to a 5-video cap and splits latest vs older entries newest-first', () => {
    assert.equal(PLAY_AGAIN_MAX_ENTRIES, 5);

    assert.deepEqual(partitionRecentResumes([]), {
      latest: null,
      older: [],
      visible: [],
    });

    assert.deepEqual(partitionRecentResumes(['v1']), {
      latest: 'v1',
      older: [],
      visible: ['v1'],
    });

    assert.deepEqual(partitionRecentResumes(['v1', 'v2', 'v3']), {
      latest: 'v1',
      older: ['v2', 'v3'],
      visible: ['v1', 'v2', 'v3'],
    });

    assert.deepEqual(
      partitionRecentResumes(['v1', 'v2', 'v3', 'v4', 'v5', 'v6', 'v7']),
      {
        latest: 'v1',
        older: ['v2', 'v3', 'v4', 'v5'],
        visible: ['v1', 'v2', 'v3', 'v4', 'v5'],
      },
    );
  });

  it('respects custom maxEntries bounds', () => {
    assert.deepEqual(partitionRecentResumes(['a', 'b', 'c'], 0), {
      latest: null,
      older: [],
      visible: [],
    });
    assert.deepEqual(partitionRecentResumes(['a', 'b', 'c'], 2), {
      latest: 'a',
      older: ['b'],
      visible: ['a', 'b'],
    });
  });

  it('formats title, episode tag, watched status, and progress labels', () => {
    assert.equal(
      formatResumeTitle({ title: '  Pilot  ', url: 'https://example.com/a.mp4' }),
      'Pilot',
    );
    assert.equal(formatEpisodeTag({ season: 1, episode: 4 }), 'S01E04');
    assert.equal(formatEpisodeTag({ season: undefined, episode: 4 }), null);
    assert.equal(
      isResumeWatched({ timePosSec: 96, durationSec: 100, completed: false }),
      true,
    );
    assert.deepEqual(
      formatResumeProgress({ timePosSec: 96, durationSec: 100, completed: false }),
      { percent: 100, label: 'Watched', compactLabel: 'Watched' },
    );
    assert.deepEqual(
      formatResumeProgress({ timePosSec: 65, durationSec: 130, completed: false }),
      { percent: 50, label: '1:05 / 2:10', compactLabel: '1:05' },
    );
  });
});
