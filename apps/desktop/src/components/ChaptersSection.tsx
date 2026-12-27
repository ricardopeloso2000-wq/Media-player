import { useEffect, useMemo, useRef } from 'react';
import { ChevronLeft, ChevronRight, ListOrdered } from 'lucide-react';
import type { ChapterInfo } from '@floatplay/protocol';
import { CollapsibleSection } from './CollapsibleSection.tsx';
import {
  computeChapterDisplayList,
  findAdjacentChapter,
} from '../lib/thumbnailMath.ts';

export interface ChaptersSectionProps {
  chapters: readonly ChapterInfo[];
  timePosSec: number;
  durationSec: number;
  onSeekChapter: (chapter: ChapterInfo) => void;
  defaultOpen?: boolean;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
}

export function ChaptersSection({
  chapters,
  timePosSec,
  durationSec,
  onSeekChapter,
  defaultOpen = true,
  open,
  onOpenChange,
}: ChaptersSectionProps) {
  const itemRefs = useRef<Map<number, HTMLButtonElement>>(new Map());

  const items = useMemo(
    () => computeChapterDisplayList(chapters, timePosSec, durationSec),
    [chapters, timePosSec, durationSec],
  );
  const activeItem = items.find((item) => item.isActive) ?? null;
  const activeIndex = activeItem?.index ?? null;
  const prevChapter = useMemo(
    () => findAdjacentChapter(chapters, timePosSec, 'prev'),
    [chapters, timePosSec],
  );
  const nextChapter = useMemo(
    () => findAdjacentChapter(chapters, timePosSec, 'next'),
    [chapters, timePosSec],
  );

  useEffect(() => {
    if (activeIndex === null) return;
    const el = itemRefs.current.get(activeIndex);
    if (el) {
      el.scrollIntoView({ block: 'nearest' });
    }
  }, [activeIndex]);

  return (
    <CollapsibleSection
      title="Chapters"
      icon={<ListOrdered className="h-3.5 w-3.5 text-cyan-300" />}
      count={items.length}
      summary={
        activeItem
          ? `${activeItem.formattedStart} · ${activeItem.title}`
          : items.length === 0
            ? 'No chapters detected'
            : undefined
      }
      open={open}
      defaultOpen={defaultOpen}
      onOpenChange={onOpenChange}
      headerAction={
        items.length > 1 ? (
          <div className="flex items-center gap-0.5">
            <button
              type="button"
              disabled={!prevChapter}
              title={
                prevChapter ? `Previous: ${prevChapter.title}` : 'No previous chapter'
              }
              aria-label="Previous Chapter"
              onClick={() => {
                if (prevChapter) onSeekChapter(prevChapter);
              }}
              className="rounded border border-white/10 bg-white/5 p-0.5 text-zinc-300 transition-colors hover:bg-white/12 hover:text-white disabled:opacity-35"
            >
              <ChevronLeft className="h-3 w-3" />
            </button>
            <button
              type="button"
              disabled={!nextChapter}
              title={nextChapter ? `Next: ${nextChapter.title}` : 'No next chapter'}
              aria-label="Next Chapter"
              onClick={() => {
                if (nextChapter) onSeekChapter(nextChapter);
              }}
              className="rounded border border-white/10 bg-white/5 p-0.5 text-zinc-300 transition-colors hover:bg-white/12 hover:text-white disabled:opacity-35"
            >
              <ChevronRight className="h-3 w-3" />
            </button>
          </div>
        ) : undefined
      }
    >
      {items.length === 0 ? (
        <p className="py-1 text-[10px] text-zinc-500">
          Chapters appear automatically for MKV/MP4 containers and YouTube videos with timestamps.
        </p>
      ) : (
        <div className="fp-scroll max-h-48 space-y-1 overflow-y-auto pr-0.5">
          {items.map((item, pos) => {
            const sourceChapter =
              chapters.find((c) => c.index === item.index && c.startSec === item.startSec) ?? {
                index: item.index,
                title: item.title,
                startSec: item.startSec,
                ...(item.endSec !== null ? { endSec: item.endSec } : {}),
              };
            return (
              <button
                key={`${item.index}-${item.startSec}`}
                ref={(el) => {
                  if (el) {
                    itemRefs.current.set(item.index, el);
                  } else {
                    itemRefs.current.delete(item.index);
                  }
                }}
                type="button"
                aria-current={item.isActive ? 'true' : undefined}
                onClick={() => onSeekChapter(sourceChapter)}
                className={`relative flex w-full items-center justify-between gap-2 overflow-hidden rounded-lg border px-2 py-1.5 text-left transition-colors ${
                  item.isActive
                    ? 'border-cyan-400/50 bg-cyan-400/15 text-cyan-100'
                    : 'border-white/8 bg-white/[0.03] text-zinc-300 hover:border-white/15 hover:bg-white/10 hover:text-white'
                }`}
              >
                <div className="flex min-w-0 flex-1 items-center gap-1.5">
                  <span
                    className={`w-4 shrink-0 text-right font-mono text-[9px] tabular-nums ${
                      item.isActive ? 'text-cyan-300' : 'text-zinc-500'
                    }`}
                  >
                    {pos + 1}
                  </span>
                  <span className="truncate text-[11px] font-medium">{item.title}</span>
                </div>

                <div className="flex shrink-0 items-center gap-1.5 font-mono text-[9px] tabular-nums">
                  {item.formattedDuration && (
                    <span className="text-zinc-500">{item.formattedDuration}</span>
                  )}
                  <span
                    className={`rounded px-1 py-0.5 ${
                      item.isActive
                        ? 'bg-cyan-400/20 text-cyan-200'
                        : 'bg-black/35 text-zinc-300'
                    }`}
                  >
                    {item.formattedStart}
                  </span>
                </div>

                {item.isActive && item.progressPct > 0 && (
                  <div className="pointer-events-none absolute inset-x-0 bottom-0 h-[2px] bg-white/10">
                    <div
                      className="h-full bg-cyan-400 transition-[width] duration-300"
                      style={{ width: `${item.progressPct}%` }}
                    />
                  </div>
                )}
              </button>
            );
          })}
        </div>
      )}
    </CollapsibleSection>
  );
}
