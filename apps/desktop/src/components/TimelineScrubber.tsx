import { useEffect, useRef, useState } from 'react';
import type { ChapterInfo, SkipSegment } from '@floatplay/protocol';
import {
  computeChapterDividers,
  computeSegmentRects,
  createSeekDragThrottler,
  describeTimelineHover,
  formatSegmentDuration,
  formatSegmentSource,
  formatTimestamp,
  getSkipCategoryVisual,
  percentToTime,
  timeToPercent,
  type SeekDragThrottler,
} from '../lib/timeline.ts';

export interface TimelineScrubberProps {
  timePosSec: number;
  durationSec: number;
  bufferedSec?: number;
  isLive?: boolean;
  isRemoteStream?: boolean;
  chapters: readonly ChapterInfo[];
  skipSegments: readonly SkipSegment[];
  onSeek: (timeSec: number) => void;
  onSkipSegmentClick?: (segment: SkipSegment) => void;
}

export function TimelineScrubber({
  timePosSec,
  durationSec,
  bufferedSec,
  isLive = false,
  isRemoteStream = false,
  chapters,
  skipSegments,
  onSeek,
  onSkipSegmentClick,
}: TimelineScrubberProps) {
  const trackRef = useRef<HTMLDivElement | null>(null);
  const [dragging, setDragging] = useState(false);
  const [dragRatio, setDragRatio] = useState<number | null>(null);
  const [hoverRatio, setHoverRatio] = useState<number | null>(null);
  const onSeekRef = useRef(onSeek);
  onSeekRef.current = onSeek;
  const throttlerRef = useRef<SeekDragThrottler | null>(null);

  useEffect(() => {
    const throttler = createSeekDragThrottler({
      isRemote: isRemoteStream,
      intervalMs: 100,
      onEmit: (sec) => onSeekRef.current(sec),
    });
    throttlerRef.current = throttler;
    return () => {
      throttler.cancel();
      if (throttlerRef.current === throttler) {
        throttlerRef.current = null;
      }
    };
  }, [isRemoteStream]);

  const isLiveUnbounded = isLive && durationSec <= 0;
  const displayTimeSec =
    dragging && dragRatio !== null && !isLiveUnbounded
      ? percentToTime(dragRatio, durationSec)
      : timePosSec;
  const progressPct = isLiveUnbounded
    ? 100
    : dragging && dragRatio !== null
      ? dragRatio * 100
      : timeToPercent(timePosSec, durationSec);
  const bufferedPct = isLiveUnbounded
    ? 0
    : timeToPercent(bufferedSec ?? 0, durationSec);
  const segments = isLiveUnbounded ? [] : computeSegmentRects(skipSegments, durationSec);
  const chapterDividers = isLiveUnbounded
    ? []
    : computeChapterDividers(chapters, durationSec);

  const activeTooltipRatio = dragging && dragRatio !== null ? dragRatio : hoverRatio;
  const hoverInfo =
    activeTooltipRatio !== null && !isLiveUnbounded
      ? describeTimelineHover(
          activeTooltipRatio,
          durationSec,
          chapters,
          skipSegments,
          [],
        )
      : null;

  const getRatioFromClientX = (clientX: number): number => {
    const el = trackRef.current;
    if (!el) return 0;
    const rect = el.getBoundingClientRect();
    if (rect.width <= 0) return 0;
    return Math.min(1, Math.max(0, (clientX - rect.left) / rect.width));
  };

  return (
    <div className="relative flex w-full flex-col justify-center" data-hud-control="true">
      {/* Hover preview tooltip */}
      {hoverInfo && durationSec > 0 && !isLiveUnbounded && (
        <div
          className="pointer-events-none absolute -top-9 z-40 max-w-[calc(100vw-2rem)] whitespace-nowrap"
          style={{
            left: `${hoverInfo.percent}%`,
            transform: `translateX(-${hoverInfo.percent}%)`,
          }}
        >
          <div className="flex max-w-full items-center gap-1.5 overflow-hidden rounded-lg border border-white/15 bg-zinc-950/95 px-2 py-1 text-[11px] font-medium text-zinc-100 shadow-xl backdrop-blur-md">
            <span className="shrink-0 font-mono tabular-nums text-cyan-300">
              {hoverInfo.formattedTime}
            </span>
            {hoverInfo.chapter && (
              <span className="max-w-[100px] truncate text-zinc-300 [@media(min-width:420px)]:max-w-[160px]">
                · {hoverInfo.chapter.title}
              </span>
            )}
            {hoverInfo.segment && (() => {
              const visual = getSkipCategoryVisual(hoverInfo.segment.category);
              return (
                <span className="flex min-w-0 items-center gap-1.5 border-l border-white/15 pl-1.5">
                  <span
                    className="shrink-0 rounded px-1.5 py-0.5 text-[10px] font-bold uppercase tracking-wide text-zinc-950"
                    style={{ backgroundColor: visual.hexColor }}
                  >
                    {hoverInfo.segment.label ?? visual.label}
                  </span>
                  <span className="hidden text-[10px] text-zinc-400 [@media(min-width:420px)]:inline">
                    {formatSegmentSource(hoverInfo.segment.source)}
                  </span>
                  <span className="hidden font-mono text-[10px] tabular-nums text-zinc-200 [@media(min-width:420px)]:inline">
                    {formatTimestamp(hoverInfo.segment.startSec)} –{' '}
                    {formatTimestamp(hoverInfo.segment.endSec)} ·{' '}
                    {formatSegmentDuration(
                      hoverInfo.segment.startSec,
                      hoverInfo.segment.endSec,
                    )}
                  </span>
                </span>
              );
            })()}
          </div>
        </div>
      )}

      {/* Interactive Scrub Bar */}
      <div
        ref={trackRef}
        role="slider"
        tabIndex={0}
        aria-label={isLiveUnbounded ? 'Live stream progress' : 'Seek timeline'}
        aria-valuemin={0}
        aria-valuemax={isLiveUnbounded ? 100 : Math.round(durationSec)}
        aria-valuenow={isLiveUnbounded ? 100 : Math.round(displayTimeSec)}
        aria-disabled={isLiveUnbounded}
        className={`group relative flex h-6 w-full items-center rounded-full touch-none focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-cyan-400/50 ${
          isLiveUnbounded ? 'cursor-default' : 'cursor-pointer'
        }`}
        onPointerDown={(event) => {
          if (event.button !== 0 || isLiveUnbounded) return;
          event.stopPropagation();
          event.currentTarget.setPointerCapture(event.pointerId);
          const ratio = getRatioFromClientX(event.clientX);
          setDragging(true);
          setDragRatio(ratio);
          setHoverRatio(ratio);
          throttlerRef.current?.start(percentToTime(ratio, durationSec));
        }}
        onPointerMove={(event) => {
          if (isLiveUnbounded) return;
          const ratio = getRatioFromClientX(event.clientX);
          setHoverRatio(ratio);
          if (dragging) {
            setDragRatio(ratio);
            throttlerRef.current?.move(percentToTime(ratio, durationSec));
          }
        }}
        onPointerUp={(event) => {
          if (dragging) {
            const ratio = getRatioFromClientX(event.clientX);
            setDragging(false);
            setDragRatio(null);
            if (event.currentTarget.hasPointerCapture(event.pointerId)) {
              event.currentTarget.releasePointerCapture(event.pointerId);
            }
            throttlerRef.current?.commit(percentToTime(ratio, durationSec));
          }
        }}
        onPointerCancel={(event) => {
          if (dragging) {
            setDragging(false);
            setDragRatio(null);
            if (event.currentTarget.hasPointerCapture(event.pointerId)) {
              event.currentTarget.releasePointerCapture(event.pointerId);
            }
            setHoverRatio(null);
            throttlerRef.current?.cancel();
          }
        }}
        onPointerLeave={() => {
          if (!dragging) {
            setHoverRatio(null);
          }
        }}
        onKeyDown={(event) => {
          if (isLiveUnbounded) return;
          if (event.key === 'ArrowLeft') {
            event.preventDefault();
            onSeek(Math.max(0, timePosSec - 5));
          } else if (event.key === 'ArrowRight') {
            event.preventDefault();
            onSeek(Math.min(durationSec, timePosSec + 5));
          }
        }}
      >
        {/* Track base */}
        <div
          className={`relative w-full overflow-visible rounded-full bg-white/15 transition-all duration-150 ${
            dragging
              ? 'h-2.5 sm:h-3'
              : 'h-1.5 group-hover:h-2.5 sm:group-hover:h-3'
          }`}
        >
          {/* Translucent buffered progress bar */}
          {!isLiveUnbounded && bufferedPct > 0 && (
            <div
              className="pointer-events-none absolute inset-y-0 left-0 rounded-full bg-white/25 transition-[width] duration-200"
              style={{ width: `${bufferedPct}%` }}
            />
          )}

          {/* Hover fill preview */}
          {hoverRatio !== null && !isLiveUnbounded && (
            <div
              className="pointer-events-none absolute inset-y-0 left-0 rounded-full bg-white/20"
              style={{ width: `${hoverRatio * 100}%` }}
            />
          )}

          {/* Active playback fill */}
          <div
            className={`pointer-events-none absolute inset-y-0 left-0 rounded-full ${
              isLiveUnbounded
                ? 'bg-gradient-to-r from-rose-500/80 via-rose-400 to-rose-500'
                : 'bg-gradient-to-r from-cyan-400 to-sky-300'
            }`}
            style={{ width: `${progressPct}%` }}
          />

          {/* Color-coded SponsorBlock / AniSkip / Chapter skip segments */}
          {segments.map((seg) => (
            <button
              key={seg.id}
              type="button"
              title={`${seg.label} · ${formatSegmentSource(seg.source)} (${formatTimestamp(seg.startSec)} – ${formatTimestamp(seg.endSec)} · ${formatSegmentDuration(seg.startSec, seg.endSec)})`}
              onPointerDown={(e) => e.stopPropagation()}
              onClick={(e) => {
                e.stopPropagation();
                onSkipSegmentClick?.(
                  skipSegments.find((s) => s.id === seg.id) ?? {
                    id: seg.id,
                    startSec: seg.startSec,
                    endSec: seg.endSec,
                    category: seg.category,
                    source: seg.source,
                    label: seg.label,
                  },
                );
              }}
              className={`absolute -inset-y-[2px] z-10 rounded-[3px] opacity-95 shadow-sm transition-all hover:brightness-110 ${seg.visual.borderClass} ${seg.visual.barClass}`}
              style={{
                left: `${seg.leftPct}%`,
                width: `${seg.widthPct}%`,
                minWidth: '4px',
              }}
            />
          ))}

          {/* Chapter divider notches */}
          {chapterDividers.map((ch) => (
            <div
              key={`${ch.index}-${ch.startSec}`}
              title={ch.title}
              className="pointer-events-none absolute -top-0.5 -bottom-0.5 z-10 w-0.5 bg-zinc-950/90"
              style={{ left: `${ch.leftPct}%` }}
            />
          ))}

          {/* Playhead thumb */}
          <div
            className={`pointer-events-none absolute top-1/2 z-20 h-3 w-3 -translate-x-1/2 -translate-y-1/2 rounded-full border-2 border-zinc-950 transition-transform duration-150 ${
              dragging ? 'scale-125' : 'group-hover:scale-125'
            } ${
              isLiveUnbounded
                ? 'bg-rose-400 shadow-[0_0_10px_rgba(244,63,94,0.8)]'
                : 'bg-cyan-300 shadow-[0_0_10px_rgba(34,211,238,0.75)]'
            }`}
            style={{ left: `${progressPct}%` }}
          />
        </div>
      </div>
    </div>
  );
}
