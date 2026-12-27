import { useState, type FormEvent } from 'react';
import { Moon, Plus, X } from 'lucide-react';
import type {
  SleepTimerAction,
  SleepTimerMode,
  SleepTimerStateDto,
} from '@floatplay/protocol';
import { CollapsibleSection } from './CollapsibleSection.tsx';
import {
  SLEEP_TIMER_ACTION_OPTIONS,
  SLEEP_TIMER_PRESET_MINUTES,
  formatSleepCountdown,
  formatSleepTimerBadge,
  parseCustomSleepMinutes,
} from '../lib/queueProfiles.ts';

export interface SleepTimerPanelProps {
  sleepTimer: SleepTimerStateDto;
  onStart: (
    mode: SleepTimerMode,
    durationSec?: number | null,
    action?: SleepTimerAction,
  ) => void | Promise<unknown>;
  onExtend: (extraSec: number) => void | Promise<unknown>;
  onCancel: () => void | Promise<unknown>;
  defaultOpen?: boolean;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
}

export function SleepTimerPanel({
  sleepTimer,
  onStart,
  onExtend,
  onCancel,
  defaultOpen = false,
  open,
  onOpenChange,
}: SleepTimerPanelProps) {
  const [selectedAction, setSelectedAction] = useState<SleepTimerAction>(sleepTimer.action);
  const [customMinutes, setCustomMinutes] = useState('');
  const [customError, setCustomError] = useState<string | null>(null);

  const isActive = sleepTimer.mode !== 'off';
  const activeAction = isActive ? sleepTimer.action : selectedAction;

  const handleCustomSubmit = (e: FormEvent) => {
    e.preventDefault();
    const durationSec = parseCustomSleepMinutes(customMinutes);
    if (durationSec === null) {
      setCustomError('Enter 1–1440 minutes.');
      return;
    }
    setCustomError(null);
    setCustomMinutes('');
    void onStart('countdown', durationSec, activeAction);
  };

  const badgeLabel = formatSleepTimerBadge(sleepTimer);

  return (
    <CollapsibleSection
      title="Sleep Timer"
      icon={
        <Moon
          className={`h-3.5 w-3.5 ${
            sleepTimer.fadingOut
              ? 'animate-pulse text-amber-300'
              : isActive
                ? 'text-cyan-300'
                : 'text-zinc-400'
          }`}
        />
      }
      summary={
        sleepTimer.fadingOut
          ? 'Fading audio smoothly…'
          : sleepTimer.mode === 'end_of_episode'
            ? 'Stops after current episode/video'
            : sleepTimer.mode === 'countdown'
              ? `Triggers in ${formatSleepCountdown(sleepTimer.remainingSec)}`
              : sleepTimer.triggered
                ? 'Timer completed'
                : '15s smooth fade before stopping'
      }
      badge={
        badgeLabel ? (
          <span
            className={`rounded px-1.5 py-0.5 font-mono text-[9px] font-semibold ${
              sleepTimer.fadingOut
                ? 'bg-amber-400/20 text-amber-200'
                : 'bg-cyan-400/20 text-cyan-200'
            }`}
          >
            {badgeLabel}
          </span>
        ) : undefined
      }
      defaultOpen={defaultOpen}
      open={open}
      onOpenChange={onOpenChange}
    >
      <div className="space-y-2">
        {/* Active status card + fade progress */}
        {isActive && (
          <div
            className={`space-y-1.5 rounded-lg border px-2 py-1.5 ${
              sleepTimer.fadingOut
                ? 'border-amber-400/45 bg-amber-500/12'
                : 'border-cyan-400/30 bg-cyan-500/10'
            }`}
          >
            <div className="flex items-center justify-between gap-2">
              <div className="min-w-0">
                <div className="text-[11px] font-semibold text-zinc-100">
                  {sleepTimer.mode === 'end_of_episode'
                    ? sleepTimer.fadingOut
                      ? `Ending in ${Math.max(0, Math.ceil(sleepTimer.remainingSec ?? 0))}s`
                      : 'Stop after current episode'
                    : `${formatSleepCountdown(sleepTimer.remainingSec)} remaining`}
                </div>
                <div className="text-[9.5px] text-zinc-300/80">
                  {sleepTimer.fadingOut
                    ? 'Fading volume to 0% (restores afterward)'
                    : `Action: ${
                        SLEEP_TIMER_ACTION_OPTIONS.find((o) => o.id === sleepTimer.action)?.label ??
                        'Pause'
                      }`}
                </div>
              </div>
              <div className="flex shrink-0 items-center gap-1">
                {sleepTimer.mode === 'countdown' && (
                  <button
                    type="button"
                    onClick={() => void onExtend(15 * 60)}
                    className="flex items-center gap-0.5 rounded-md border border-white/12 bg-white/[0.08] px-1.5 py-0.5 text-[10px] font-medium text-zinc-100 hover:bg-white/15"
                  >
                    <Plus className="h-3 w-3" />
                    15m
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => void onCancel()}
                  className="flex items-center gap-0.5 rounded-md border border-rose-400/35 bg-rose-500/15 px-1.5 py-0.5 text-[10px] font-medium text-rose-200 hover:bg-rose-500/25"
                >
                  <X className="h-3 w-3" />
                  Cancel
                </button>
              </div>
            </div>
            {sleepTimer.fadingOut && (
              <div className="h-1.5 w-full overflow-hidden rounded-full bg-black/40">
                <div
                  className="h-full rounded-full bg-amber-300 transition-all duration-200"
                  style={{
                    width: `${Math.round(Math.min(1, Math.max(0, sleepTimer.fadeProgress)) * 100)}%`,
                  }}
                />
              </div>
            )}
          </div>
        )}

        {/* Preset durations + End of Episode */}
        <div className="grid grid-cols-4 gap-1">
          {SLEEP_TIMER_PRESET_MINUTES.map((mins) => (
            <button
              key={mins}
              type="button"
              onClick={() => void onStart('countdown', mins * 60, activeAction)}
              className="rounded-lg border border-white/10 bg-white/[0.04] py-1 text-[11px] font-medium text-zinc-200 transition-colors hover:border-cyan-400/40 hover:bg-cyan-500/15 hover:text-cyan-100"
            >
              {mins}m
            </button>
          ))}
        </div>

        <button
          type="button"
          onClick={() => void onStart('end_of_episode', null, activeAction)}
          className={`w-full rounded-lg border px-2 py-1 text-[11px] font-medium transition-colors ${
            sleepTimer.mode === 'end_of_episode'
              ? 'border-cyan-400/50 bg-cyan-500/20 text-cyan-100'
              : 'border-white/10 bg-white/[0.04] text-zinc-200 hover:border-cyan-400/35 hover:bg-white/[0.08]'
          }`}
        >
          Stop After Current Episode / Video
        </button>

        {/* Custom minutes */}
        <form onSubmit={handleCustomSubmit} className="space-y-1">
          <div className="flex items-center gap-1">
            <input
              type="number"
              min={1}
              max={1440}
              inputMode="numeric"
              value={customMinutes}
              onChange={(e) => {
                setCustomMinutes(e.target.value);
                if (customError) setCustomError(null);
              }}
              placeholder="Custom minutes…"
              aria-label="Custom sleep timer minutes"
              className="h-7 min-w-0 flex-1 rounded-lg border border-white/10 bg-black/40 px-2 text-[11px] text-zinc-100 placeholder:text-zinc-500 focus:border-cyan-400/50 focus:outline-none"
            />
            <button
              type="submit"
              className="h-7 shrink-0 rounded-lg border border-white/12 bg-white/[0.06] px-2.5 text-[10.5px] font-medium text-zinc-100 hover:bg-white/12"
            >
              Set
            </button>
          </div>
          {customError && <p className="text-[10px] text-rose-300">{customError}</p>}
        </form>

        {/* End action selector */}
        <div className="space-y-1">
          <div className="text-[9.5px] font-medium uppercase tracking-wider text-zinc-500">
            When timer ends
          </div>
          <div className="grid grid-cols-4 gap-1">
            {SLEEP_TIMER_ACTION_OPTIONS.map((opt) => (
              <button
                key={opt.id}
                type="button"
                aria-pressed={activeAction === opt.id}
                onClick={() => {
                  setSelectedAction(opt.id);
                  if (sleepTimer.mode === 'end_of_episode') {
                    void onStart('end_of_episode', null, opt.id);
                  } else if (sleepTimer.mode === 'countdown' && sleepTimer.remainingSec) {
                    void onStart('countdown', Math.max(1, sleepTimer.remainingSec), opt.id);
                  }
                }}
                className={`rounded-md border px-1 py-1 text-[9.5px] font-medium transition-colors ${
                  activeAction === opt.id
                    ? 'border-cyan-400/45 bg-cyan-500/20 text-cyan-100'
                    : 'border-white/8 bg-white/[0.03] text-zinc-400 hover:text-zinc-200'
                }`}
              >
                {opt.label}
              </button>
            ))}
          </div>
        </div>
      </div>
    </CollapsibleSection>
  );
}

export interface SleepTimerHudBadgeProps {
  sleepTimer: SleepTimerStateDto;
  onCancel: () => void | Promise<unknown>;
  onOpenPanel?: () => void;
}

/** Compact top-bar pill for `PlayerOverlay.tsx`, collapsing gracefully on `320×180` windows. */
export function SleepTimerHudBadge({
  sleepTimer,
  onCancel,
  onOpenPanel,
}: SleepTimerHudBadgeProps) {
  const label = formatSleepTimerBadge(sleepTimer);
  if (!label) {
    return null;
  }

  return (
    <div
      data-hud-control="true"
      className={`flex shrink-0 items-center gap-1 rounded-full border px-2 py-0.5 text-[10px] font-semibold backdrop-blur-md transition-colors max-[360px]:px-1.5 ${
        sleepTimer.fadingOut
          ? 'animate-pulse border-amber-400/55 bg-amber-950/85 text-amber-200'
          : 'border-cyan-400/35 bg-zinc-950/80 text-cyan-200'
      }`}
    >
      <button
        type="button"
        onClick={() => onOpenPanel?.()}
        title={
          sleepTimer.fadingOut
            ? 'Sleep timer fading out audio (click to manage)'
            : 'Sleep timer active (click to manage)'
        }
        className="flex items-center gap-1"
      >
        <Moon className="h-3 w-3 shrink-0" />
        <span className="font-mono tabular-nums">{label}</span>
      </button>
      <button
        type="button"
        aria-label="Cancel sleep timer"
        title="Cancel sleep timer"
        onClick={() => void onCancel()}
        className="rounded-full p-0.5 hover:bg-white/15"
      >
        <X className="h-2.5 w-2.5" />
      </button>
    </div>
  );
}

export default SleepTimerPanel;
