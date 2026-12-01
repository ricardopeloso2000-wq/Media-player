import type { SubtitleInput } from '@floatplay/protocol';

export const MIN_VIDEO_WIDTH = 160;
export const MIN_VIDEO_HEIGHT = 100;

/** Returns `true` when a `<video>` bounding rect meets the minimum size for overlay pill injection. */
export function isEligibleVideoSize(width: number, height: number): boolean {
  return (
    Number.isFinite(width) &&
    Number.isFinite(height) &&
    width >= MIN_VIDEO_WIDTH &&
    height >= MIN_VIDEO_HEIGHT
  );
}

/** Extracts HTTP(S) subtitle tracks from `<video>` `<track>` elements. */
export function extractVideoTrackSubtitles(video: HTMLVideoElement, baseUrl?: string): SubtitleInput[] {
  const out: SubtitleInput[] = [];
  const seen = new Set<string>();

  for (const track of video.querySelectorAll('track')) {
    const kind = (track.getAttribute('kind') ?? track.kind ?? '').toLowerCase();
    if (kind && kind !== 'subtitles' && kind !== 'captions') {
      continue;
    }
    const rawSrc = track.getAttribute('src') ?? track.src;
    if (!rawSrc) {
      continue;
    }
    let resolved: string;
    try {
      resolved = new URL(rawSrc, baseUrl ?? video.ownerDocument.URL).href;
    } catch {
      continue;
    }
    if (!/^https?:\/\//i.test(resolved) || seen.has(resolved)) {
      continue;
    }
    seen.add(resolved);
    const lang = track.srclang?.trim() || 'und';
    const label = track.label?.trim() || lang.toUpperCase();
    out.push({
      url: resolved,
      lang,
      label,
      ...(track.default ? { isDefault: true } : {}),
      source: 'external',
    });
  }

  return out;
}

/** Returns the best direct HTTP(S) source URL from a `<video>` element, ignoring `blob:`/`data:`. */
export function extractDirectVideoSrc(video: HTMLVideoElement): string | undefined {
  const candidates: string[] = [];
  if (video.currentSrc) candidates.push(video.currentSrc);
  const srcAttr = video.getAttribute('src');
  if (srcAttr) candidates.push(srcAttr);
  for (const source of video.querySelectorAll('source')) {
    const childSrc = source.getAttribute('src') ?? source.src;
    if (childSrc) candidates.push(childSrc);
  }

  for (const candidate of candidates) {
    try {
      const resolved = new URL(candidate, video.ownerDocument.URL).href;
      if (/^https?:\/\//i.test(resolved)) {
        return resolved;
      }
    } catch {
      // Ignore invalid source URLs.
    }
  }
  return undefined;
}

export interface PipConfigurableVideo {
  disablePictureInPicture?: boolean;
  hasAttribute?: (name: string) => boolean;
  setAttribute?: (name: string, value: string) => void;
  removeAttribute?: (name: string) => void;
}

/** Disables the browser's built-in Picture-in-Picture option on a `<video>` element. */
export function disableNativePictureInPicture(video: PipConfigurableVideo): void {
  if (!video.disablePictureInPicture) {
    video.disablePictureInPicture = true;
  }
  if (typeof video.setAttribute === 'function' && !video.hasAttribute?.('disablepictureinpicture')) {
    video.setAttribute('disablepictureinpicture', '');
  }
}

/** Re-enables the browser's built-in Picture-in-Picture option on a `<video>` element. */
export function restoreNativePictureInPicture(video: PipConfigurableVideo): void {
  if (video.disablePictureInPicture) {
    video.disablePictureInPicture = false;
  }
  if (typeof video.removeAttribute === 'function' && video.hasAttribute?.('disablepictureinpicture')) {
    video.removeAttribute('disablepictureinpicture');
  }
}
