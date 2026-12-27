import { useState, type DragEvent, type FormEvent } from 'react';
import {
  ArrowDown,
  ArrowUp,
  GripVertical,
  ListVideo,
  Play,
  Plus,
  SkipForward,
  Trash2,
  X,
} from 'lucide-react';
import type { OpenMediaPayload, QueueStateDto } from '@floatplay/protocol';
import { CollapsibleSection } from './CollapsibleSection.tsx';
import {
  computeMovedIndex,
  countUpcomingQueueItems,
  formatDurationCompact,
  formatQueueItemTitle,
  isQueueableUrl,
} from '../lib/queueProfiles.ts';

export interface UpNextQueuePanelProps {
  queue: QueueStateDto;
  onAdd: (
    payload: OpenMediaPayload,
    options?: { resolveWithYtdlp?: boolean; playNext?: boolean },
  ) => void | Promise<unknown>;
  onRemove: (id: string) => void | Promise<unknown>;
  onReorder: (id: string, toIndex: number) => void | Promise<unknown>;
  onPlayItem: (id: string) => void | Promise<unknown>;
  onPlayNext: () => void | Promise<unknown>;
  onClear: (playedOnly: boolean) => void | Promise<unknown>;
  onSetAutoAdvance: (enabled: boolean) => void | Promise<unknown>;
  defaultOpen?: boolean;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
}

export function UpNextQueuePanel({
  queue,
  onAdd,
  onRemove,
  onReorder,
  onPlayItem,
  onPlayNext,
  onClear,
  onSetAutoAdvance,
  defaultOpen = true,
  open,
  onOpenChange,
}: UpNextQueuePanelProps) {
  const [urlDraft, setUrlDraft] = useState('');
  const [playNextFlag, setPlayNextFlag] = useState(false);
  const [inputError, setInputError] = useState<string | null>(null);
  const [draggingId, setDraggingId] = useState<string | null>(null);
  const [dragOverId, setDragOverId] = useState<string | null>(null);

  const upcomingCount = countUpcomingQueueItems(queue.items, queue.activeItemId);
  const hasPlayed = queue.items.some((item) => item.played && item.id !== queue.activeItemId);

  const handleSubmit = (e: FormEvent) => {
    e.preventDefault();
    const trimmed = urlDraft.trim();
    if (!isQueueableUrl(trimmed)) {
      setInputError('Enter a valid http(s), rtsp, rtmp, or file URL.');
      return;
    }
    setInputError(null);
    void onAdd(
      { url: trimmed, sourceOrigin: 'inspector-queue' },
      { playNext: playNextFlag },
    );
    setUrlDraft('');
  };

  const handleDragStart = (e: DragEvent<HTMLDivElement>, id: string) => {
    setDraggingId(id);
    e.dataTransfer.effectAllowed = 'move';
    e.dataTransfer.setData('text/plain', id);
  };

  const handleDrop = (e: DragEvent<HTMLDivElement>, targetIndex: number) => {
    e.preventDefault();
    const sourceId = draggingId ?? e.dataTransfer.getData('text/plain');
    setDraggingId(null);
    setDragOverId(null);
    if (!sourceId) return;
    const fromIndex = queue.items.findIndex((item) => item.id === sourceId);
    if (fromIndex === -1 || fromIndex === targetIndex) return;
    void onReorder(sourceId, targetIndex);
  };

  return (
    <CollapsibleSection
      title="Up-Next Queue"
      icon={<ListVideo className="h-3.5 w-3.5 text-cyan-300" />}
      count={queue.items.length > 0 ? upcomingCount : undefined}
      summary={
        queue.items.length === 0
          ? 'Add URLs or right-click links in browser'
          : queue.autoAdvance
            ? 'Auto-advance on'
            : 'Auto-advance off'
      }
      defaultOpen={defaultOpen}
      open={open}
      onOpenChange={onOpenChange}
      headerAction={
        <div className="flex items-center gap-1">
          {upcomingCount > 0 && (
            <button
              type="button"
              title="Play next unplayed item"
              aria-label="Play next in queue"
              onClick={() => void onPlayNext()}
              className="rounded-md border border-cyan-400/35 bg-cyan-500/15 px-1.5 py-0.5 text-[10px] font-medium text-cyan-200 transition-colors hover:bg-cyan-500/25"
            >
              <SkipForward className="h-3 w-3" />
            </button>
          )}
          <button
            type="button"
            role="switch"
            aria-checked={queue.autoAdvance}
            aria-label="Auto-advance queue on EOF"
            title={
              queue.autoAdvance
                ? 'Auto-advance to next queued item (On)'
                : 'Auto-advance to next queued item (Off)'
            }
            onClick={() => void onSetAutoAdvance(!queue.autoAdvance)}
            className={`rounded-md border px-1.5 py-0.5 text-[10px] font-medium transition-colors ${
              queue.autoAdvance
                ? 'border-cyan-400/45 bg-cyan-500/20 text-cyan-200'
                : 'border-white/10 bg-white/[0.04] text-zinc-400 hover:text-zinc-200'
            }`}
          >
            Auto
          </button>
        </div>
      }
    >
      <div className="space-y-2">
        <form onSubmit={handleSubmit} className="space-y-1">
          <div className="flex items-center gap-1">
            <input
              type="text"
              value={urlDraft}
              onChange={(e) => {
                setUrlDraft(e.target.value);
                if (inputError) setInputError(null);
              }}
              placeholder="Paste URL to queue…"
              aria-label="Queue media URL"
              className="h-7 min-w-0 flex-1 rounded-lg border border-white/10 bg-black/40 px-2 text-[11px] text-zinc-100 placeholder:text-zinc-500 focus:border-cyan-400/50 focus:outline-none"
            />
            <button
              type="button"
              onClick={() => setPlayNextFlag((prev) => !prev)}
              aria-pressed={playNextFlag}
              title="Insert right after the currently playing item"
              className={`h-7 shrink-0 rounded-lg border px-1.5 text-[10px] font-medium transition-colors ${
                playNextFlag
                  ? 'border-cyan-400/45 bg-cyan-500/20 text-cyan-200'
                  : 'border-white/10 bg-white/[0.04] text-zinc-400 hover:text-zinc-200'
              }`}
            >
              Next
            </button>
            <button
              type="submit"
              aria-label="Add URL to queue"
              className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-cyan-500/90 text-zinc-950 transition-colors hover:bg-cyan-400"
            >
              <Plus className="h-3.5 w-3.5" />
            </button>
          </div>
          {inputError && <p className="text-[10px] text-rose-300">{inputError}</p>}
        </form>

        {queue.items.length === 0 ? (
          <div className="rounded-lg border border-dashed border-white/10 bg-black/20 px-2.5 py-3 text-center text-[11px] text-zinc-400">
            Queue is empty. Paste a link above or use &ldquo;Add to FloatPlay Queue&rdquo; in the
            browser extension.
          </div>
        ) : (
          <div className="fp-scroll max-h-44 space-y-1 overflow-y-auto pr-0.5">
            {queue.items.map((item, idx) => {
              const isActive = queue.activeItemId === item.id;
              const isDragOver = dragOverId === item.id && draggingId !== item.id;
              const durationLabel = formatDurationCompact(item.durationSec);
              const upTarget = computeMovedIndex(queue.items.length, idx, -1);
              const downTarget = computeMovedIndex(queue.items.length, idx, 1);

              return (
                <div
                  key={item.id}
                  draggable
                  onDragStart={(e) => handleDragStart(e, item.id)}
                  onDragOver={(e) => {
                    e.preventDefault();
                    e.dataTransfer.dropEffect = 'move';
                    if (dragOverId !== item.id) setDragOverId(item.id);
                  }}
                  onDragLeave={() => {
                    if (dragOverId === item.id) setDragOverId(null);
                  }}
                  onDrop={(e) => handleDrop(e, idx)}
                  onDragEnd={() => {
                    setDraggingId(null);
                    setDragOverId(null);
                  }}
                  className={`group flex items-center gap-1.5 rounded-lg border px-1.5 py-1 transition-colors ${
                    isDragOver
                      ? 'border-cyan-400/70 bg-cyan-500/15'
                      : isActive
                        ? 'border-cyan-400/45 bg-cyan-500/12'
                        : item.played
                          ? 'border-white/5 bg-black/20 opacity-60'
                          : 'border-white/8 bg-white/[0.03] hover:bg-white/[0.06]'
                  }`}
                >
                  <GripVertical
                    aria-hidden="true"
                    className="h-3.5 w-3.5 shrink-0 cursor-grab text-zinc-500 active:cursor-grabbing"
                  />

                  <button
                    type="button"
                    onClick={() => void onPlayItem(item.id)}
                    className="min-w-0 flex-1 text-left"
                    title={item.payload.url}
                  >
                    <div className="flex items-center gap-1">
                      {isActive && (
                        <span className="shrink-0 rounded bg-cyan-400/20 px-1 text-[9px] font-semibold uppercase text-cyan-200">
                          Now
                        </span>
                      )}
                      {!isActive && item.played && (
                        <span className="shrink-0 rounded bg-white/10 px-1 text-[9px] text-zinc-400">
                          Played
                        </span>
                      )}
                      <span className="truncate text-[11px] font-medium text-zinc-100 group-hover:text-white">
                        {formatQueueItemTitle(item)}
                      </span>
                    </div>
                    <div className="flex items-center gap-1.5 text-[9.5px] text-zinc-400">
                      {durationLabel && <span className="font-mono">{durationLabel}</span>}
                      {item.payload.imdbId && (
                        <span className="font-mono uppercase">{item.payload.imdbId}</span>
                      )}
                      {item.resolveWithYtdlp && <span className="text-cyan-300/80">yt-dlp</span>}
                    </div>
                  </button>

                  <div className="flex shrink-0 items-center gap-0.5">
                    <button
                      type="button"
                      aria-label={`Move ${formatQueueItemTitle(item)} up`}
                      disabled={upTarget === null}
                      onClick={() => {
                        if (upTarget !== null) void onReorder(item.id, upTarget);
                      }}
                      className="rounded p-0.5 text-zinc-400 hover:bg-white/10 hover:text-zinc-100 disabled:opacity-25"
                    >
                      <ArrowUp className="h-3 w-3" />
                    </button>
                    <button
                      type="button"
                      aria-label={`Move ${formatQueueItemTitle(item)} down`}
                      disabled={downTarget === null}
                      onClick={() => {
                        if (downTarget !== null) void onReorder(item.id, downTarget);
                      }}
                      className="rounded p-0.5 text-zinc-400 hover:bg-white/10 hover:text-zinc-100 disabled:opacity-25"
                    >
                      <ArrowDown className="h-3 w-3" />
                    </button>
                    <button
                      type="button"
                      aria-label={`Play ${formatQueueItemTitle(item)}`}
                      onClick={() => void onPlayItem(item.id)}
                      className="rounded p-0.5 text-cyan-300 hover:bg-cyan-500/20"
                    >
                      <Play className="h-3 w-3 fill-current" />
                    </button>
                    <button
                      type="button"
                      aria-label={`Remove ${formatQueueItemTitle(item)}`}
                      onClick={() => void onRemove(item.id)}
                      className="rounded p-0.5 text-zinc-400 hover:bg-rose-500/20 hover:text-rose-300"
                    >
                      <X className="h-3 w-3" />
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}

        {queue.items.length > 0 && (
          <div className="flex items-center justify-between gap-2 pt-0.5">
            <button
              type="button"
              disabled={!hasPlayed}
              onClick={() => void onClear(true)}
              className="rounded-md border border-white/10 bg-white/[0.04] px-2 py-0.5 text-[10px] font-medium text-zinc-300 transition-colors hover:bg-white/10 disabled:opacity-35"
            >
              Clear Played
            </button>
            <button
              type="button"
              onClick={() => void onClear(false)}
              className="flex items-center gap-1 rounded-md border border-rose-500/25 bg-rose-500/10 px-2 py-0.5 text-[10px] font-medium text-rose-200 transition-colors hover:bg-rose-500/20"
            >
              <Trash2 className="h-3 w-3" />
              Clear All
            </button>
          </div>
        )}
      </div>
    </CollapsibleSection>
  );
}

export default UpNextQueuePanel;
