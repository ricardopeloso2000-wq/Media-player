import { VOLUME_MAX, VOLUME_MIN } from '@floatplay/protocol';
import type { ResumeEntryDto } from './ipc.ts';
import { formatTimestamp, timeToPercent } from './timeline.ts';

export const RESUME_WATCHED_THRESHOLD = 0.95;
export const PLAY_AGAIN_MAX_ENTRIES = 5;

export interface PlayAgainPartition<T> {
  latest: T | null;
  older: T[];
  visible: T[];
}

export function partitionRecentResumes<T>(
  entries: readonly T[],
  maxEntries: number = PLAY_AGAIN_MAX_ENTRIES,
): PlayAgainPartition<T> {
  const limit = Number.isFinite(maxEntries)
    ? Math.max(0, Math.floor(maxEntries))
    : PLAY_AGAIN_MAX_ENTRIES;
  const visible = entries.slice(0, limit);
  return {
    latest: visible[0] ?? null,
    older: visible.slice(1),
    visible,
  };
}

/**
 * Piecewise volume slider scale helpers (re-exported by VolumeSlider.tsx so
 * Node's native .ts test runner can exercise them directly without a .tsx loader).
 * Normal 0-100% spans 60% of the track; 100-300% boost spans the remaining 40%.
 */
export const VOLUME_SLIDER_SPLIT_RATIO = 0.6;
export const VOLUME_SLIDER_NORMAL_MAX = 100;

export function volumeToSliderRatio(
  volume: number,
  min: number = VOLUME_MIN,
  max: number = VOLUME_MAX,
  normalMax: number = VOLUME_SLIDER_NORMAL_MAX,
  splitRatio: number = VOLUME_SLIDER_SPLIT_RATIO,
): number {
  if (!Number.isFinite(volume) || max <= min) {
    return 0;
  }
  const clamped = Math.min(max, Math.max(min, volume));
  if (
    normalMax <= min ||
    normalMax >= max ||
    splitRatio <= 0 ||
    splitRatio >= 1
  ) {
    return (clamped - min) / (max - min);
  }
  if (clamped <= normalMax) {
    return ((clamped - min) / (normalMax - min)) * splitRatio;
  }
  return splitRatio + ((clamped - normalMax) / (max - normalMax)) * (1 - splitRatio);
}

export function sliderRatioToVolume(
  ratio: number,
  min: number = VOLUME_MIN,
  max: number = VOLUME_MAX,
  normalMax: number = VOLUME_SLIDER_NORMAL_MAX,
  splitRatio: number = VOLUME_SLIDER_SPLIT_RATIO,
  step: number = 1,
): number {
  if (!Number.isFinite(ratio) || max <= min) {
    return min;
  }
  const clampedRatio = Math.min(1, Math.max(0, ratio));
  let raw: number;
  if (
    normalMax <= min ||
    normalMax >= max ||
    splitRatio <= 0 ||
    splitRatio >= 1
  ) {
    raw = min + clampedRatio * (max - min);
  } else if (clampedRatio <= splitRatio) {
    raw = min + (clampedRatio / splitRatio) * (normalMax - min);
  } else {
    raw =
      normalMax +
      ((clampedRatio - splitRatio) / (1 - splitRatio)) * (max - normalMax);
  }
  const snapped =
    Number.isFinite(step) && step > 0
      ? min + Math.round((raw - min) / step) * step
      : raw;
  return Math.min(max, Math.max(min, snapped));
}

function decodeSafe(value: string): string {
  try {
    return decodeURIComponent(value);
  } catch {
    return value;
  }
}

export function formatResumeTitle(
  entry: Pick<ResumeEntryDto, 'title' | 'url'>,
): string {
  const trimmedTitle = entry.title?.trim();
  if (trimmedTitle) {
    return trimmedTitle;
  }

  const rawUrl = entry.url.trim();
  if (!rawUrl) {
    return 'Untitled Video';
  }

  try {
    const parsed = new URL(rawUrl);
    const host = parsed.hostname.replace(/^www\./i, '');
    const segments = parsed.pathname.split('/').filter(Boolean);

    if (parsed.protocol === 'file:') {
      const last = segments[segments.length - 1];
      return last ? decodeSafe(last) : 'Local Media';
    }

    if (
      (host === '127.0.0.1' || host === 'localhost') &&
      parsed.port === '11470'
    ) {
      return 'Stremio Stream';
    }

    if (
      host === 'youtube.com' ||
      host === 'm.youtube.com' ||
      host === 'music.youtube.com' ||
      host === 'youtu.be' ||
      host === 'youtube-nocookie.com'
    ) {
      const v = parsed.searchParams.get('v');
      if (v) return `YouTube · ${v}`;
      const last = segments[segments.length - 1];
      if (last && last !== 'watch') return `YouTube · ${last}`;
      return 'YouTube Video';
    }

    const last = segments[segments.length - 1];
    if (last && last !== 'watch' && last !== 'embed') {
      return decodeSafe(last);
    }
    return host || rawUrl;
  } catch {
    const cleaned = rawUrl.split(/[?#]/)[0] ?? rawUrl;
    const parts = cleaned.split(/[/\\]/).filter(Boolean);
    return parts[parts.length - 1] ?? rawUrl;
  }
}

export function formatEpisodeTag(
  entry: Pick<ResumeEntryDto, 'season' | 'episode'>,
): string | null {
  if (
    typeof entry.season === 'number' &&
    Number.isFinite(entry.season) &&
    entry.season >= 0 &&
    typeof entry.episode === 'number' &&
    Number.isFinite(entry.episode) &&
    entry.episode >= 0
  ) {
    const s = String(Math.floor(entry.season)).padStart(2, '0');
    const e = String(Math.floor(entry.episode)).padStart(2, '0');
    return `S${s}E${e}`;
  }
  return null;
}

export function isResumeWatched(
  entry: Pick<ResumeEntryDto, 'timePosSec' | 'durationSec' | 'completed'>,
): boolean {
  if (entry.completed) {
    return true;
  }
  return (
    Number.isFinite(entry.durationSec) &&
    entry.durationSec > 0 &&
    Number.isFinite(entry.timePosSec) &&
    entry.timePosSec / entry.durationSec >= RESUME_WATCHED_THRESHOLD
  );
}

export function formatResumeProgress(
  entry: Pick<ResumeEntryDto, 'timePosSec' | 'durationSec' | 'completed'>,
): { percent: number; label: string; compactLabel: string } {
  if (isResumeWatched(entry)) {
    return { percent: 100, label: 'Watched', compactLabel: 'Watched' };
  }

  const timePosSec =
    Number.isFinite(entry.timePosSec) && entry.timePosSec > 0
      ? entry.timePosSec
      : 0;
  if (timePosSec <= 0) {
    return { percent: 0, label: 'Saved', compactLabel: 'Saved' };
  }

  const posLabel = formatTimestamp(timePosSec);
  const durationSec =
    Number.isFinite(entry.durationSec) && entry.durationSec > 0
      ? entry.durationSec
      : 0;
  if (durationSec <= 0) {
    return { percent: 0, label: posLabel, compactLabel: posLabel };
  }

  const percent = Math.round(timeToPercent(timePosSec, durationSec));
  return {
    percent,
    label: `${posLabel} / ${formatTimestamp(durationSec)}`,
    compactLabel: posLabel,
  };
}
