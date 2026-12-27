import { Loader2, Users } from 'lucide-react';
import type { WatchTogetherState } from './WatchTogetherSection.tsx';

export interface WatchTogetherPillProps {
  state: WatchTogetherState;
  onClick?: () => void;
  className?: string;
}

/**
 * Compact frosted-glass status pill shown in PlayerOverlay's top bar when a
 * Watch-Together room is active. Collapses cleanly to dot + icon + count on
 * narrow PiP windows (e.g. `320×180`).
 */
export function WatchTogetherPill({
  state,
  onClick,
  className = '',
}: WatchTogetherPillProps) {
  if (state.status === 'disconnected') {
    return null;
  }

  const isBufferingWait = state.bufferingPeers.length > 0;
  const isReconnecting = state.status === 'reconnecting' || state.status === 'connecting';
  const isError = state.status === 'error';

  const dotClass = isError
    ? 'bg-rose-400'
    : isReconnecting || isBufferingWait
      ? 'bg-amber-400 animate-pulse'
      : 'bg-emerald-400';

  const borderClass = isError
    ? 'border-rose-400/35 text-rose-200'
    : isReconnecting || isBufferingWait
      ? 'border-amber-400/35 text-amber-100'
      : 'border-emerald-400/25 text-emerald-100';

  const roomLabel = state.displayRoomCode ?? state.roomCode ?? 'Room';
  const titleText = isError
    ? `Watch Together error: ${state.error ?? 'Disconnected'}`
    : isReconnecting
      ? `Reconnecting to Watch Together room ${roomLabel}…`
      : isBufferingWait
        ? `Waiting for ${state.bufferingPeers.join(', ')} to buffer`
        : `Watch Together · ${roomLabel} (${state.participants.length} watching)`;

  return (
    <button
      type="button"
      data-hud-control="true"
      title={titleText}
      aria-label={titleText}
      onClick={onClick}
      className={`flex shrink-0 items-center gap-1 rounded-full border bg-zinc-950/78 px-2 py-1 text-[10px] font-medium shadow-xl backdrop-blur-xl transition-colors hover:bg-zinc-900/90 ${borderClass} ${className}`.trim()}
    >
      {isReconnecting || isBufferingWait ? (
        <Loader2 className="h-2.5 w-2.5 shrink-0 animate-spin text-amber-300" />
      ) : (
        <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${dotClass}`} />
      )}
      <Users className="h-3 w-3 shrink-0" />
      <span className="font-mono text-[10px] leading-none">
        {state.participants.length}
      </span>
      <span className="hidden max-w-[92px] truncate sm:inline">
        {isBufferingWait
          ? 'Buffering'
          : isReconnecting
            ? 'Sync…'
            : isError
              ? 'Error'
              : roomLabel}
      </span>
    </button>
  );
}
