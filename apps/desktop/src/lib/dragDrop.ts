export type DroppedFileKind = 'subtitle' | 'media' | 'unknown';

export interface ClassifiedDroppedFiles {
  subtitles: string[];
  media: string[];
  unknown: string[];
}

export const SUBTITLE_EXTENSIONS = new Set([
  'srt',
  'ass',
  'ssa',
  'vtt',
  'sub',
]);

export const MEDIA_EXTENSIONS = new Set([
  'mp4',
  'mkv',
  'avi',
  'mov',
  'webm',
  'm4v',
  'ts',
  'm2ts',
  'mts',
  'flv',
  'wmv',
  'mpg',
  'mpeg',
  'ogv',
  '3gp',
  '3g2',
  'vob',
  'divx',
  'asf',
  'rm',
  'rmvb',
  'f4v',
  'iso',
  'mp3',
  'flac',
  'm4a',
  'wav',
  'ogg',
  'opus',
  'aac',
  'm3u',
  'm3u8',
]);

export function extractFileName(filePath: string): string {
  const normalized = filePath.replace(/\\/g, '/').trim();
  const idx = normalized.lastIndexOf('/');
  return idx >= 0 ? normalized.slice(idx + 1) : normalized;
}

export function extractFileExtension(filePath: string): string {
  const name = extractFileName(filePath);
  const dotIdx = name.lastIndexOf('.');
  if (dotIdx <= 0 || dotIdx === name.length - 1) {
    return '';
  }
  return name.slice(dotIdx + 1).toLowerCase();
}

export function classifyDroppedFilePath(filePath: string): DroppedFileKind {
  const ext = extractFileExtension(filePath);
  if (!ext) return 'unknown';
  if (SUBTITLE_EXTENSIONS.has(ext)) return 'subtitle';
  if (MEDIA_EXTENSIONS.has(ext)) return 'media';
  return 'unknown';
}

export function classifyDroppedFiles(paths: readonly string[]): ClassifiedDroppedFiles {
  const result: ClassifiedDroppedFiles = {
    subtitles: [],
    media: [],
    unknown: [],
  };
  for (const raw of paths) {
    const trimmed = raw.trim();
    if (!trimmed) continue;
    const kind = classifyDroppedFilePath(trimmed);
    if (kind === 'subtitle') {
      result.subtitles.push(trimmed);
    } else if (kind === 'media') {
      result.media.push(trimmed);
    } else {
      result.unknown.push(trimmed);
    }
  }
  return result;
}

/** Converts a local filesystem path into a safe `file://` URI for `openMedia` / queue items. */
export function localPathToFileUrl(filePath: string): string {
  let trimmed = filePath.trim();
  if (/^file:\/\//i.test(trimmed)) {
    return trimmed;
  }
  // Strip Windows extended-length path prefixes (\\?\C:\..., \\?\UNC\server\share\...).
  if (/^(?:\\\\\?\\|\/\/\?\/)UNC[\\/]/i.test(trimmed)) {
    trimmed = `//${trimmed.slice(8)}`;
  } else if (/^(?:\\\\\?\\|\/\/\?\/)/.test(trimmed)) {
    trimmed = trimmed.slice(4);
  }
  const normalized = trimmed.replace(/\\/g, '/');
  // Windows drive path (e.g. C:/Movies/video.mkv)
  if (/^[a-zA-Z]:\//.test(normalized)) {
    const encoded = normalized
      .split('/')
      .map((seg, idx) => (idx === 0 ? seg : encodeURIComponent(seg)))
      .join('/');
    return `file:///${encoded}`;
  }
  // UNC path (e.g. \\server\share\video.mkv -> //server/share/video.mkv)
  if (normalized.startsWith('//')) {
    const parts = normalized.slice(2).split('/').map((seg) => encodeURIComponent(seg));
    return `file://${parts.join('/')}`;
  }
  // POSIX absolute path
  const abs = normalized.startsWith('/') ? normalized : `/${normalized}`;
  const encoded = abs
    .split('/')
    .map((seg) => encodeURIComponent(seg))
    .join('/');
  return `file://${encoded}`;
}

export type DragDropTargetZone = 'play' | 'queue';

/**
 * Determines whether a video drop over an active player window targets `play` or `queue`.
 * Idle players always default to `play`.
 */
export function resolveDropZone(params: {
  mediaIdle: boolean;
  hasMediaFiles: boolean;
  cursorY: number;
  containerHeight: number;
}): DragDropTargetZone {
  if (params.mediaIdle || !params.hasMediaFiles || params.containerHeight <= 0) {
    return 'play';
  }
  return params.cursorY >= params.containerHeight * 0.62 ? 'queue' : 'play';
}

export function deriveDropMediaTitle(filePath: string): string {
  const name = extractFileName(filePath);
  const dotIdx = name.lastIndexOf('.');
  const stem = dotIdx > 0 ? name.slice(0, dotIdx) : name;
  return stem || name || 'Local Media';
}
