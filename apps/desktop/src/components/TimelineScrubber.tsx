import { useRef, useState } from 'react';
import type {
  AbLoopState,
  Bookmark,
  ChapterInfo,
  SkipSegment,
} from '@floatplay/protocol';
import {
  computeAbLoopBand,
  computeBookmarkMarkers,
  computeChapterDividers,
  computeSegmentRects,
  describeTimelineHover,
  formatTimestamp,
  percentToTime,
  timeToPercent,
} from '../lib/timeline.ts';

export interface TimelineScrubberProps {
  timePosSec: number;
  durationSec: number;
  chapters: readonly ChapterInfo[];
  skipSegments: readonly SkipSegment[];
  bookmarks: readonly Bookmark[];
  abLoop: AbLoopState;
  onSeek: (timeSec: number) => void;
  onSkipSegmentClick?: (segment: SkipSegment) => void;
  onBookmarkClick?: (bookmark: Bookmark) => void;
}

export function TimelineScrubber({
  timePosSec,
  durationSec,
  chapters,
  skipSegments,
  bookmarks,
  abLoop,
  onSeek,
  onSkipSegmentClick,
  onBookmarkClick,
}: TimelineScrubberProps) {
  const trackRef = useRef<HTMLDivElement | null>(null);
  const [dragging, setDragging] = useState(false);
  const [hoverRatio, setHoverRatio] = useState<number | null>(null);

  const progressPct = timeToPercent(timePosSec, durationSec);
  const segments = computeSegmentRects(skipSegments, durationSec);
  const chapterDividers = computeChapterDividers(chapters, durationSec);
  const bookmarkMarkers = computeBookmarkMarkers(bookmarks, durationSec);
  const abBand = computeAbLoopBand(abLoop, durationSec);

  const hoverInfo =
    hoverRatio !== null
      ? describeTimelineHover(
          hoverRatio,
          durationSec,
          chapters,
          skipSegments,
          bookmarks,
        )
      : null;

  const getRatioFromClientX = (clientX: number): number => {
    const el = trackRef.current;
    if (!el) return 0;
    const rect = el.getBoundingClientRect();
    if (rect.width <= 0) return 0;
    return Math.min(1, Math.max(0, (clientX - rect.left) / rect.width));
  };

  const seekAtClientX = (clientX: number) => {
    const ratio = getRatioFromClientX(clientX);
    setHoverRatio(ratio);
    onSeek(percentToTime(ratio, durationSec));
  };

  return (
    <div className="relative flex w-full flex-col justify-center" data-hud-control="true">
      {/* Hover preview tooltip */}
      {hoverInfo && durationSec > 0 && (
        <div
          className="pointer-events-none absolute -top-9 z-30 -translate-x-1/2 whitespace-nowrap"
          style={{
            left: `${Math.min(92, Math.max(8, hoverInfo.percent))}%`,
          }}
        >
          <div className="flex items-center gap-1.5 rounded-lg border border-white/15 bg-zinc-950/92 px-2 py-1 text-[11px] font-medium text-zinc-100 shadow-xl backdrop-blur-md">
            <span className="font-mono text-cyan-300">{hoverInfo.formattedTime}</span>
            {hoverInfo.chapter && (
              <span className="max-w-[140px] truncate text-zinc-300">
                · {hoverInfo.chapter.title}
              </span>
            )}
            {hoverInfo.segment && (
              <span
                className="rounded px-1 py-0.5 text-[10px] font-semibold uppercase tracking-wide text-zinc-950"
                style={{
                  backgroundColor: segments.find((s) => s.id === hoverInfo.segment?.id)
                    ?.visual.hexColor ?? '#38bdf8',
                }}
              >
                {hoverInfo.segment.label ?? hoverInfo.segment.category}
              </span>
            )}
            {hoverInfo.bookmark && (
              <span className="rounded bg-amber-400/20 px-1 py-0.5 text-[10px] text-amber-200">
                ★ {hoverInfo.bookmark.label}
              </span>
            )}
          </div>
        </div>
      )}

      {/* Interactive Scrub Bar */}
      <div
        ref={trackRef}
        role="slider"
        tabIndex={0}
        aria-label="Seek timeline"
        aria-valuemin={0}
        aria-valuemax={Math.round(durationSec)}
        aria-valuenow={Math.round(timePosSec)}
        className="group relative flex h-5 w-full cursor-pointer items-center touch-none"
        onPointerDown={(event) => {
          if (event.button !== 0) return;
          event.stopPropagation();
          event.currentTarget.setPointerCapture(event.pointerId);
          setDragging(true);
          seekAtClientX(event.clientX);
        }}
        onPointerMove={(event) => {
          const ratio = getRatioFromClientX(event.clientX);
          setHoverRatio(ratio);
          if (dragging) {
            onSeek(percentToTime(ratio, durationSec));
          }
        }}
        onPointerUp={(event) => {
          if (dragging) {
            setDragging(false);
            if (event.currentTarget.hasPointerCapture(event.pointerId)) {
              event.currentTarget.releasePointerCapture(event.pointerId);
            }
          }
        }}
        onPointerLeave={() => {
          if (!dragging) {
            setHoverRatio(null);
          }
        }}
        onKeyDown={(event) => {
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
        <div className="relative h-1.5 w-full overflow-visible rounded-full bg-white/15 transition-all group-hover:h-2">
          {/* Hover fill preview */}
          {hoverRatio !== null && (
            <div
              className="pointer-events-none absolute inset-y-0 left-0 rounded-full bg-white/20"
              style={{ width: `${hoverRatio * 100}%` }}
            />
          )}

          {/* Active playback fill */}
          <div
            className="pointer-events-none absolute inset-y-0 left-0 rounded-full bg-gradient-to-r from-cyan-400 to-sky-300"
            style={{ width: `${progressPct}%` }}
          />

          {/* A-B Loop highlight band */}
          {abBand.bandLeftPct !== null && abBand.bandWidthPct !== null && (
            <div
              className={`pointer-events-none absolute inset-y-0 rounded-full ${
                abBand.enabled ? 'bg-amber-400/45 ring-1 ring-amber-300/80' : 'bg-amber-400/20'
              }`}
              style={{
                left: `${abBand.bandLeftPct}%`,
                width: `${abBand.bandWidthPct}%`,
              }}
            />
          )}

          {/* Color-coded SponsorBlock / AniSkip / Chapter skip segments */}
          {segments.map((seg) => (
            <button
              key={seg.id}
              type="button"
              title={`${seg.label} (${formatTimestamp(seg.startSec)} – ${formatTimestamp(seg.endSec)})`}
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
              className={`absolute inset-y-0 rounded-sm opacity-90 transition-opacity hover:opacity-100 ${seg.visual.barClass}`}
              style={{
                left: `${seg.leftPct}%`,
                width: `${seg.widthPct}%`,
              }}
            />
          ))}

          {/* Chapter divider notches */}
          {chapterDividers.map((ch) => (
            <div
              key={`${ch.index}-${ch.startSec}`}
              title={ch.title}
              className="pointer-events-none absolute -top-0.5 -bottom-0.5 w-0.5 bg-zinc-950/90"
              style={{ left: `${ch.leftPct}%` }}
            />
          ))}

          {/* A-B Loop markers ([A and B]) */}
          {abBand.aPct !== null && (
            <div
              title={`Loop A: ${formatTimestamp(abLoop.aSec ?? 0)}`}
              className="pointer-events-none absolute -top-3.5 -translate-x-1/2 rounded bg-amber-400 px-1 text-[9px] font-bold leading-tight text-zinc-950 shadow"
              style={{ left: `${abBand.aPct}%` }}
            >
              [A
            </div>
          )}
          {abBand.bPct !== null && (
            <div
              title={`Loop B: ${formatTimestamp(abLoop.bSec ?? 0)}`}
              className="pointer-events-none absolute -top-3.5 -translate-x-1/2 rounded bg-amber-400 px-1 text-[9px] font-bold leading-tight text-zinc-950 shadow"
              style={{ left: `${abBand.bPct}%` }}
            >
              B]
            </div>
          )}

          {/* Bookmark pins */}
          {bookmarkMarkers.map((bm) => (
            <button
              key={bm.id}
              type="button"
              title={`Bookmark: ${bm.label} (${formatTimestamp(bm.timeSec)})`}
              onPointerDown={(e) => e.stopPropagation()}
              onClick={(e) => {
                e.stopPropagation();
                const full = bookmarks.find((item) => item.id === bm.id);
                if (full && onBookmarkClick) {
                  onBookmarkClick(full);
                } else {
                  onSeek(bm.timeSec);
                }
              }}
              className="absolute top-1/2 z-10 h-2.5 w-2.5 -translate-x-1/2 -translate-y-1/2 rotate-45 rounded-[2px] border border-zinc-950 bg-amber-300 shadow transition-transform hover:scale-125"
              style={{ left: `${bm.leftPct}%` }}
            />
          ))}

          {/* Playhead thumb */}
          <div
            className="pointer-events-none absolute top-1/2 z-20 h-3 w-3 -translate-x-1/2 -translate-y-1/2 rounded-full border-2 border-zinc-950 bg-cyan-300 shadow-[0_0_10px_rgba(34,211,238,0.75)] transition-transform group-hover:scale-125"
            style={{ left: `${progressPct}%` }}
          />
        </div>
      </div>
    </div>
  );
}
