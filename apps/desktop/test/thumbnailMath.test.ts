import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import type { ChapterInfo } from '@floatplay/protocol';
import {
  buildOnDemandThumbnailUrl,
  computeChapterDisplayList,
  computeClampedPreviewLeftPx,
  computeStoryboardCell,
  findAdjacentChapter,
  quantizeThumbnailBucket,
  resolvePreviewFrameTier,
  type StoryboardSpec,
  type ThumbnailMetadata,
} from '../src/lib/thumbnailMath.ts';

const SAMPLE_SPEC: StoryboardSpec = {
  tileWidth: 160,
  tileHeight: 90,
  cols: 5,
  rows: 5,
  intervalSec: 5,
  frameCount: 32,
  sheetUrls: [
    'https://i.ytimg.com/sb/abc/storyboard3_L2/M0.jpg?sigh=1',
    'https://i.ytimg.com/sb/abc/storyboard3_L2/M1.jpg?sigh=1',
  ],
};

const CHAPTERS: ChapterInfo[] = [
  { index: 0, title: 'Intro', startSec: 0, endSec: 60 },
  { index: 1, title: 'Deep Dive', startSec: 60, endSec: 240 },
  { index: 2, title: 'Outro', startSec: 240 },
];

describe('thumbnailMath', () => {
  it('collapses preview frame on ultra-small 320x180 windows and scales responsively', () => {
    assert.deepEqual(resolvePreviewFrameTier(320, 180), {
      visible: false,
      maxWidth: 0,
      maxHeight: 0,
      compact: true,
    });
    assert.equal(resolvePreviewFrameTier(339, 250).visible, false);
    assert.equal(resolvePreviewFrameTier(400, 219).visible, false);
    assert.deepEqual(resolvePreviewFrameTier(400, 240), {
      visible: true,
      maxWidth: 120,
      maxHeight: 68,
      compact: true,
    });
    assert.deepEqual(resolvePreviewFrameTier(480, 270), {
      visible: true,
      maxWidth: 160,
      maxHeight: 90,
      compact: false,
    });
  });

  it('computes exact storyboard sheet index, row/col offset, and auto-height backgroundSize', () => {
    const first = computeStoryboardCell(SAMPLE_SPEC, 0, 160, 90);
    assert.ok(first);
    assert.equal(first.sheetIndex, 0);
    assert.equal(first.frameIndex, 0);
    assert.equal(first.col, 0);
    assert.equal(first.row, 0);
    assert.equal(first.displayWidth, 160);
    assert.equal(first.displayHeight, 90);
    assert.equal(first.backgroundSize, '800px auto');
    assert.equal(first.backgroundPosition, '0px 0px');

    // Frame index 27 (135s / 5s) -> sheet 1, indexInSheet 2 -> col 2, row 0.
    const secondSheet = computeStoryboardCell(SAMPLE_SPEC, 136, 120, 68);
    assert.ok(secondSheet);
    assert.equal(secondSheet.sheetIndex, 1);
    assert.equal(secondSheet.frameIndex, 27);
    assert.equal(secondSheet.col, 2);
    assert.equal(secondSheet.row, 0);
    assert.equal(secondSheet.displayWidth, 120);
    assert.equal(secondSheet.displayHeight, 68);
    assert.equal(secondSheet.backgroundSize, '600px auto');
    assert.equal(secondSheet.backgroundPosition, '-240px 0px');

    // Clamps beyond frameCount - 1 (frame 31 -> sheet 1, indexInSheet 6 -> col 1, row 1).
    const clampedEnd = computeStoryboardCell(SAMPLE_SPEC, 9999, 160, 90);
    assert.ok(clampedEnd);
    assert.equal(clampedEnd.frameIndex, 31);
    assert.equal(clampedEnd.col, 1);
    assert.equal(clampedEnd.row, 1);
    assert.equal(clampedEnd.backgroundPosition, '-160px -90px');

    assert.equal(computeStoryboardCell(null, 10, 160, 90), null);
    assert.equal(
      computeStoryboardCell({ ...SAMPLE_SPEC, sheetUrls: [] }, 10, 160, 90),
      null,
    );

    // Rejects non-http(s) schemes, credentials, CR/LF, and malformed URLs.
    for (const unsafeUrl of [
      'javascript:alert(1)',
      'data:image/svg+xml,<svg/>',
      'file:///etc/passwd',
      'https://user:pass@i.ytimg.com/sb/abc/M0.jpg',
      'https://i.ytimg.com/sb/abc/M0.jpg\r\nbackground:red',
      'not a valid url',
    ]) {
      assert.equal(
        computeStoryboardCell({ ...SAMPLE_SPEC, sheetUrls: [unsafeUrl] }, 0, 160, 90),
        null,
        `expected unsafe storyboard URL rejected: ${unsafeUrl}`,
      );
    }

    // Accepts http/https and preserves `$` in YouTube sigh parameters.
    const normalized = computeStoryboardCell(
      {
        ...SAMPLE_SPEC,
        sheetUrls: [' https://i.ytimg.com/sb/abc/M0.jpg?sqp=x&sigh=rs$S2 '],
      },
      0,
      160,
      90,
    );
    assert.equal(
      normalized?.sheetUrl,
      'https://i.ytimg.com/sb/abc/M0.jpg?sqp=x&sigh=rs$S2',
    );
  });

  it('quantizes buckets cleanly and builds only loopback thumbnail URLs', () => {
    assert.equal(quantizeThumbnailBucket(-2, 120, 5), 0);
    assert.equal(quantizeThumbnailBucket(4.9, 120, 5), 0);
    assert.equal(quantizeThumbnailBucket(5.0, 120, 5), 5);
    assert.equal(quantizeThumbnailBucket(119.8, 120, 5), 115);
    assert.equal(quantizeThumbnailBucket(500, 120, 5), 115);

    assert.equal(
      buildOnDemandThumbnailUrl('http://127.0.0.1:21470/v1/thumbnails/abc123', 25),
      'http://127.0.0.1:21470/v1/thumbnails/abc123?t=25',
    );
    assert.equal(
      buildOnDemandThumbnailUrl('https://evil.example/v1/thumbnails/abc123', 25),
      null,
    );
    assert.equal(
      buildOnDemandThumbnailUrl('http://127.0.0.1:21470/v1/state', 25),
      null,
    );
  });

  it('clamps preview card center within track edges', () => {
    assert.equal(computeClampedPreviewLeftPx(0, 400, 168, 4), 88);
    assert.equal(computeClampedPreviewLeftPx(0.5, 400, 168, 4), 200);
    assert.equal(computeClampedPreviewLeftPx(1, 400, 168, 4), 312);
    // When track is narrower than card, centers gracefully.
    assert.equal(computeClampedPreviewLeftPx(0.1, 100, 168, 4), 50);
  });

  it('builds sorted chapter display list with active highlight and progress percentage', () => {
    const list = computeChapterDisplayList(CHAPTERS, 150, 300);
    assert.equal(list.length, 3);
    assert.equal(list[0]!.isActive, false);
    assert.equal(list[1]!.isActive, true);
    assert.equal(list[1]!.progressPct, 50);
    assert.equal(list[1]!.formattedStart, '1:00');
    assert.equal(list[1]!.formattedDuration, '3m');
    assert.equal(list[2]!.endSec, 300);
    assert.equal(list[2]!.durationSec, 60);
    assert.equal(list[2]!.formattedDuration, '1m');

    assert.equal(findAdjacentChapter(CHAPTERS, 150, 'next')?.index, 2);
    assert.equal(findAdjacentChapter(CHAPTERS, 260, 'next'), null);
    assert.equal(findAdjacentChapter(CHAPTERS, 61, 'prev')?.index, 0);
    assert.equal(findAdjacentChapter(CHAPTERS, 75, 'prev')?.index, 1);
  });

  it('re-exports ThumbnailMetadata matching @floatplay/protocol nullable fields', () => {
    const meta: ThumbnailMetadata = {
      kind: 'none',
      mediaSeq: 1,
      storyboard: null,
      endpointUrl: null,
      bucketSec: null,
      width: null,
      height: null,
    };
    assert.equal(meta.kind, 'none');
    assert.equal(meta.storyboard, null);
    assert.equal(meta.endpointUrl, null);
  });
});
