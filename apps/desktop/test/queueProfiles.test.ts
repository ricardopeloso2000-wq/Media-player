import { describe, it } from 'node:test';
import assert from 'node:assert/strict';

import type { ContextProfile, QueueItem } from '@floatplay/protocol';
import {
  computeMovedIndex,
  countUpcomingQueueItems,
  deriveFallbackQueueThumbnailUrl,
  deriveStremioBackdropFallbackUrl,
  findNextUnplayedQueueItem,
  formatDurationCompact,
  formatProfileKeyTypeLabel,
  formatQueueItemTitle,
  isQueueableUrl,
  partitionQueueItems,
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

  it('finds next unplayed queue item and partitions upcoming vs recently played newest-first', () => {
    const activePlayed: QueueItem = {
      id: 'q-active',
      payload: { url: 'https://example.com/active.mp4', title: 'Active' },
      addedAt: '2026-12-25T00:00:00Z',
      played: true,
      lastPlayedAt: '2026-12-25T00:05:00Z',
    };
    const nextUnplayed: QueueItem = {
      id: 'q-next',
      payload: { url: 'https://example.com/next.mp4', title: 'Next' },
      addedAt: '2026-12-25T00:01:00Z',
      played: false,
    };
    const playedOlder: QueueItem = {
      id: 'q-old',
      payload: { url: 'https://example.com/old.mp4', title: 'Old' },
      addedAt: '2026-12-25T00:02:00Z',
      played: true,
      lastPlayedAt: '2026-12-25T00:03:00Z',
    };
    const playedNewer: QueueItem = {
      id: 'q-new',
      payload: { url: 'https://example.com/new.mp4', title: 'New' },
      addedAt: '2026-12-25T00:02:30Z',
      played: true,
      lastPlayedAt: '2026-12-25T00:09:00Z',
    };
    const items = [activePlayed, playedOlder, nextUnplayed, playedNewer];
    assert.equal(findNextUnplayedQueueItem(items, 'q-active')?.id, 'q-next');
    assert.equal(findNextUnplayedQueueItem([activePlayed, playedOlder], 'q-active'), null);

    const { upcoming, recentlyPlayed } = partitionQueueItems(items, 'q-active');
    assert.deepEqual(
      upcoming.map((i) => i.id),
      ['q-active', 'q-next'],
    );
    assert.deepEqual(
      recentlyPlayed.map((i) => i.id),
      ['q-new', 'q-old'],
    );
  });

  it('ignores generic placeholder titles and formats file, Stremio, and YouTube fallbacks cleanly', () => {
    const makeItem = (
      url: string,
      overrides: Partial<QueueItem['payload']> = {},
      thumbnailUrl?: string | null,
    ): QueueItem => ({
      id: 'q-test',
      payload: { url, ...overrides },
      addedAt: '2026-12-27T00:00:00Z',
      played: false,
      ...(thumbnailUrl !== undefined ? { thumbnailUrl } : {}),
    });

    for (const placeholder of [
      'YouTube',
      'twitch',
      'VIMEO',
      'Stremio',
      'Stremio - Freedom to Stream',
      'Freedom to Stream',
      'Untitled',
      'watch',
      'Video',
      'New Tab',
      'loading...',
      'Home',
      'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
      'http://example.com/v.mp4',
      'file:///C:/Movies/Test.mkv',
      'www.youtube.com/watch?v=dQw4w9WgXcQ',
    ]) {
      assert.equal(
        formatQueueItemTitle(
          makeItem('https://www.youtube.com/watch?v=dQw4w9WgXcQ', { title: placeholder }),
        ),
        'YouTube · dQw4w9WgXcQ',
        `expected placeholder "${placeholder}" to be replaced`,
      );
    }

    assert.equal(
      formatQueueItemTitle(makeItem('https://www.youtube.com/shorts/dQw4w9WgXcQ')),
      'YouTube · dQw4w9WgXcQ',
    );
    assert.equal(
      formatQueueItemTitle(makeItem('https://youtu.be/dQw4w9WgXcQ')),
      'YouTube · dQw4w9WgXcQ',
    );
    assert.equal(
      formatQueueItemTitle(makeItem('https://www.youtube.com/watch?v=short')),
      'YouTube video',
    );

    assert.equal(
      formatQueueItemTitle(
        makeItem('http://127.0.0.1:11470/abcdef/0', {
          title: '0',
          imdbId: 'tt0903747',
          season: 1,
          episode: 2,
          mediaType: 'series',
        }),
      ),
      'tt0903747 · S01E02',
    );
    assert.equal(
      formatQueueItemTitle(
        makeItem('http://127.0.0.1:11470/abcdef/0', {
          title: '0',
          imdbId: 'tt15239678',
          mediaType: 'movie',
        }),
      ),
      'tt15239678',
    );
    // Bare numeric file index on local Stremio URL without imdbId still ignored.
    assert.equal(
      formatQueueItemTitle(makeItem('http://127.0.0.1:11470/abcdef/0', { title: '0' })),
      '0 · 127.0.0.1',
    );
    // Legitimate numeric film title preserved on non-Stremio HTTP URL.
    assert.equal(
      formatQueueItemTitle(makeItem('https://cdn.example.com/films/1917.mkv', { title: '1917' })),
      '1917',
    );

    assert.equal(
      formatQueueItemTitle(makeItem('file:///C:/Movies/My%20Film%20%282024%29.mkv')),
      'My Film (2024)',
    );
    assert.equal(
      formatQueueItemTitle(makeItem('file:///C:/Movies/100%25%20Real.mp4')),
      '100% Real',
    );
    assert.equal(
      formatQueueItemTitle(makeItem('file:///C:/Movies/bad%ZZname.mkv')),
      'bad%ZZname',
    );
  });

  it('derives deterministic fallback and Stremio backdrop thumbnail URLs safely', () => {
    assert.equal(
      deriveFallbackQueueThumbnailUrl({
        thumbnailUrl: 'https://cdn.example.com/custom.jpg',
        payload: { url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ' },
      }),
      'https://cdn.example.com/custom.jpg',
    );
    // Invalid stored thumbnailUrl falls back to deterministic derivation.
    assert.equal(
      deriveFallbackQueueThumbnailUrl({
        thumbnailUrl: 'data:image/png;base64,abc',
        payload: { url: 'https://youtu.be/dQw4w9WgXcQ' },
      }),
      'https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg',
    );
    assert.equal(
      deriveFallbackQueueThumbnailUrl({
        thumbnailUrl: 'javascript:alert(1)',
        payload: { url: 'https://www.youtube.com/shorts/dQw4w9WgXcQ' },
      }),
      'https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg',
    );
    assert.equal(
      deriveFallbackQueueThumbnailUrl({
        payload: { url: 'https://www.youtube.com/embed/dQw4w9WgXcQ' },
      }),
      'https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg',
    );
    assert.equal(
      deriveFallbackQueueThumbnailUrl({
        payload: { url: 'https://www.youtube.com/shorts/feed' },
      }),
      null,
    );
    assert.equal(
      deriveFallbackQueueThumbnailUrl({
        payload: {
          url: 'http://127.0.0.1:11470/hash/0',
          imdbId: 'TT0903747',
          season: 2,
          episode: 7,
        },
      }),
      'https://episodes.metahub.space/tt0903747/2/7/w780.jpg',
    );
    assert.equal(
      deriveFallbackQueueThumbnailUrl({
        payload: {
          url: 'http://127.0.0.1:11470/hash/0',
          imdbId: 'tt15239678',
          mediaType: 'movie',
        },
      }),
      'https://images.metahub.space/background/medium/tt15239678/img',
    );
    assert.equal(
      deriveFallbackQueueThumbnailUrl({
        payload: { url: 'https://cdn.example.com/anime.mkv', imdbId: 'kitsu:12345', season: 1, episode: 5 },
      }),
      null,
    );
    assert.equal(
      deriveStremioBackdropFallbackUrl({
        payload: { url: 'http://127.0.0.1:11470/hash/0', imdbId: 'TT0903747', season: 1, episode: 1 },
      }),
      'https://images.metahub.space/background/medium/tt0903747/img',
    );
    assert.equal(
      deriveStremioBackdropFallbackUrl({
        payload: { url: 'https://cdn.example.com/movie.mkv', imdbId: 'tmdb:603' },
      }),
      null,
    );
  });
});
