import type {
  AbLoopState,
  Bookmark,
  ChapterInfo,
  SkipSegment,
  SkipSegmentCategory,
} from '@floatplay/protocol';

export interface SkipCategoryVisual {
  label: string;
  hexColor: string;
  barClass: string;
  badgeClass: string;
}

export interface TimelineSegmentRect {
  id: string;
  startSec: number;
  endSec: number;
  leftPct: number;
  widthPct: number;
  category: SkipSegmentCategory;
  source: SkipSegment['source'];
  label: string;
  visual: SkipCategoryVisual;
}

export interface TimelineChapterDivider {
  index: number;
  title: string;
  startSec: number;
  leftPct: number;
}

export interface TimelineBookmarkMarker {
  id: string;
  label: string;
  timeSec: number;
  leftPct: number;
}

export interface TimelineAbBand {
  aPct: number | null;
  bPct: number | null;
  bandLeftPct: number | null;
  bandWidthPct: number | null;
  enabled: boolean;
}

export interface TimelineHoverInfo {
  timeSec: number;
  formattedTime: string;
  percent: number;
  chapter: ChapterInfo | null;
  segment: SkipSegment | null;
  bookmark: Bookmark | null;
}

const DEFAULT_VISUAL: SkipCategoryVisual = {
  label: 'Segment',
  hexColor: '#38bdf8',
  barClass: 'bg-sky-400/80',
  badgeClass: 'bg-sky-500/20 text-sky-200 border-sky-400/30',
};

const CATEGORY_VISUALS: Record<SkipSegmentCategory, SkipCategoryVisual> = {
  sponsor: {
    label: 'Sponsor',
    hexColor: '#22c55e',
    barClass: 'bg-emerald-400/85',
    badgeClass: 'bg-emerald-500/20 text-emerald-200 border-emerald-400/35',
  },
  selfpromo: {
    label: 'Self-Promo',
    hexColor: '#eab308',
    barClass: 'bg-yellow-400/85',
    badgeClass: 'bg-yellow-500/20 text-yellow-200 border-yellow-400/35',
  },
  interaction: {
    label: 'Interaction',
    hexColor: '#a855f7',
    barClass: 'bg-purple-400/85',
    badgeClass: 'bg-purple-500/20 text-purple-200 border-purple-400/35',
  },
  intro: {
    label: 'Intro',
    hexColor: '#06b6d4',
    barClass: 'bg-cyan-400/85',
    badgeClass: 'bg-cyan-500/20 text-cyan-200 border-cyan-400/35',
  },
  op: {
    label: 'Opening',
    hexColor: '#06b6d4',
    barClass: 'bg-cyan-400/85',
    badgeClass: 'bg-cyan-500/20 text-cyan-200 border-cyan-400/35',
  },
  ed: {
    label: 'Ending',
    hexColor: '#6366f1',
    barClass: 'bg-indigo-400/85',
    badgeClass: 'bg-indigo-500/20 text-indigo-200 border-indigo-400/35',
  },
  outro: {
    label: 'Outro',
    hexColor: '#6366f1',
    barClass: 'bg-indigo-400/85',
    badgeClass: 'bg-indigo-500/20 text-indigo-200 border-indigo-400/35',
  },
  credits: {
    label: 'Credits',
    hexColor: '#818cf8',
    barClass: 'bg-indigo-300/80',
    badgeClass: 'bg-indigo-500/20 text-indigo-200 border-indigo-400/35',
  },
  recap: {
    label: 'Recap',
    hexColor: '#f97316',
    barClass: 'bg-orange-400/85',
    badgeClass: 'bg-orange-500/20 text-orange-200 border-orange-400/35',
  },
  preview: {
    label: 'Preview',
    hexColor: '#fb923c',
    barClass: 'bg-orange-300/85',
    badgeClass: 'bg-orange-500/20 text-orange-200 border-orange-400/35',
  },
  filler: {
    label: 'Filler',
    hexColor: '#ec4899',
    barClass: 'bg-pink-400/85',
    badgeClass: 'bg-pink-500/20 text-pink-200 border-pink-400/35',
  },
  music_offtopic: {
    label: 'Off-Topic',
    hexColor: '#f43f5e',
    barClass: 'bg-rose-400/85',
    badgeClass: 'bg-rose-500/20 text-rose-200 border-rose-400/35',
  },
  chapter: {
    label: 'Chapter',
    hexColor: '#38bdf8',
    barClass: 'bg-sky-400/80',
    badgeClass: 'bg-sky-500/20 text-sky-200 border-sky-400/30',
  },
};

export function getSkipCategoryVisual(category: SkipSegmentCategory): SkipCategoryVisual {
  return CATEGORY_VISUALS[category] ?? DEFAULT_VISUAL;
}

export function clampTime(timeSec: number, durationSec: number): number {
  if (!Number.isFinite(timeSec) || timeSec <= 0) {
    return 0;
  }
  if (!Number.isFinite(durationSec) || durationSec <= 0) {
    return timeSec;
  }
  return Math.min(durationSec, Math.max(0, timeSec));
}

export function timeToPercent(timeSec: number, durationSec: number): number {
  if (!Number.isFinite(durationSec) || durationSec <= 0 || !Number.isFinite(timeSec)) {
    return 0;
  }
  return Math.min(100, Math.max(0, (timeSec / durationSec) * 100));
}

export function percentToTime(ratio01: number, durationSec: number): number {
  if (!Number.isFinite(durationSec) || durationSec <= 0 || !Number.isFinite(ratio01)) {
    return 0;
  }
  const clamped = Math.min(1, Math.max(0, ratio01));
  return clamped * durationSec;
}

export function formatTimestamp(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) {
    return '0:00';
  }
  const total = Math.floor(seconds);
  const hrs = Math.floor(total / 3600);
  const mins = Math.floor((total % 3600) / 60);
  const secs = total % 60;
  const secStr = String(secs).padStart(2, '0');
  if (hrs > 0) {
    return `${hrs}:${String(mins).padStart(2, '0')}:${secStr}`;
  }
  return `${mins}:${secStr}`;
}

export function computeSegmentRects(
  segments: readonly SkipSegment[],
  durationSec: number,
): TimelineSegmentRect[] {
  if (!Number.isFinite(durationSec) || durationSec <= 0) {
    return [];
  }

  return segments
    .filter((seg) => Number.isFinite(seg.startSec) && Number.isFinite(seg.endSec))
    .map((seg) => {
      const startSec = clampTime(seg.startSec, durationSec);
      const endSec = clampTime(Math.max(startSec, seg.endSec), durationSec);
      const leftPct = timeToPercent(startSec, durationSec);
      const rightPct = timeToPercent(endSec, durationSec);
      const widthPct = Math.max(0.5, rightPct - leftPct);
      const visual = getSkipCategoryVisual(seg.category);
      return {
        id: seg.id,
        startSec,
        endSec,
        leftPct,
        widthPct: Math.min(100 - leftPct, widthPct),
        category: seg.category,
        source: seg.source,
        label: seg.label ?? visual.label,
        visual,
      };
    })
    .sort((a, b) => a.startSec - b.startSec);
}

export function computeChapterDividers(
  chapters: readonly ChapterInfo[],
  durationSec: number,
): TimelineChapterDivider[] {
  if (!Number.isFinite(durationSec) || durationSec <= 0) {
    return [];
  }

  return chapters
    .filter((ch) => Number.isFinite(ch.startSec) && ch.startSec > 0 && ch.startSec < durationSec)
    .map((ch) => ({
      index: ch.index,
      title: ch.title,
      startSec: ch.startSec,
      leftPct: timeToPercent(ch.startSec, durationSec),
    }))
    .sort((a, b) => a.startSec - b.startSec);
}

export function findChapterAtTime(
  chapters: readonly ChapterInfo[],
  timeSec: number,
): ChapterInfo | null {
  if (chapters.length === 0 || !Number.isFinite(timeSec)) {
    return null;
  }

  const sorted = [...chapters].sort((a, b) => a.startSec - b.startSec);
  let active: ChapterInfo | null = null;
  for (const ch of sorted) {
    if (ch.startSec <= timeSec) {
      if (ch.endSec === undefined || timeSec < ch.endSec) {
        active = ch;
      }
    } else {
      break;
    }
  }
  return active;
}

export function computeBookmarkMarkers(
  bookmarks: readonly Bookmark[],
  durationSec: number,
): TimelineBookmarkMarker[] {
  if (!Number.isFinite(durationSec) || durationSec <= 0) {
    return [];
  }

  return bookmarks
    .filter((bm) => Number.isFinite(bm.timeSec) && bm.timeSec >= 0)
    .map((bm) => ({
      id: bm.id,
      label: bm.label,
      timeSec: clampTime(bm.timeSec, durationSec),
      leftPct: timeToPercent(clampTime(bm.timeSec, durationSec), durationSec),
    }))
    .sort((a, b) => a.timeSec - b.timeSec);
}

export function computeAbLoopBand(
  abLoop: AbLoopState,
  durationSec: number,
): TimelineAbBand {
  if (!Number.isFinite(durationSec) || durationSec <= 0) {
    return {
      aPct: null,
      bPct: null,
      bandLeftPct: null,
      bandWidthPct: null,
      enabled: abLoop.enabled,
    };
  }

  const aPct = abLoop.aSec !== null ? timeToPercent(clampTime(abLoop.aSec, durationSec), durationSec) : null;
  const bPct = abLoop.bSec !== null ? timeToPercent(clampTime(abLoop.bSec, durationSec), durationSec) : null;

  if (aPct !== null && bPct !== null) {
    const left = Math.min(aPct, bPct);
    const width = Math.max(0, Math.abs(bPct - aPct));
    return {
      aPct,
      bPct,
      bandLeftPct: left,
      bandWidthPct: width,
      enabled: abLoop.enabled,
    };
  }

  return {
    aPct,
    bPct,
    bandLeftPct: null,
    bandWidthPct: null,
    enabled: abLoop.enabled,
  };
}

export function describeTimelineHover(
  ratio01: number,
  durationSec: number,
  chapters: readonly ChapterInfo[],
  segments: readonly SkipSegment[],
  bookmarks: readonly Bookmark[],
): TimelineHoverInfo {
  const clampedRatio = Math.min(1, Math.max(0, Number.isFinite(ratio01) ? ratio01 : 0));
  const timeSec = percentToTime(clampedRatio, durationSec);
  const percent = clampedRatio * 100;
  const chapter = findChapterAtTime(chapters, timeSec);
  const segment =
    segments.find((seg) => timeSec >= seg.startSec && timeSec <= seg.endSec) ?? null;

  const snapWindowSec = Math.max(1.5, durationSec * 0.015);
  let nearestBookmark: Bookmark | null = null;
  let bestDist = Infinity;
  for (const bm of bookmarks) {
    const dist = Math.abs(bm.timeSec - timeSec);
    if (dist <= snapWindowSec && dist < bestDist) {
      bestDist = dist;
      nearestBookmark = bm;
    }
  }

  return {
    timeSec,
    formattedTime: formatTimestamp(timeSec),
    percent,
    chapter,
    segment,
    bookmark: nearestBookmark,
  };
}
