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
  borderClass: string;
  pillClass: string;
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
  barClass: 'bg-sky-400',
  badgeClass: 'bg-sky-500/25 text-sky-100 border-sky-400/45',
  borderClass: 'border-x border-zinc-950/90 ring-1 ring-sky-200/70',
  pillClass: 'border-sky-400/50 bg-sky-950/92 text-sky-100',
};

const CATEGORY_VISUALS: Record<SkipSegmentCategory, SkipCategoryVisual> = {
  sponsor: {
    label: 'Sponsor',
    hexColor: '#22c55e',
    barClass: 'bg-emerald-400',
    badgeClass: 'bg-emerald-500/25 text-emerald-100 border-emerald-400/45',
    borderClass: 'border-x border-zinc-950/90 ring-1 ring-emerald-200/70',
    pillClass: 'border-emerald-400/50 bg-emerald-950/92 text-emerald-100',
  },
  selfpromo: {
    label: 'Self-Promo',
    hexColor: '#eab308',
    barClass: 'bg-yellow-400',
    badgeClass: 'bg-yellow-500/25 text-yellow-100 border-yellow-400/45',
    borderClass: 'border-x border-zinc-950/90 ring-1 ring-yellow-200/70',
    pillClass: 'border-yellow-400/50 bg-yellow-950/92 text-yellow-100',
  },
  interaction: {
    label: 'Interaction',
    hexColor: '#a855f7',
    barClass: 'bg-purple-400',
    badgeClass: 'bg-purple-500/25 text-purple-100 border-purple-400/45',
    borderClass: 'border-x border-zinc-950/90 ring-1 ring-purple-200/70',
    pillClass: 'border-purple-400/50 bg-purple-950/92 text-purple-100',
  },
  intro: {
    label: 'Intro',
    hexColor: '#06b6d4',
    barClass: 'bg-teal-300',
    badgeClass: 'bg-cyan-500/25 text-cyan-100 border-amber-300/60',
    borderClass: 'border-x border-amber-300 ring-1 ring-amber-300/80',
    pillClass: 'border-cyan-400/55 bg-cyan-950/92 text-cyan-100',
  },
  op: {
    label: 'Opening',
    hexColor: '#06b6d4',
    barClass: 'bg-teal-300',
    badgeClass: 'bg-cyan-500/25 text-cyan-100 border-amber-300/60',
    borderClass: 'border-x border-amber-300 ring-1 ring-amber-300/80',
    pillClass: 'border-cyan-400/55 bg-cyan-950/92 text-cyan-100',
  },
  ed: {
    label: 'Ending',
    hexColor: '#6366f1',
    barClass: 'bg-indigo-400',
    badgeClass: 'bg-indigo-500/25 text-indigo-100 border-indigo-400/45',
    borderClass: 'border-x border-zinc-950/90 ring-1 ring-indigo-200/70',
    pillClass: 'border-indigo-400/50 bg-indigo-950/92 text-indigo-100',
  },
  outro: {
    label: 'Outro',
    hexColor: '#6366f1',
    barClass: 'bg-indigo-400',
    badgeClass: 'bg-indigo-500/25 text-indigo-100 border-indigo-400/45',
    borderClass: 'border-x border-zinc-950/90 ring-1 ring-indigo-200/70',
    pillClass: 'border-indigo-400/50 bg-indigo-950/92 text-indigo-100',
  },
  credits: {
    label: 'Credits',
    hexColor: '#818cf8',
    barClass: 'bg-indigo-300',
    badgeClass: 'bg-indigo-500/25 text-indigo-100 border-indigo-300/45',
    borderClass: 'border-x border-zinc-950/90 ring-1 ring-indigo-200/70',
    pillClass: 'border-indigo-300/50 bg-indigo-950/92 text-indigo-100',
  },
  recap: {
    label: 'Recap',
    hexColor: '#f97316',
    barClass: 'bg-orange-400',
    badgeClass: 'bg-orange-500/25 text-orange-100 border-orange-400/45',
    borderClass: 'border-x border-zinc-950/90 ring-1 ring-orange-200/70',
    pillClass: 'border-orange-400/50 bg-orange-950/92 text-orange-100',
  },
  preview: {
    label: 'Preview',
    hexColor: '#fb923c',
    barClass: 'bg-orange-300',
    badgeClass: 'bg-orange-500/25 text-orange-100 border-orange-300/45',
    borderClass: 'border-x border-zinc-950/90 ring-1 ring-orange-200/70',
    pillClass: 'border-orange-300/50 bg-orange-950/92 text-orange-100',
  },
  filler: {
    label: 'Filler',
    hexColor: '#ec4899',
    barClass: 'bg-pink-400',
    badgeClass: 'bg-pink-500/25 text-pink-100 border-pink-400/45',
    borderClass: 'border-x border-zinc-950/90 ring-1 ring-pink-200/70',
    pillClass: 'border-pink-400/50 bg-pink-950/92 text-pink-100',
  },
  music_offtopic: {
    label: 'Off-Topic',
    hexColor: '#f43f5e',
    barClass: 'bg-rose-400',
    badgeClass: 'bg-rose-500/25 text-rose-100 border-rose-400/45',
    borderClass: 'border-x border-zinc-950/90 ring-1 ring-rose-200/70',
    pillClass: 'border-rose-400/50 bg-rose-950/92 text-rose-100',
  },
  chapter: {
    label: 'Chapter',
    hexColor: '#38bdf8',
    barClass: 'bg-sky-400',
    badgeClass: 'bg-sky-500/25 text-sky-100 border-sky-400/45',
    borderClass: 'border-x border-zinc-950/90 ring-1 ring-sky-200/70',
    pillClass: 'border-sky-400/50 bg-sky-950/92 text-sky-100',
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

export function formatSegmentDuration(startSec: number, endSec: number): string {
  if (!Number.isFinite(startSec) || !Number.isFinite(endSec)) {
    return '0s';
  }
  const totalSec = Math.max(0, Math.round(endSec - startSec));
  if (totalSec < 60) {
    return `${totalSec}s`;
  }
  const hrs = Math.floor(totalSec / 3600);
  const mins = Math.floor((totalSec % 3600) / 60);
  const secs = totalSec % 60;
  if (hrs > 0) {
    return secs > 0
      ? `${hrs}h ${mins}m ${secs}s`
      : mins > 0
        ? `${hrs}h ${mins}m`
        : `${hrs}h`;
  }
  return secs > 0 ? `${mins}m ${secs}s` : `${mins}m`;
}

export const NEXT_EPISODE_COUNTDOWN_SEC = 10;

export function formatSegmentSource(source: SkipSegment['source']): string {
  switch (source) {
    case 'sponsorblock':
      return 'SponsorBlock';
    case 'aniskip':
      return 'AniSkip';
    case 'introdb':
      return 'IntroDB';
    case 'chapter':
      return 'Chapter';
    case 'manual':
      return 'Manual';
    default:
      return source;
  }
}

export function isIntroSkipCategory(category: SkipSegment['category']): boolean {
  return category === 'intro' || category === 'op' || category === 'recap';
}

export function isOutroSkipCategory(category: SkipSegment['category']): boolean {
  return category === 'outro' || category === 'ed' || category === 'credits';
}

export function formatSkipButtonLabel(segment: SkipSegment): string {
  switch (segment.category) {
    case 'recap':
      return 'Skip Recap';
    case 'op':
      return 'Skip Opening';
    case 'intro':
      return 'Skip Intro';
    case 'sponsor':
      return 'Skip Sponsor';
    case 'selfpromo':
      return 'Skip Self-Promo';
    case 'outro':
    case 'credits':
      return 'Skip Credits';
    case 'ed':
      return 'Skip Ending';
    case 'preview':
      return 'Skip Preview';
    case 'filler':
      return 'Skip Filler';
    default: {
      const custom = segment.label?.trim();
      return custom ? `Skip ${custom}` : 'Skip Segment';
    }
  }
}

export function computeEndOfEpisodeLeadSec(durationSec: number): number {
  if (!Number.isFinite(durationSec) || durationSec < 30) {
    return 0;
  }
  return Math.min(45, Math.max(15, Math.round(durationSec * 0.06)));
}

export interface OverlayPromptInput {
  timePosSec: number;
  durationSec: number;
  segments: readonly SkipSegment[];
  skippedSegmentIds?: ReadonlySet<string>;
  activeUndoToast?: boolean;
  dismissedSegmentId?: string | null;
  nextQueueAvailable?: boolean;
  dismissedNextQueue?: boolean;
  nextEpisodeAvailable: boolean;
  nextEpisodePromptEnabled: boolean;
  dismissedNextEpisode?: boolean;
  eofReached?: boolean;
  isIdle?: boolean;
  isLoading?: boolean;
  isLive?: boolean;
  hasPlayerFallback?: boolean;
}

export type NextEpisodeTriggerReason = 'outro' | 'end-window' | 'eof';

export interface OverlayPromptDecision {
  manualSkipSegment: SkipSegment | null;
  manualSkipLabel: string | null;
  showNextQueueCard: boolean;
  nextQueueReason: NextEpisodeTriggerReason | null;
  showNextEpisodeCard: boolean;
  nextEpisodeReason: NextEpisodeTriggerReason | null;
  outroPostCreditsSec: number;
}

export function evaluateOverlayPrompts(input: OverlayPromptInput): OverlayPromptDecision {
  if (input.isIdle || input.isLoading || input.hasPlayerFallback) {
    return {
      manualSkipSegment: null,
      manualSkipLabel: null,
      showNextQueueCard: false,
      nextQueueReason: null,
      showNextEpisodeCard: false,
      nextEpisodeReason: null,
      outroPostCreditsSec: 0,
    };
  }

  const timePosSec = Number.isFinite(input.timePosSec) ? input.timePosSec : 0;
  const durationSec = Number.isFinite(input.durationSec) ? input.durationSec : 0;

  const eligibleSegments = input.segments.filter(
    (seg) =>
      !input.skippedSegmentIds?.has(seg.id) &&
      seg.id !== input.dismissedSegmentId,
  );
  const rawActive = input.activeUndoToast
    ? null
    : findActiveSkipSegment(eligibleSegments, timePosSec);

  const activeOutro =
    input.segments.find(
      (seg) =>
        isOutroSkipCategory(seg.category) &&
        Number.isFinite(seg.startSec) &&
        Number.isFinite(seg.endSec) &&
        seg.endSec > seg.startSec &&
        seg.actionType !== 'poi' &&
        timePosSec >= seg.startSec &&
        timePosSec < seg.endSec,
    ) ?? null;

  const outroPostCreditsSec =
    activeOutro && durationSec > activeOutro.endSec
      ? Math.max(0, durationSec - activeOutro.endSec)
      : 0;

  const detectTriggerReason = (): NextEpisodeTriggerReason | null => {
    if (activeOutro) return 'outro';
    if (input.eofReached) return 'eof';
    const leadSec = computeEndOfEpisodeLeadSec(durationSec);
    const remainingSec = durationSec - timePosSec;
    if (leadSec > 0 && remainingSec <= leadSec) return 'end-window';
    return null;
  };

  const triggerReason = input.isLive ? null : detectTriggerReason();
  const canShowNextQueue =
    Boolean(input.nextQueueAvailable) &&
    !input.dismissedNextQueue &&
    !input.isLive;
  const canShowNextEpisode =
    input.nextEpisodeAvailable &&
    input.nextEpisodePromptEnabled &&
    !input.dismissedNextEpisode &&
    !input.isLive;

  let showNextQueueCard = false;
  let nextQueueReason: NextEpisodeTriggerReason | null = null;
  let showNextEpisodeCard = false;
  let nextEpisodeReason: NextEpisodeTriggerReason | null = null;
  let manualSkipSegment: SkipSegment | null = rawActive;

  // Precedence: Up-Next Queue > Stremio Next Episode.
  if (triggerReason && canShowNextQueue) {
    showNextQueueCard = true;
    nextQueueReason = triggerReason;
    if (triggerReason === 'eof') {
      manualSkipSegment = null;
    } else if (
      triggerReason === 'outro' &&
      rawActive &&
      isOutroSkipCategory(rawActive.category) &&
      outroPostCreditsSec < 25
    ) {
      manualSkipSegment = null;
    } else if (
      triggerReason === 'end-window' &&
      rawActive &&
      isOutroSkipCategory(rawActive.category)
    ) {
      manualSkipSegment = null;
    }
  } else if (triggerReason && canShowNextEpisode) {
    showNextEpisodeCard = true;
    nextEpisodeReason = triggerReason;
    if (triggerReason === 'eof') {
      manualSkipSegment = null;
    } else if (
      triggerReason === 'outro' &&
      rawActive &&
      isOutroSkipCategory(rawActive.category) &&
      outroPostCreditsSec < 25
    ) {
      manualSkipSegment = null;
    } else if (
      triggerReason === 'end-window' &&
      rawActive &&
      isOutroSkipCategory(rawActive.category)
    ) {
      manualSkipSegment = null;
    }
  }

  return {
    manualSkipSegment,
    manualSkipLabel: manualSkipSegment ? formatSkipButtonLabel(manualSkipSegment) : null,
    showNextQueueCard,
    nextQueueReason,
    showNextEpisodeCard,
    nextEpisodeReason,
    outroPostCreditsSec,
  };
}

export function findActiveSkipSegment(
  segments: readonly SkipSegment[],
  timeSec: number,
): SkipSegment | null {
  if (!Number.isFinite(timeSec) || segments.length === 0) {
    return null;
  }
  for (const seg of segments) {
    if (
      Number.isFinite(seg.startSec) &&
      Number.isFinite(seg.endSec) &&
      seg.endSec > seg.startSec &&
      seg.actionType !== 'poi' &&
      timeSec >= seg.startSec &&
      timeSec < seg.endSec
    ) {
      return seg;
    }
  }
  return null;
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

export interface SeekDragThrottlerOptions {
  isRemote: boolean;
  intervalMs?: number;
  onEmit: (timeSec: number) => void;
  now?: () => number;
  schedule?: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  cancel?: (handle: ReturnType<typeof setTimeout>) => void;
}

export interface SeekDragThrottler {
  start: (timeSec: number) => void;
  move: (timeSec: number) => void;
  commit: (timeSec: number) => void;
  cancel: () => void;
}

/**
 * Throttles/coalesces timeline drag seeks:
 * - Local streams emit leading + trailing seeks at `intervalMs` (~100ms).
 * - Remote HTTP/YouTube streams keep scrubbing local and commit only on pointer release.
 */
export function createSeekDragThrottler(
  options: SeekDragThrottlerOptions,
): SeekDragThrottler {
  const intervalMs = options.intervalMs ?? 100;
  const nowFn = options.now ?? (() => Date.now());
  const scheduleFn = options.schedule ?? ((fn, ms) => setTimeout(fn, ms));
  const cancelFn = options.cancel ?? ((h) => clearTimeout(h));

  let timer: ReturnType<typeof setTimeout> | null = null;
  let lastEmitAt = -Infinity;
  let lastEmittedSec: number | null = null;
  let pendingSec: number | null = null;

  const clearPendingTimer = () => {
    if (timer !== null) {
      cancelFn(timer);
      timer = null;
    }
  };

  const emitNow = (sec: number) => {
    lastEmitAt = nowFn();
    lastEmittedSec = sec;
    pendingSec = null;
    options.onEmit(sec);
  };

  return {
    start(timeSec: number) {
      clearPendingTimer();
      pendingSec = timeSec;
      lastEmittedSec = null;
      if (!options.isRemote) {
        emitNow(timeSec);
      }
    },
    move(timeSec: number) {
      pendingSec = timeSec;
      if (options.isRemote) {
        return;
      }
      const elapsed = nowFn() - lastEmitAt;
      if (elapsed >= intervalMs) {
        clearPendingTimer();
        emitNow(timeSec);
      } else if (timer === null) {
        timer = scheduleFn(() => {
          timer = null;
          if (pendingSec !== null) {
            emitNow(pendingSec);
          }
        }, Math.max(0, intervalMs - elapsed));
      }
    },
    commit(timeSec: number) {
      clearPendingTimer();
      const shouldEmit =
        lastEmittedSec === null || Math.abs(timeSec - lastEmittedSec) > 0.001;
      pendingSec = null;
      if (shouldEmit) {
        emitNow(timeSec);
      }
    },
    cancel() {
      clearPendingTimer();
      pendingSec = null;
      lastEmittedSec = null;
    },
  };
}
