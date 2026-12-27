import { describe, it } from 'node:test';
import assert from 'node:assert/strict';

import type { ContextProfile, QueueItem } from '@floatplay/protocol';
import {
  computeMovedIndex,
  countUpcomingQueueItems,
  formatDurationCompact,
  formatProfileKeyTypeLabel,
  formatQueueItemTitle,
  formatSleepCountdown,
  formatSleepTimerBadge,
  isQueueableUrl,
  parseCustomSleepMinutes,
  sortContextProfiles,
  summarizeProfileModifiers,
} from '../src/lib/queueProfiles.ts';

describe('queueProfiles pure helpers', () => {
  it('formats queue titles, durations, upcoming counts, and reorder indices', () => {
    const titled: QueueItem = {
      id: 'q1',
      payload: { url: 'https://youtube.com/watch?v=dQw4w9WgXcQ', title: 'Cool Video' },
      addedAt: '2026-12-25T00:00:00Z',
      played: false,
    };
    const untitled: QueueItem = {
      id: 'q2',
      payload: { url: 'https://cdn.example.com/media/Episode%202.mkv' },
      addedAt: '2026-12-25T00:01:00Z',
      played: false,
    };
    const played: QueueItem = {
      id: 'q3',
      payload: { url: 'https://example.com/done.mp4', title: 'Done' },
      addedAt: '2026-12-25T00:02:00Z',
      played: true,
    };

    assert.equal(formatQueueItemTitle(titled), 'Cool Video');
    assert.equal(formatQueueItemTitle(untitled), 'Episode 2.mkv · cdn.example.com');
    assert.equal(formatDurationCompact(0), null);
    assert.equal(formatDurationCompact(125), '2:05');
    assert.equal(formatDurationCompact(3661), '1:01:01');
    assert.equal(countUpcomingQueueItems([titled, untitled, played], 'q1'), 1);

    assert.equal(computeMovedIndex(3, 0, -1), null);
    assert.equal(computeMovedIndex(3, 2, 1), null);
    assert.equal(computeMovedIndex(3, 0, 1), 1);
    assert.equal(computeMovedIndex(3, 2, -1), 1);
    assert.equal(isQueueableUrl('https://youtube.com/watch?v=abc'), true);
    assert.equal(isQueueableUrl('javascript:alert(1)'), false);
    assert.equal(isQueueableUrl(''), false);
  });

  it('summarizes and sorts context profiles cleanly', () => {
    const chips = summarizeProfileModifiers({
      speed: 1.5,
      silenceSkip: { enabled: true },
      shaderPreset: 'anime4k-fast',
      audio: { nightMode: true, eqBandsDb: [0, 0, 3, 0, 0, 0, 0, 0, 0, 0] },
      crop: 'auto',
      aspectOverride: '21:9',
      deband: true,
      subtitle: { scale: 1.25 },
      color: { contrast: 10 },
    });
    assert.deepEqual(chips, [
      '1.5×',
      'Silence Skip',
      'ANIME4K-FAST',
      'Night Mode',
      'EQ',
      'Auto Crop',
      '21:9',
      'Deband',
      'Sub Style',
      'Color',
    ]);

    const profiles: ContextProfile[] = [
      { id: 'p3', keyType: 'preset', key: 'anime', name: 'Anime', modifiers: {}, updatedAt: 't' },
      { id: 'p2', keyType: 'domain', key: 'youtube.com', name: 'YouTube', modifiers: {}, updatedAt: 't' },
      { id: 'p1', keyType: 'imdb', key: 'tt0903747', name: 'Breaking Bad', modifiers: {}, updatedAt: 't' },
    ];
    assert.deepEqual(
      sortContextProfiles(profiles).map((p) => p.id),
      ['p1', 'p2', 'p3'],
    );
    assert.equal(formatProfileKeyTypeLabel('imdb'), 'Title');
    assert.equal(formatProfileKeyTypeLabel('domain'), 'Site');
    assert.equal(formatProfileKeyTypeLabel('preset'), 'Preset');
  });

  it('formats sleep timer countdowns, badges, and parses custom minutes safely', () => {
    assert.equal(formatSleepCountdown(42), '0:42');
    assert.equal(formatSleepCountdown(185), '3:05');
    assert.equal(formatSleepCountdown(15 * 60), '15m');
    assert.equal(formatSleepCountdown(90 * 60), '1h 30m');

    assert.equal(
      formatSleepTimerBadge({
        mode: 'off',
        action: 'pause',
        fadingOut: false,
        fadeProgress: 0,
        triggered: false,
      }),
      null,
    );
    assert.equal(
      formatSleepTimerBadge({
        mode: 'end_of_episode',
        action: 'pause',
        fadingOut: false,
        fadeProgress: 0,
        triggered: false,
      }),
      'After ep',
    );
    assert.equal(
      formatSleepTimerBadge({
        mode: 'countdown',
        action: 'pause',
        remainingSec: 9,
        fadingOut: true,
        fadeProgress: 0.4,
        triggered: false,
      }),
      'Fade 9s',
    );
    assert.equal(
      formatSleepTimerBadge({
        mode: 'countdown',
        action: 'pause',
        remainingSec: 18 * 60,
        fadingOut: false,
        fadeProgress: 0,
        triggered: false,
      }),
      '18m',
    );

    assert.equal(parseCustomSleepMinutes('25'), 25 * 60);
    assert.equal(parseCustomSleepMinutes('9999'), 1440 * 60);
    assert.equal(parseCustomSleepMinutes('0'), null);
    assert.equal(parseCustomSleepMinutes('abc'), null);
  });
});
