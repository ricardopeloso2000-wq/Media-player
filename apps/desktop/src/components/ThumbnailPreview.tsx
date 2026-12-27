import { useEffect, useMemo, useRef, useState } from 'react';
import type { ChapterInfo, SkipSegment } from '@floatplay/protocol';
import { formatSegmentDuration, formatSegmentSource, formatTimestamp, getSkipCategoryVisual } from '../lib/timeline.ts';
import {
  CLIENT_THUMBNAIL_CACHE_MAX,
  DEFAULT_THUMBNAIL_BUCKET_SEC,
  ON_DEMAND_DEBOUNCE_MS,
  buildOnDemandThumbnailUrl,
  computeClampedPreviewLeftPx,
  computeStoryboardCell,
  quantizeThumbnailBucket,
  resolvePreviewFrameTier,
  type ThumbnailMetadata,
} from '../lib/thumbnailMath.ts';

export interface ThumbnailPreviewProps {
  thumbnailMetadata?: ThumbnailMetadata | null;
  timeSec: number;
  durationSec: number;
  ratio01: number;
  trackWidthPx: number;
  formattedTime: string;
  chapter?: ChapterInfo | null;
  segment?: SkipSegment | null;
  viewportSize?: { width: number; height: number };
  dragging?: boolean;
}

function readViewportSize(): { width: number; height: number } {
  if (typeof window === 'undefined') {
    return { width: 480, height: 270 };
  }
  return { width: window.innerWidth, height: window.innerHeight };
}

export function ThumbnailPreview({
  thumbnailMetadata,
  timeSec,
  durationSec,
  ratio01,
  trackWidthPx,
  formattedTime,
  chapter,
  segment,
  viewportSize,
  dragging = false,
}: ThumbnailPreviewProps) {
  const cardRef = useRef<HTMLDivElement | null>(null);
  const [measuredCardWidth, setMeasuredCardWidth] = useState(0);
  const [windowSize, setWindowSize] = useState<{ width: number; height: number }>(
    () => viewportSize ?? readViewportSize(),
  );
  const [failedSheetUrls, setFailedSheetUrls] = useState<Record<string, boolean>>({});
  const [activeObjectUrl, setActiveObjectUrl] = useState<string | null>(null);
  const [isFetchingFrame, setIsFetchingFrame] = useState(false);

  const objectUrlCacheRef = useRef<Map<number, string>>(new Map());
  const failedBucketsRef = useRef<Map<number, number>>(new Map());

  useEffect(() => {
    if (viewportSize) {
      setWindowSize(viewportSize);
      return;
    }
    if (typeof window === 'undefined') return;
    const onResize = () => setWindowSize(readViewportSize());
    onResize();
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, [viewportSize]);

  const mediaSeq = thumbnailMetadata?.mediaSeq ?? 0;
  const endpointUrl = thumbnailMetadata?.endpointUrl ?? null;
  const kind = thumbnailMetadata?.kind ?? 'none';

  // Revoke all cached object URLs whenever the active media session changes or on unmount.
  useEffect(() => {
    const cache = objectUrlCacheRef.current;
    const revokeAll = () => {
      for (const url of cache.values()) {
        URL.revokeObjectURL(url);
      }
      cache.clear();
      failedBucketsRef.current.clear();
    };
    revokeAll();
    setFailedSheetUrls({});
    setActiveObjectUrl(null);
    setIsFetchingFrame(false);
    return revokeAll;
  }, [mediaSeq, endpointUrl, kind]);

  const tier = useMemo(
    () => resolvePreviewFrameTier(windowSize.width, windowSize.height),
    [windowSize.width, windowSize.height],
  );

  const storyboardCell = useMemo(() => {
    if (!tier.visible || kind !== 'storyboard') {
      return null;
    }
    return computeStoryboardCell(
      thumbnailMetadata?.storyboard,
      timeSec,
      tier.maxWidth,
      tier.maxHeight,
    );
  }, [tier.visible, tier.maxWidth, tier.maxHeight, kind, thumbnailMetadata?.storyboard, timeSec]);

  const bucketSec = useMemo(() => {
    if (!tier.visible || kind !== 'on_demand' || durationSec <= 0) {
      return null;
    }
    return quantizeThumbnailBucket(
      timeSec,
      durationSec,
      thumbnailMetadata?.bucketSec ?? DEFAULT_THUMBNAIL_BUCKET_SEC,
    );
  }, [tier.visible, kind, durationSec, timeSec, thumbnailMetadata?.bucketSec]);

  // Debounced, abortable, LRU-cached fetch for local/Stremio on-demand frames.
  useEffect(() => {
    if (!tier.visible || kind !== 'on_demand' || !endpointUrl || bucketSec === null) {
      setIsFetchingFrame(false);
      return;
    }
    const cache = objectUrlCacheRef.current;
    const cached = cache.get(bucketSec);
    if (cached) {
      // Promote to MRU.
      cache.delete(bucketSec);
      cache.set(bucketSec, cached);
      setActiveObjectUrl(cached);
      setIsFetchingFrame(false);
      return;
    }
    const failedAt = failedBucketsRef.current.get(bucketSec);
    if (failedAt !== undefined && Date.now() - failedAt < 15_000) {
      setIsFetchingFrame(false);
      return;
    }
    if (failedAt !== undefined) {
      failedBucketsRef.current.delete(bucketSec);
    }
    const requestUrl = buildOnDemandThumbnailUrl(endpointUrl, bucketSec);
    if (!requestUrl) {
      setIsFetchingFrame(false);
      return;
    }

    const controller = new AbortController();
    let cancelled = false;
    setIsFetchingFrame(true);

    const timer = setTimeout(() => {
      void fetch(requestUrl, { signal: controller.signal })
        .then(async (resp) => {
          if (cancelled || !resp.ok) {
            if (!cancelled && resp.status >= 400 && resp.status !== 404) {
              failedBucketsRef.current.set(bucketSec, Date.now());
            }
            return;
          }
          const contentType = resp.headers.get('content-type') ?? '';
          if (!contentType.toLowerCase().startsWith('image/')) {
            failedBucketsRef.current.set(bucketSec, Date.now());
            return;
          }
          const blob = await resp.blob();
          if (cancelled || blob.size === 0) {
            return;
          }
          const objectUrl = URL.createObjectURL(blob);
          while (cache.size >= CLIENT_THUMBNAIL_CACHE_MAX) {
            const oldestKey = cache.keys().next().value;
            if (oldestKey === undefined) break;
            const oldestUrl = cache.get(oldestKey);
            cache.delete(oldestKey);
            if (oldestUrl) {
              URL.revokeObjectURL(oldestUrl);
            }
          }
          cache.set(bucketSec, objectUrl);
          setActiveObjectUrl(objectUrl);
        })
        .catch(() => {
          // Aborted or transient network error — swallow quietly so hover stays fluid.
        })
        .finally(() => {
          if (!cancelled) {
            setIsFetchingFrame(false);
          }
        });
    }, ON_DEMAND_DEBOUNCE_MS);

    return () => {
      cancelled = true;
      clearTimeout(timer);
      controller.abort();
    };
  }, [tier.visible, kind, endpointUrl, bucketSec]);

  const showStoryboard =
    Boolean(storyboardCell) && !failedSheetUrls[storyboardCell!.sheetUrl];
  const showOnDemand =
    tier.visible && kind === 'on_demand' && Boolean(activeObjectUrl);
  const showFrameBox =
    tier.visible &&
    (showStoryboard || showOnDemand || (kind === 'on_demand' && isFetchingFrame));

  const fallbackCardWidth = showFrameBox
    ? (storyboardCell?.displayWidth ?? tier.maxWidth) + 8
    : 120;
  const effectiveCardWidth =
    measuredCardWidth > 0 ? measuredCardWidth : fallbackCardWidth;

  useEffect(() => {
    const el = cardRef.current;
    if (!el) return;
    const width = el.getBoundingClientRect().width;
    if (width > 0 && Math.abs(width - measuredCardWidth) > 1) {
      setMeasuredCardWidth(width);
    }
  }, [showFrameBox, storyboardCell?.displayWidth, tier.maxWidth, chapter?.title, segment?.id, formattedTime, measuredCardWidth]);

  const leftPx =
    trackWidthPx > 0
      ? computeClampedPreviewLeftPx(ratio01, trackWidthPx, effectiveCardWidth, 4)
      : null;

  const positionStyle =
    leftPx !== null
      ? { left: `${leftPx}px`, transform: 'translateX(-50%)', bottom: 'calc(100% + 10px)' }
      : {
          left: `${Math.min(100, Math.max(0, ratio01 * 100))}%`,
          transform: `translateX(-${Math.min(100, Math.max(0, ratio01 * 100))}%)`,
          bottom: 'calc(100% + 10px)',
        };

  return (
    <div
      ref={cardRef}
      className="pointer-events-none absolute z-40 max-w-[calc(100vw-1rem)] whitespace-nowrap"
      style={positionStyle}
      data-thumbnail-preview={showFrameBox ? kind : 'collapsed'}
    >
      <div
        className={`flex flex-col items-center overflow-hidden rounded-lg border border-white/15 bg-zinc-950/95 shadow-2xl backdrop-blur-md ${
          dragging ? 'ring-1 ring-cyan-400/40' : ''
        }`}
      >
        {showFrameBox && (
          <div className="p-1 pb-0">
            {showStoryboard && storyboardCell ? (
              <div
                className="relative overflow-hidden rounded border border-white/10 bg-zinc-900"
                style={{
                  width: `${storyboardCell.displayWidth}px`,
                  height: `${storyboardCell.displayHeight}px`,
                  backgroundImage: `url("${storyboardCell.sheetUrl
                    .replace(/[\r\n]/g, '')
                    .replace(/\\/g, '\\\\')
                    .replace(/"/g, '\\"')}")`,
                  backgroundRepeat: 'no-repeat',
                  backgroundSize: storyboardCell.backgroundSize,
                  backgroundPosition: storyboardCell.backgroundPosition,
                }}
              >
                <img
                  src={storyboardCell.sheetUrl}
                  alt=""
                  aria-hidden="true"
                  className="pointer-events-none h-px w-px opacity-0"
                  onError={() =>
                    setFailedSheetUrls((prev) => ({
                      ...prev,
                      [storyboardCell.sheetUrl]: true,
                    }))
                  }
                />
              </div>
            ) : (
              <div
                className="relative flex items-center justify-center overflow-hidden rounded border border-white/10 bg-zinc-900"
                style={{
                  width: `${tier.maxWidth}px`,
                  height: `${tier.maxHeight}px`,
                }}
              >
                {showOnDemand && activeObjectUrl ? (
                  <img
                    src={activeObjectUrl}
                    alt=""
                    draggable={false}
                    className={`h-full w-full object-contain transition-opacity duration-100 ${
                      isFetchingFrame ? 'opacity-75' : 'opacity-100'
                    }`}
                  />
                ) : (
                  <div className="h-full w-full animate-pulse bg-white/[0.06]" />
                )}
              </div>
            )}
          </div>
        )}

        <div className="flex max-w-full items-center gap-1.5 px-2 py-1 text-[11px] font-medium text-zinc-100">
          <span className="shrink-0 font-mono tabular-nums text-cyan-300">
            {formattedTime}
          </span>
          {chapter && (
            <span
              className={`${
                showFrameBox ? 'max-w-[110px]' : 'max-w-[100px] [@media(min-width:420px)]:max-w-[160px]'
              } truncate text-zinc-300`}
            >
              · {chapter.title}
            </span>
          )}
          {segment && (() => {
            const visual = getSkipCategoryVisual(segment.category);
            return (
              <span className="flex min-w-0 items-center gap-1.5 border-l border-white/15 pl-1.5">
                <span
                  className="shrink-0 rounded px-1.5 py-0.5 text-[10px] font-bold uppercase tracking-wide text-zinc-950"
                  style={{ backgroundColor: visual.hexColor }}
                >
                  {segment.label ?? visual.label}
                </span>
                {!showFrameBox && (
                  <>
                    <span className="hidden text-[10px] text-zinc-400 [@media(min-width:420px)]:inline">
                      {formatSegmentSource(segment.source)}
                    </span>
                    <span className="hidden font-mono text-[10px] tabular-nums text-zinc-200 [@media(min-width:420px)]:inline">
                      {formatTimestamp(segment.startSec)} – {formatTimestamp(segment.endSec)} ·{' '}
                      {formatSegmentDuration(segment.startSec, segment.endSec)}
                    </span>
                  </>
                )}
              </span>
            );
          })()}
        </div>
      </div>
    </div>
  );
}
