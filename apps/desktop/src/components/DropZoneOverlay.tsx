import { ListPlus, Play, Subtitles } from 'lucide-react';
import type { DragDropTargetZone } from '../lib/dragDrop.ts';

export interface DropZoneOverlayProps {
  visible: boolean;
  subtitleCount: number;
  mediaCount: number;
  mediaIdle: boolean;
  activeZone: DragDropTargetZone;
}

export function DropZoneOverlay({
  visible,
  subtitleCount,
  mediaCount,
  mediaIdle,
  activeZone,
}: DropZoneOverlayProps) {
  if (!visible) {
    return null;
  }

  const hasSubs = subtitleCount > 0;
  const hasMedia = mediaCount > 0;
  const showSplit = hasMedia && !mediaIdle;

  return (
    <div
      data-drop-overlay="true"
      className="pointer-events-none fixed inset-0 z-50 flex flex-col gap-1.5 bg-zinc-950/65 p-2 backdrop-blur-md"
    >
      {showSplit ? (
        <>
          <div
            className={`flex flex-[1.5] flex-col items-center justify-center rounded-2xl border-2 border-dashed transition-colors ${
              activeZone === 'play'
                ? 'border-cyan-400 bg-cyan-500/20 text-cyan-100'
                : 'border-white/25 bg-white/[0.04] text-zinc-300'
            }`}
          >
            <Play className="h-5 w-5 fill-current [@media(max-height:220px)]:h-4 [@media(max-height:220px)]:w-4" />
            <div className="mt-1 text-xs font-semibold [@media(max-height:220px)]:text-[11px]">
              Play Now
            </div>
            <div className="text-[10px] opacity-80 [@media(max-height:220px)]:hidden">
              {mediaCount === 1
                ? 'Replace current video'
                : `Play 1st & queue ${mediaCount - 1} more`}
              {hasSubs ? ` + attach ${subtitleCount} sub${subtitleCount === 1 ? '' : 's'}` : ''}
            </div>
          </div>

          <div
            className={`flex flex-1 flex-col items-center justify-center rounded-2xl border-2 border-dashed transition-colors ${
              activeZone === 'queue'
                ? 'border-emerald-400 bg-emerald-500/20 text-emerald-100'
                : 'border-white/25 bg-white/[0.04] text-zinc-300'
            }`}
          >
            <ListPlus className="h-5 w-5 [@media(max-height:220px)]:h-4 [@media(max-height:220px)]:w-4" />
            <div className="mt-1 text-xs font-semibold [@media(max-height:220px)]:text-[11px]">
              Add to Queue
            </div>
            <div className="text-[10px] opacity-80 [@media(max-height:220px)]:hidden">
              Append {mediaCount} item{mediaCount === 1 ? '' : 's'} to Up Next
            </div>
          </div>
        </>
      ) : (
        <div className="flex flex-1 flex-col items-center justify-center rounded-2xl border-2 border-dashed border-cyan-400/80 bg-cyan-500/15 px-3 text-center text-cyan-100">
          {hasSubs && !hasMedia ? (
            <>
              <Subtitles className="h-6 w-6 [@media(max-height:220px)]:h-4 [@media(max-height:220px)]:w-4" />
              <div className="mt-1.5 text-xs font-semibold [@media(max-height:220px)]:text-[11px]">
                {mediaIdle
                  ? 'Load a video first to attach subtitles'
                  : `Drop to attach ${subtitleCount} subtitle${subtitleCount === 1 ? '' : 's'}`}
              </div>
              <div className="mt-0.5 text-[10px] text-cyan-200/80 [@media(max-height:220px)]:hidden">
                .srt · .ass · .ssa · .vtt
              </div>
            </>
          ) : hasMedia ? (
            <>
              <Play className="h-6 w-6 fill-current [@media(max-height:220px)]:h-4 [@media(max-height:220px)]:w-4" />
              <div className="mt-1.5 text-xs font-semibold [@media(max-height:220px)]:text-[11px]">
                {mediaCount === 1
                  ? 'Drop to play video'
                  : `Drop to play 1st & queue ${mediaCount - 1} more`}
              </div>
              {hasSubs && (
                <div className="mt-0.5 text-[10px] text-cyan-200/80 [@media(max-height:220px)]:hidden">
                  Plus {subtitleCount} subtitle{subtitleCount === 1 ? '' : 's'}
                </div>
              )}
            </>
          ) : (
            <>
              <Subtitles className="h-5 w-5 text-zinc-300" />
              <div className="mt-1 text-xs font-medium text-zinc-200 [@media(max-height:220px)]:text-[11px]">
                Drop video or subtitle file
              </div>
              <div className="text-[10px] text-zinc-400 [@media(max-height:220px)]:hidden">
                Unsupported file type
              </div>
            </>
          )}
        </div>
      )}
    </div>
  );
}
