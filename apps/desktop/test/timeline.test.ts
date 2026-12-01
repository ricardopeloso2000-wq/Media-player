import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import type { Bookmark, ChapterInfo, SkipSegment } from '@floatplay/protocol';
import {
  clampTime,
  computeAbLoopBand,
  computeBookmarkMarkers,
  computeChapterDividers,
  computeSegmentRects,
  describeTimelineHover,
  findChapterAtTime,
  formatTimestamp,
  percentToTime,
  timeToPercent,
} from '../src/lib/timeline.ts';

const CHAPTERS: ChapterInfo[] = [
  { index: 0, title: 'Cold Open', startSec: 0, endSec: 100 },
  { index: 1, title: 'Opening', startSec: 100, endSec: 200 },
  { index: 2, title: 'Main Episode', startSec: 200, endSec: 1000 },
];

const SEGMENTS: SkipSegment[] = [
  {
    id: 'seg-op',
    startSec: 100,
    endSec: 190,
    category: 'op',
    source: 'aniskip',
    label: 'Opening',
  },
  {
    id: 'seg-sp',
    startSec: 400,
    endSec: 460,
    category: 'sponsor',
    source: 'sponsorblock',
  },
];

const BOOKMARKS: Bookmark[] = [
  {
    id: 'bm-1',
    mediaKey: 'tt123',
    timeSec: 500,
    label: 'Big reveal',
    createdAt: '2026-11-30T00:00:00Z',
  },
];

describe('TimelineScrubber math helpers', () => {
  it('formats timestamps and converts between seconds and percentages', () => {
    assert.equal(formatTimestamp(0), '0:00');
    assert.equal(formatTimestamp(65), '1:05');
    assert.equal(formatTimestamp(3661), '1:01:01');
    assert.equal(formatTimestamp(-5), '0:00');
    assert.equal(formatTimestamp(Number.NaN), '0:00');

    assert.equal(clampTime(1500, 1000), 1000);
    assert.equal(clampTime(-10, 1000), 0);
    assert.equal(timeToPercent(250, 1000), 25);
    assert.equal(percentToTime(0.5, 1000), 500);
  });

  it('computes segment rects with category colors and chapter dividers', () => {
    const rects = computeSegmentRects(SEGMENTS, 1000);
    assert.equal(rects.length, 2);
    assert.equal(rects[0]?.leftPct, 10);
    assert.equal(rects[0]?.widthPct, 9);
    assert.equal(rects[0]?.visual.hexColor, '#06b6d4');
    assert.equal(rects[1]?.leftPct, 40);
    assert.equal(rects[1]?.visual.hexColor, '#22c55e');

    const dividers = computeChapterDividers(CHAPTERS, 1000);
    assert.equal(dividers.length, 2); // 0s start excluded
    assert.equal(dividers[0]?.leftPct, 10);
    assert.equal(dividers[1]?.leftPct, 20);
    assert.equal(findChapterAtTime(CHAPTERS, 150)?.title, 'Opening');
    assert.equal(findChapterAtTime(CHAPTERS, 250)?.title, 'Main Episode');
  });

  it('computes A-B loop bands, bookmark pins, and hover descriptions', () => {
    const band = computeAbLoopBand(
      { aSec: 200, bSec: 600, enabled: true },
      1000,
    );
    assert.deepEqual(band, {
      aPct: 20,
      bPct: 60,
      bandLeftPct: 20,
      bandWidthPct: 40,
      enabled: true,
    });

    const markers = computeBookmarkMarkers(BOOKMARKS, 1000);
    assert.equal(markers[0]?.leftPct, 50);

    const hoverOnOp = describeTimelineHover(0.15, 1000, CHAPTERS, SEGMENTS, BOOKMARKS);
    assert.equal(hoverOnOp.formattedTime, '2:30');
    assert.equal(hoverOnOp.chapter?.title, 'Opening');
    assert.equal(hoverOnOp.segment?.id, 'seg-op');
    assert.equal(hoverOnOp.bookmark, null);

    const hoverNearBm = describeTimelineHover(0.502, 1000, CHAPTERS, SEGMENTS, BOOKMARKS);
    assert.equal(hoverNearBm.bookmark?.id, 'bm-1');
  });
});
