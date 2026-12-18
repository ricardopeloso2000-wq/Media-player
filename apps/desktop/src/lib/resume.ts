import type { ResumeEntryDto } from './ipc.ts';
import { formatTimestamp, timeToPercent } from './timeline.ts';

export const RESUME_WATCHED_THRESHOLD = 0.95;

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
