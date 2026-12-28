import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import type { Bookmark, ChapterInfo, SkipSegment } from '@floatplay/protocol';
import {
  NEXT_EPISODE_COUNTDOWN_SEC,
  clampTime,
  computeAbLoopBand,
  computeBookmarkMarkers,
  computeChapterDividers,
  computeEndOfEpisodeLeadSec,
  computeSegmentRects,
  createSeekDragThrottler,
  describeTimelineHover,
  evaluateOverlayPrompts,
  findActiveSkipSegment,
  findChapterAtTime,
  formatSegmentDuration,
  formatSegmentSource,
  formatSkipButtonLabel,
  formatTimestamp,
  getSkipCategoryVisual,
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

  it('finds active skip segments, formats segment durations/sources, and provides border/pill visuals', () => {
    const withPoi: SkipSegment[] = [
      {
        id: 'seg-poi',
        startSec: 50,
        endSec: 50,
        category: 'interaction',
        source: 'sponsorblock',
        actionType: 'poi',
      },
      ...SEGMENTS,
    ];

    assert.equal(findActiveSkipSegment(withPoi, 50), null);
    assert.equal(findActiveSkipSegment(withPoi, 99.9), null);
    assert.equal(findActiveSkipSegment(withPoi, 100)?.id, 'seg-op');
    assert.equal(findActiveSkipSegment(withPoi, 189.9)?.id, 'seg-op');
    assert.equal(findActiveSkipSegment(withPoi, 190), null);
    assert.equal(findActiveSkipSegment(withPoi, 400)?.id, 'seg-sp');
    assert.equal(findActiveSkipSegment(withPoi, 460), null);
    assert.equal(findActiveSkipSegment(withPoi, Number.NaN), null);

    assert.equal(formatSegmentDuration(0, 45), '45s');
    assert.equal(formatSegmentDuration(90, 180), '1m 30s');
    assert.equal(formatSegmentDuration(60, 120), '1m');
    assert.equal(formatSegmentDuration(0, 3665), '1h 1m 5s');
    assert.equal(formatSegmentDuration(50, 20), '0s');
    assert.equal(formatSegmentDuration(Number.NaN, 10), '0s');

    assert.equal(formatSegmentSource('sponsorblock'), 'SponsorBlock');
    assert.equal(formatSegmentSource('aniskip'), 'AniSkip');
    assert.equal(formatSegmentSource('introdb'), 'IntroDB');
    assert.equal(formatSegmentSource('chapter'), 'Chapter');
    assert.equal(formatSegmentSource('manual'), 'Manual');

    for (const cat of ['sponsor', 'op', 'intro', 'ed', 'outro', 'selfpromo', 'recap', 'filler', 'interaction'] as const) {
      const visual = getSkipCategoryVisual(cat);
      assert.ok(visual.borderClass.length > 0);
      assert.ok(visual.pillClass.length > 0);
      assert.ok(visual.barClass.length > 0);
    }
  });

  it('evaluates floating Skip Intro and Next Episode overlay prompts cleanly', () => {
    assert.equal(NEXT_EPISODE_COUNTDOWN_SEC, 10);
    assert.equal(computeEndOfEpisodeLeadSec(20), 0);
    assert.equal(computeEndOfEpisodeLeadSec(180), 15);
    assert.equal(computeEndOfEpisodeLeadSec(2700), 45);

    const introSeg: SkipSegment = {
      id: 'idb:intro',
      startSec: 45,
      endSec: 105,
      category: 'intro',
      source: 'introdb',
      label: 'Intro',
    };
    const opSeg: SkipSegment = {
      id: 'ani:op',
      startSec: 90,
      endSec: 180,
      category: 'op',
      source: 'aniskip',
    };
    const recapSeg: SkipSegment = {
      id: 'idb:recap',
      startSec: 0,
      endSec: 30,
      category: 'recap',
      source: 'introdb',
    };
    const outroSeg: SkipSegment = {
      id: 'idb:outro',
      startSec: 1200,
      endSec: 1290,
      category: 'outro',
      source: 'introdb',
    };

    assert.equal(formatSkipButtonLabel(introSeg), 'Skip Intro');
    assert.equal(formatSkipButtonLabel(opSeg), 'Skip Opening');
    assert.equal(formatSkipButtonLabel(recapSeg), 'Skip Recap');
    assert.equal(formatSkipButtonLabel(outroSeg), 'Skip Credits');

    // Suppressed during idle, loading, or player fallback.
    const idleDecision = evaluateOverlayPrompts({
      timePosSec: 60,
      durationSec: 1300,
      segments: [introSeg, outroSeg],
      nextEpisodeAvailable: true,
      nextEpisodePromptEnabled: true,
      isIdle: true,
    });
    assert.equal(idleDecision.manualSkipSegment, null);
    assert.equal(idleDecision.showNextEpisodeCard, false);

    // Intro shows Skip Intro pill; hidden if dismissed or active undo toast shown.
    const introDecision = evaluateOverlayPrompts({
      timePosSec: 60,
      durationSec: 1300,
      segments: [introSeg, outroSeg],
      nextEpisodeAvailable: true,
      nextEpisodePromptEnabled: true,
    });
    assert.equal(introDecision.manualSkipSegment?.id, 'idb:intro');
    assert.equal(introDecision.manualSkipLabel, 'Skip Intro');
    assert.equal(introDecision.showNextEpisodeCard, false);

    const undoSuppressed = evaluateOverlayPrompts({
      timePosSec: 60,
      durationSec: 1300,
      segments: [introSeg],
      activeUndoToast: true,
      nextEpisodeAvailable: true,
      nextEpisodePromptEnabled: true,
    });
    assert.equal(undoSuppressed.manualSkipSegment, null);

    // Outro with short (<25s) post-credits prioritizes Next Episode and hides Skip Credits.
    const shortPostOutro = evaluateOverlayPrompts({
      timePosSec: 1215,
      durationSec: 1300,
      segments: [introSeg, outroSeg],
      nextEpisodeAvailable: true,
      nextEpisodePromptEnabled: true,
    });
    assert.equal(shortPostOutro.showNextEpisodeCard, true);
    assert.equal(shortPostOutro.nextEpisodeReason, 'outro');
    assert.equal(shortPostOutro.manualSkipSegment, null);

    // Outro with long (>=25s) post-credits keeps both Skip Credits and Next Episode visible.
    const longPostOutro = evaluateOverlayPrompts({
      timePosSec: 1215,
      durationSec: 1340,
      segments: [outroSeg],
      nextEpisodeAvailable: true,
      nextEpisodePromptEnabled: true,
    });
    assert.equal(longPostOutro.showNextEpisodeCard, true);
    assert.equal(longPostOutro.nextEpisodeReason, 'outro');
    assert.equal(longPostOutro.manualSkipLabel, 'Skip Credits');

    // Dismissing Next Episode (Watch Credits) suppresses card while restoring Skip Credits.
    const watchCredits = evaluateOverlayPrompts({
      timePosSec: 1215,
      durationSec: 1300,
      segments: [outroSeg],
      nextEpisodeAvailable: true,
      nextEpisodePromptEnabled: true,
      dismissedNextEpisode: true,
    });
    assert.equal(watchCredits.showNextEpisodeCard, false);
    assert.equal(watchCredits.manualSkipLabel, 'Skip Credits');

    // Without outro segments, end-window & eof trigger Next Episode cleanly.
    const endWindow = evaluateOverlayPrompts({
      timePosSec: 1265,
      durationSec: 1300,
      segments: [introSeg],
      nextEpisodeAvailable: true,
      nextEpisodePromptEnabled: true,
    });
    assert.equal(endWindow.showNextEpisodeCard, true);
    assert.equal(endWindow.nextEpisodeReason, 'end-window');

    const endWindowOvershoot = evaluateOverlayPrompts({
      timePosSec: 1300.08,
      durationSec: 1300,
      segments: [introSeg],
      nextEpisodeAvailable: true,
      nextEpisodePromptEnabled: true,
    });
    assert.equal(endWindowOvershoot.showNextEpisodeCard, true);
    assert.equal(endWindowOvershoot.nextEpisodeReason, 'end-window');

    const eofPrompt = evaluateOverlayPrompts({
      timePosSec: 18,
      durationSec: 18,
      segments: [],
      nextEpisodeAvailable: true,
      nextEpisodePromptEnabled: true,
      eofReached: true,
    });
    assert.equal(eofPrompt.showNextEpisodeCard, true);
    assert.equal(eofPrompt.nextEpisodeReason, 'eof');
  });

  it('prioritizes Up-Next Queue card over Stremio Next Episode and suppresses during live playback', () => {
    const outroSeg: SkipSegment = {
      id: 'idb:outro',
      startSec: 1200,
      endSec: 1290,
      category: 'outro',
      source: 'introdb',
    };
    const queueWins = evaluateOverlayPrompts({
      timePosSec: 1220,
      durationSec: 1300,
      segments: [outroSeg],
      nextQueueAvailable: true,
      nextEpisodeAvailable: true,
      nextEpisodePromptEnabled: true,
    });
    assert.equal(queueWins.showNextQueueCard, true);
    assert.equal(queueWins.nextQueueReason, 'outro');
    assert.equal(queueWins.showNextEpisodeCard, false);
    assert.equal(queueWins.nextEpisodeReason, null);
    assert.equal(queueWins.manualSkipSegment, null);

    // Dismissing queue falls back to Stremio Next Episode.
    const fallbackEp = evaluateOverlayPrompts({
      timePosSec: 1220,
      durationSec: 1300,
      segments: [outroSeg],
      nextQueueAvailable: true,
      dismissedNextQueue: true,
      nextEpisodeAvailable: true,
      nextEpisodePromptEnabled: true,
    });
    assert.equal(fallbackEp.showNextQueueCard, false);
    assert.equal(fallbackEp.showNextEpisodeCard, true);
    assert.equal(fallbackEp.nextEpisodeReason, 'outro');

    // Live streams suppress both queue and next-episode cards.
    const live = evaluateOverlayPrompts({
      timePosSec: 1290,
      durationSec: 1300,
      segments: [],
      nextQueueAvailable: true,
      nextEpisodeAvailable: true,
      nextEpisodePromptEnabled: true,
      eofReached: true,
      isLive: true,
    });
    assert.equal(live.showNextQueueCard, false);
    assert.equal(live.showNextEpisodeCard, false);
  });

  it('throttles local drag seeks and defers remote drag seeks until commit', () => {
    const remoteEmits: number[] = [];
    const remote = createSeekDragThrottler({
      isRemote: true,
      onEmit: (sec) => remoteEmits.push(sec),
    });
    remote.start(10);
    for (let i = 1; i <= 50; i += 1) {
      remote.move(10 + i * 2);
    }
    assert.deepEqual(remoteEmits, []);
    remote.commit(110);
    assert.deepEqual(remoteEmits, [110]);

    // Local throttler emits leading + coalesced trailing seek.
    let nowMs = 0;
    const timers: Array<{ fn: () => void; id: number }> = [];
    let nextTimerId = 1;
    const localEmits: number[] = [];
    const local = createSeekDragThrottler({
      isRemote: false,
      intervalMs: 100,
      now: () => nowMs,
      onEmit: (sec) => localEmits.push(sec),
      schedule: (fn) => {
        const id = nextTimerId++;
        timers.push({ fn, id });
        return id as unknown as ReturnType<typeof setTimeout>;
      },
      cancel: (h) => {
        const idx = timers.findIndex((t) => t.id === (h as unknown as number));
        if (idx >= 0) timers.splice(idx, 1);
      },
    });
    local.start(5);
    assert.deepEqual(localEmits, [5]);
    nowMs = 20;
    local.move(25);
    nowMs = 40;
    local.move(45);
    assert.deepEqual(localEmits, [5]);
    assert.equal(timers.length, 1);
    nowMs = 100;
    timers.shift()?.fn();
    assert.deepEqual(localEmits, [5, 45]);
    local.commit(45);
    assert.deepEqual(localEmits, [5, 45]);
    local.commit(60);
    assert.deepEqual(localEmits, [5, 45, 60]);
  });
});
