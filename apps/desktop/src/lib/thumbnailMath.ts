import type { ChapterInfo } from '@floatplay/protocol';
import { formatSegmentDuration, formatTimestamp } from './timeline.ts';

/** Pre-expanded YouTube storyboard sprite-sheet metadata (mirrors Rust `StoryboardSpec`). */
export interface StoryboardSpec {
  tileWidth: number;
  tileHeight: number;
  cols: number;
  rows: number;
  intervalSec: number;
  frameCount: number;
  sheetUrls: string[];
}

export type ThumbnailSourceKind = 'none' | 'storyboard' | 'on_demand';

/** Thumbnail preview metadata pushed via Tauri IPC `floatplay://thumbnails`. */
export interface ThumbnailMetadata {
  kind: ThumbnailSourceKind;
  mediaSeq: number;
  storyboard?: StoryboardSpec;
  endpointUrl?: string;
  bucketSec?: number;
  width?: number;
  height?: number;
}

export interface PreviewFrameTier {
  visible: boolean;
  maxWidth: number;
  maxHeight: number;
  compact: boolean;
}

export interface StoryboardCellLayout {
  sheetUrl: string;
  sheetIndex: number;
  frameIndex: number;
  col: number;
  row: number;
  displayWidth: number;
  displayHeight: number;
  backgroundSize: string;
  backgroundPosition: string;
}

export interface ChapterDisplayItem {
  index: number;
  title: string;
  startSec: number;
  endSec: number | null;
  durationSec: number | null;
  formattedStart: string;
  formattedDuration: string | null;
  isActive: boolean;
  progressPct: number;
}

export const DEFAULT_THUMBNAIL_BUCKET_SEC = 5;
export const ON_DEMAND_DEBOUNCE_MS = 160;
export const CLIENT_THUMBNAIL_CACHE_MAX = 48;

/**
 * Determines preview frame visibility and max dimensions based on viewport size.
 * Ultra-small PiP windows (`< 340px` wide or `< 220px` tall, including `320×180`)
 * gracefully collapse to timestamp/chapter/segment tooltips only.
 */
export function resolvePreviewFrameTier(
  winWidth: number,
  winHeight: number,
): PreviewFrameTier {
  const w = Number.isFinite(winWidth) ? winWidth : 0;
  const h = Number.isFinite(winHeight) ? winHeight : 0;
  if (w < 340 || h < 220) {
    return { visible: false, maxWidth: 0, maxHeight: 0, compact: true };
  }
  if (w < 480 || h < 260) {
    return { visible: true, maxWidth: 120, maxHeight: 68, compact: true };
  }
  return { visible: true, maxWidth: 160, maxHeight: 90, compact: false };
}

/**
 * Maps a timeline timestamp to the exact cropped sprite cell inside a `StoryboardSpec`.
 * Uses `background-size: "<cols * displayW>px auto"` so shorter final mosaic sheets never stretch.
 */
export function computeStoryboardCell(
  spec: StoryboardSpec | null | undefined,
  timeSec: number,
  maxWidth: number,
  maxHeight: number,
): StoryboardCellLayout | null {
  if (
    !spec ||
    spec.tileWidth <= 0 ||
    spec.tileHeight <= 0 ||
    spec.cols <= 0 ||
    spec.rows <= 0 ||
    !Number.isFinite(spec.intervalSec) ||
    spec.intervalSec <= 0 ||
    spec.frameCount <= 0 ||
    spec.sheetUrls.length === 0 ||
    maxWidth <= 0 ||
    maxHeight <= 0
  ) {
    return null;
  }

  const perSheet = spec.cols * spec.rows;
  const maxReachableFrames = spec.sheetUrls.length * perSheet;
  const totalFrames = Math.min(Math.floor(spec.frameCount), maxReachableFrames);
  if (totalFrames <= 0) {
    return null;
  }

  const safeTime = Number.isFinite(timeSec) && timeSec > 0 ? timeSec : 0;
  const rawIndex = Math.floor(safeTime / spec.intervalSec);
  const frameIndex = Math.min(totalFrames - 1, Math.max(0, rawIndex));
  const sheetIndex = Math.floor(frameIndex / perSheet);
  const rawSheetUrl = spec.sheetUrls[sheetIndex];
  if (!rawSheetUrl) {
    return null;
  }
  const trimmedUrl = rawSheetUrl.trim();
  if (!trimmedUrl || /[\r\n]/.test(trimmedUrl)) {
    return null;
  }
  let sheetUrl: string;
  try {
    const parsed = new URL(trimmedUrl);
    if (
      (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') ||
      !parsed.hostname ||
      parsed.username ||
      parsed.password
    ) {
      return null;
    }
    sheetUrl = parsed.toString();
  } catch {
    return null;
  }

  const indexInSheet = frameIndex % perSheet;
  const col = indexInSheet % spec.cols;
  const row = Math.floor(indexInSheet / spec.cols);

  const scale = Math.min(maxWidth / spec.tileWidth, maxHeight / spec.tileHeight);
  const displayWidth = Math.max(1, Math.round(spec.tileWidth * scale));
  const displayHeight = Math.max(1, Math.round(spec.tileHeight * scale));
  const bgWidth = spec.cols * displayWidth;
  const bgPosX = col === 0 ? 0 : -(col * displayWidth);
  const bgPosY = row === 0 ? 0 : -(row * displayHeight);

  return {
    sheetUrl,
    sheetIndex,
    frameIndex,
    col,
    row,
    displayWidth,
    displayHeight,
    backgroundSize: `${bgWidth}px auto`,
    backgroundPosition: `${bgPosX}px ${bgPosY}px`,
  };
}

/**
 * Quantizes `timeSec` to the nearest `bucketSec` floor boundary, clamped away from EOF.
 */
export function quantizeThumbnailBucket(
  timeSec: number,
  durationSec: number,
  bucketSec = DEFAULT_THUMBNAIL_BUCKET_SEC,
): number {
  const step = Number.isFinite(bucketSec) && bucketSec > 0 ? Math.floor(bucketSec) : 5;
  const safeTime = Number.isFinite(timeSec) && timeSec > 0 ? timeSec : 0;
  const clampedTime =
    Number.isFinite(durationSec) && durationSec > 0
      ? Math.min(safeTime, Math.max(0, durationSec - 1))
      : safeTime;
  return Math.max(0, Math.floor(clampedTime / step) * step);
}

/**
 * Constructs a validated loopback thumbnail endpoint URL for a given bucket timestamp.
 */
export function buildOnDemandThumbnailUrl(
  endpointUrl: string | null | undefined,
  bucketSec: number,
): string | null {
  if (!endpointUrl) {
    return null;
  }
  const trimmed = endpointUrl.trim();
  if (!trimmed) {
    return null;
  }
  try {
    const parsed = new URL(trimmed);
    if (
      parsed.protocol !== 'http:' ||
      (parsed.hostname !== '127.0.0.1' && parsed.hostname !== 'localhost') ||
      !parsed.pathname.startsWith('/v1/thumbnails/')
    ) {
      return null;
    }
    const safeBucket =
      Number.isFinite(bucketSec) && bucketSec >= 0 ? Math.floor(bucketSec) : 0;
    parsed.searchParams.set('t', String(safeBucket));
    return parsed.toString();
  } catch {
    return null;
  }
}

/**
 * Computes the centered X pixel coordinate for a floating preview card above the scrub bar,
 * strictly clamped inside `[halfW + edgePad, trackWidth - halfW - edgePad]`.
 */
export function computeClampedPreviewLeftPx(
  ratio01: number,
  trackWidthPx: number,
  cardWidthPx: number,
  edgePadPx = 4,
): number {
  if (!Number.isFinite(trackWidthPx) || trackWidthPx <= 0) {
    return 0;
  }
  const clampedRatio = Math.min(1, Math.max(0, Number.isFinite(ratio01) ? ratio01 : 0));
  const targetCenter = clampedRatio * trackWidthPx;
  const halfCard = Number.isFinite(cardWidthPx) && cardWidthPx > 0 ? cardWidthPx / 2 : 0;
  const pad = Math.max(0, Number.isFinite(edgePadPx) ? edgePadPx : 0);
  const minCenter = halfCard + pad;
  const maxCenter = trackWidthPx - halfCard - pad;
  if (minCenter >= maxCenter) {
    return trackWidthPx / 2;
  }
  return Math.min(maxCenter, Math.max(minCenter, targetCenter));
}

/**
 * Normalizes chapters into a sorted display list with derived end times, durations,
 * active flag, and in-chapter playback progress percentage.
 */
export function computeChapterDisplayList(
  chapters: readonly ChapterInfo[],
  timePosSec: number,
  durationSec: number,
): ChapterDisplayItem[] {
  if (chapters.length === 0) {
    return [];
  }
  const safePos = Number.isFinite(timePosSec) && timePosSec > 0 ? timePosSec : 0;
  const safeDur = Number.isFinite(durationSec) && durationSec > 0 ? durationSec : 0;

  const sorted = chapters
    .filter((ch) => Number.isFinite(ch.startSec) && ch.startSec >= 0)
    .slice()
    .sort((a, b) => (a.startSec !== b.startSec ? a.startSec - b.startSec : a.index - b.index));

  if (sorted.length === 0) {
    return [];
  }

  let activeIdx = -1;
  for (let i = 0; i < sorted.length; i += 1) {
    if (sorted[i]!.startSec <= safePos) {
      activeIdx = i;
    } else {
      break;
    }
  }

  return sorted.map((ch, i) => {
    const nextStart = i + 1 < sorted.length ? sorted[i + 1]!.startSec : null;
    const rawEnd =
      ch.endSec !== undefined && Number.isFinite(ch.endSec) && ch.endSec > ch.startSec
        ? ch.endSec
        : nextStart !== null && nextStart > ch.startSec
          ? nextStart
          : safeDur > ch.startSec
            ? safeDur
            : null;
    const endSec = rawEnd !== null ? rawEnd : null;
    const chDuration = endSec !== null ? Math.max(0, endSec - ch.startSec) : null;
    const isActive = i === activeIdx;
    const progressPct =
      isActive && chDuration !== null && chDuration > 0
        ? Math.min(100, Math.max(0, ((safePos - ch.startSec) / chDuration) * 100))
        : 0;

    return {
      index: ch.index,
      title: ch.title.trim() || `Chapter ${i + 1}`,
      startSec: ch.startSec,
      endSec,
      durationSec: chDuration,
      formattedStart: formatTimestamp(ch.startSec),
      formattedDuration:
        chDuration !== null && chDuration > 0
          ? formatSegmentDuration(ch.startSec, ch.startSec + chDuration)
          : null,
      isActive,
      progressPct,
    };
  });
}

/**
 * Finds the previous or next chapter relative to `timePosSec`.
 * Pressing `prev` more than 3 seconds into the active chapter restarts that chapter.
 */
export function findAdjacentChapter(
  chapters: readonly ChapterInfo[],
  timePosSec: number,
  direction: 'prev' | 'next',
): ChapterInfo | null {
  if (chapters.length === 0) {
    return null;
  }
  const sorted = chapters
    .filter((ch) => Number.isFinite(ch.startSec) && ch.startSec >= 0)
    .slice()
    .sort((a, b) => (a.startSec !== b.startSec ? a.startSec - b.startSec : a.index - b.index));
  if (sorted.length === 0) {
    return null;
  }
  const safePos = Number.isFinite(timePosSec) && timePosSec > 0 ? timePosSec : 0;

  let activeIdx = 0;
  for (let i = 0; i < sorted.length; i += 1) {
    if (sorted[i]!.startSec <= safePos) {
      activeIdx = i;
    } else {
      break;
    }
  }

  if (direction === 'next') {
    return activeIdx + 1 < sorted.length ? sorted[activeIdx + 1]! : null;
  }

  const active = sorted[activeIdx]!;
  if (safePos - active.startSec > 3) {
    return active;
  }
  return activeIdx > 0 ? sorted[activeIdx - 1]! : active;
}
