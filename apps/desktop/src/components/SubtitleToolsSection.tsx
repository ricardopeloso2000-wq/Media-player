import { useState } from 'react';
import { Palette, RotateCcw, Search, Subtitles, Upload } from 'lucide-react';
import {
  DEFAULT_SUBTITLE_STYLE_SETTINGS,
  SUBTITLE_OUTLINE_MAX,
  SUBTITLE_OUTLINE_MIN,
  SUBTITLE_POS_MAX,
  SUBTITLE_POS_MIN,
  SUBTITLE_SCALE_MAX,
  SUBTITLE_SCALE_MIN,
  type PartialVideoModifiers,
  type SubtitleSearchResult,
  type SubtitleStyleSettings,
  type TrackInfo,
} from '@floatplay/protocol';
import { formatTimestamp } from '../lib/timeline.ts';
import type { AvailableSubtitleDto } from '../lib/ipc.ts';
import { CollapsibleSection } from './CollapsibleSection.tsx';

export interface SubtitleToolsSectionProps {
  subtitleStyle: SubtitleStyleSettings;
  subTracks: readonly TrackInfo[];
  availableSubtitles: readonly AvailableSubtitleDto[];
  secondarySubId: number | null;
  searchResult: SubtitleSearchResult | null;
  searchLoading: boolean;
  onPatchModifiers: (patch: PartialVideoModifiers) => void | Promise<void>;
  onSelectSecondarySubtitle: (trackId: number | null) => void | Promise<void>;
  onLoadAvailableSecondarySubtitle: (subId: string) => void | Promise<void>;
  onSearchDialogue: (
    query: string,
    target: 'primary' | 'secondary',
  ) => void | Promise<void>;
  onJumpToTime: (timeSec: number) => void | Promise<void>;
}

const SUB_COLOR_SWATCHES: ReadonlyArray<{ hex: string; label: string }> = [
  { hex: '#FFFFFFFF', label: 'White' },
  { hex: '#FFFFE066', label: 'Yellow' },
  { hex: '#FF67E8F9', label: 'Cyan' },
  { hex: '#FF86EFAC', label: 'Green' },
];

export function SubtitleToolsSection({
  subtitleStyle,
  subTracks,
  availableSubtitles,
  secondarySubId,
  searchResult,
  searchLoading,
  onPatchModifiers,
  onSelectSecondarySubtitle,
  onLoadAvailableSecondarySubtitle,
  onSearchDialogue,
  onJumpToTime,
}: SubtitleToolsSectionProps) {
  const [dialogueQuery, setDialogueQuery] = useState('');
  const [searchTarget, setSearchTarget] = useState<'primary' | 'secondary'>('primary');
  const [secondaryLoadingId, setSecondaryLoadingId] = useState<string | null>(null);
  const [secondaryError, setSecondaryError] = useState<string | null>(null);

  const activeSecondaryTrack =
    secondarySubId !== null
      ? subTracks.find((tr) => tr.id === secondarySubId)
      : undefined;
  const activeSecondaryLabel = activeSecondaryTrack
    ? (activeSecondaryTrack.title ??
      activeSecondaryTrack.lang ??
      `Track ${activeSecondaryTrack.id}`)
    : 'Off';

  const patchStyle = (patch: Partial<SubtitleStyleSettings>) => {
    void onPatchModifiers({ subtitle: patch });
  };

  return (
    <div className="space-y-2.5">
      {/* Dual Subtitles (secondary-sid) */}
      <CollapsibleSection
        title="Dual Subtitle (Secondary)"
        icon={<Subtitles className="h-3.5 w-3.5 text-violet-300" />}
        defaultOpen={secondarySubId !== null}
        summary={activeSecondaryLabel}
        headerAction={
          secondarySubId !== null ? (
            <button
              type="button"
              onClick={() => void onSelectSecondarySubtitle(null)}
              className="rounded border border-white/10 bg-white/5 px-1.5 py-0.5 text-[10px] text-zinc-300 hover:bg-white/10 hover:text-white"
            >
              Off
            </button>
          ) : undefined
        }
      >
        <div className="space-y-1.5">
          {subTracks.length === 0 && availableSubtitles.length === 0 ? (
            <p className="text-[10px] text-zinc-500">
              No subtitle tracks available for dual display.
            </p>
          ) : (
            <div className="space-y-1">
              {subTracks.map((tr) => {
                const isSecondary = secondarySubId === tr.id;
                const isPrimary = tr.selected;
                return (
                  <button
                    key={tr.id}
                    type="button"
                    onClick={() =>
                      void onSelectSecondarySubtitle(isSecondary ? null : tr.id)
                    }
                    className={`flex w-full items-center justify-between rounded-lg border px-2 py-1 text-left text-[10px] transition-colors ${
                      isSecondary
                        ? 'border-violet-400/50 bg-violet-500/20 text-violet-100'
                        : 'border-white/10 bg-white/5 text-zinc-300 hover:bg-white/10'
                    }`}
                  >
                    <span className="min-w-0 flex-1 truncate">
                      {tr.title ?? tr.lang ?? `Subtitle ${tr.id}`}
                    </span>
                    <span className="ml-1.5 shrink-0 font-mono text-[9px] text-zinc-400">
                      {isSecondary ? '2nd' : isPrimary ? '1st' : (tr.lang ?? '')}
                    </span>
                  </button>
                );
              })}
            </div>
          )}

          {availableSubtitles.length > 0 && (
            <CollapsibleSection
              variant="nested"
              title="Available (Secondary)"
              count={availableSubtitles.length}
              defaultOpen={false}
            >
              <div className="fp-scroll max-h-36 space-y-1 overflow-y-auto pr-0.5">
                {availableSubtitles.map((sub) => {
                  const loadedTrack =
                    sub.loadedTrackId != null
                      ? subTracks.find((tr) => tr.id === sub.loadedTrackId)
                      : undefined;
                  const isSecondary =
                    loadedTrack !== undefined && secondarySubId === loadedTrack.id;
                  const isLoading = secondaryLoadingId === sub.id;
                  return (
                    <button
                      key={sub.id}
                      type="button"
                      disabled={isLoading}
                      onClick={() => {
                        setSecondaryError(null);
                        if (loadedTrack) {
                          void onSelectSecondarySubtitle(
                            isSecondary ? null : loadedTrack.id,
                          );
                          return;
                        }
                        setSecondaryLoadingId(sub.id);
                        void Promise.resolve(onLoadAvailableSecondarySubtitle(sub.id))
                          .catch((err) => {
                            setSecondaryError(
                              err instanceof Error ? err.message : String(err),
                            );
                          })
                          .finally(() => {
                            setSecondaryLoadingId((curr) =>
                              curr === sub.id ? null : curr,
                            );
                          });
                      }}
                      className={`flex w-full items-center justify-between gap-2 rounded-lg border px-2 py-1 text-left text-[10px] disabled:opacity-60 ${
                        isSecondary
                          ? 'border-violet-400/50 bg-violet-500/20 text-violet-100'
                          : 'border-white/10 bg-black/30 text-zinc-300 hover:bg-white/10'
                      }`}
                    >
                      <span className="min-w-0 flex-1 truncate">{sub.label}</span>
                      <span className="shrink-0 font-mono text-[9px] text-zinc-400">
                        {isLoading ? 'Loading…' : isSecondary ? '2nd' : sub.lang}
                      </span>
                    </button>
                  );
                })}
              </div>
            </CollapsibleSection>
          )}

          {secondaryError && (
            <div className="rounded-lg border border-rose-500/30 bg-rose-500/10 px-2 py-1 text-[10px] text-rose-200">
              {secondaryError}
            </div>
          )}

          <div className="border-t border-white/10 pt-2 text-[10px]">
            <div className="mb-1 flex items-center justify-between">
              <span className="text-zinc-400">Secondary Position (Top ↔ Bottom)</span>
              <span className="font-mono text-violet-200">
                {Math.round(subtitleStyle.secondaryPos)}%
              </span>
            </div>
            <input
              type="range"
              aria-label="Secondary subtitle vertical position"
              min={SUBTITLE_POS_MIN}
              max={SUBTITLE_POS_MAX}
              step={1}
              value={subtitleStyle.secondaryPos}
              onChange={(e) =>
                patchStyle({ secondaryPos: Number(e.target.value) })
              }
              className="fp-slider w-full"
            />
          </div>
        </div>
      </CollapsibleSection>

      {/* Subtitle Styling & PiP Auto-Scaling */}
      <CollapsibleSection
        title="Subtitle Style & PiP Scale"
        icon={<Palette className="h-3.5 w-3.5 text-cyan-300" />}
        defaultOpen={false}
        summary={`${subtitleStyle.scale.toFixed(2)}× · Pos ${Math.round(subtitleStyle.pos)}%${
          subtitleStyle.autoScalePip ? ' · PiP Auto' : ''
        }`}
        headerAction={
          <button
            type="button"
            title="Reset subtitle styling"
            onClick={() => patchStyle({ ...DEFAULT_SUBTITLE_STYLE_SETTINGS })}
            className="rounded border border-white/10 bg-white/5 p-1 text-zinc-400 hover:bg-white/10 hover:text-white"
          >
            <RotateCcw className="h-3 w-3" />
          </button>
        }
      >
        <div className="space-y-2 text-[10px]">
          <div>
            <div className="mb-0.5 flex items-center justify-between">
              <span className="text-zinc-400">Scale</span>
              <span className="font-mono text-cyan-300">
                {subtitleStyle.scale.toFixed(2)}×
              </span>
            </div>
            <input
              type="range"
              aria-label="Subtitle scale"
              min={SUBTITLE_SCALE_MIN}
              max={SUBTITLE_SCALE_MAX}
              step={0.05}
              value={subtitleStyle.scale}
              onChange={(e) => patchStyle({ scale: Number(e.target.value) })}
              className="fp-slider w-full"
            />
          </div>

          <div>
            <div className="mb-0.5 flex items-center justify-between">
              <span className="text-zinc-400">Vertical Position</span>
              <span className="font-mono text-zinc-200">
                {Math.round(subtitleStyle.pos)}%
              </span>
            </div>
            <input
              type="range"
              aria-label="Subtitle vertical position"
              min={SUBTITLE_POS_MIN}
              max={SUBTITLE_POS_MAX}
              step={1}
              value={subtitleStyle.pos}
              onChange={(e) => patchStyle({ pos: Number(e.target.value) })}
              className="fp-slider w-full"
            />
          </div>

          <div>
            <div className="mb-0.5 flex items-center justify-between">
              <span className="text-zinc-400">Background Box Opacity</span>
              <span className="font-mono text-zinc-200">
                {Math.round(subtitleStyle.bgOpacity * 100)}%
              </span>
            </div>
            <input
              type="range"
              aria-label="Subtitle background opacity"
              min={0}
              max={1}
              step={0.05}
              value={subtitleStyle.bgOpacity}
              onChange={(e) => patchStyle({ bgOpacity: Number(e.target.value) })}
              className="fp-slider w-full"
            />
          </div>

          <div>
            <div className="mb-0.5 flex items-center justify-between">
              <span className="text-zinc-400">Outline Thickness</span>
              <span className="font-mono text-zinc-200">
                {subtitleStyle.outlineSize.toFixed(1)}
              </span>
            </div>
            <input
              type="range"
              aria-label="Subtitle outline size"
              min={SUBTITLE_OUTLINE_MIN}
              max={SUBTITLE_OUTLINE_MAX}
              step={0.5}
              value={subtitleStyle.outlineSize}
              onChange={(e) => patchStyle({ outlineSize: Number(e.target.value) })}
              className="fp-slider w-full"
            />
          </div>

          <div className="flex items-center justify-between gap-2 pt-0.5">
            <span className="text-zinc-400">Text Color</span>
            <div className="flex items-center gap-1">
              {SUB_COLOR_SWATCHES.map((swatch) => {
                const active =
                  subtitleStyle.color.toUpperCase() === swatch.hex.toUpperCase();
                return (
                  <button
                    key={swatch.hex}
                    type="button"
                    title={swatch.label}
                    aria-label={`Subtitle color ${swatch.label}`}
                    onClick={() => patchStyle({ color: swatch.hex })}
                    className={`h-4 w-4 rounded-full border transition-transform ${
                      active
                        ? 'scale-110 border-cyan-400 ring-1 ring-cyan-300/60'
                        : 'border-white/25'
                    }`}
                    style={{ backgroundColor: `#${swatch.hex.slice(3)}` }}
                  />
                );
              })}
            </div>
          </div>

          <div className="flex items-center justify-between gap-2 border-t border-white/10 pt-2">
            <div>
              <div className="text-[11px] font-medium text-zinc-200">
                Auto-Scale for Small PiP
              </div>
              <div className="text-[9px] text-zinc-400">
                Boosts legibility below 480px height
              </div>
            </div>
            <button
              type="button"
              role="switch"
              aria-label="Auto-scale subtitles for small PiP windows"
              aria-checked={subtitleStyle.autoScalePip}
              onClick={() =>
                patchStyle({ autoScalePip: !subtitleStyle.autoScalePip })
              }
              className={`shrink-0 rounded-full border px-2.5 py-0.5 text-[10px] font-semibold ${
                subtitleStyle.autoScalePip
                  ? 'border-cyan-400/45 bg-cyan-500/20 text-cyan-200'
                  : 'border-white/10 bg-white/10 text-zinc-400'
              }`}
            >
              {subtitleStyle.autoScalePip ? 'On' : 'Off'}
            </button>
          </div>
        </div>
      </CollapsibleSection>

      {/* Dialogue Search (Jump to Line) */}
      <CollapsibleSection
        title="Dialogue Search"
        icon={<Search className="h-3.5 w-3.5 text-amber-300" />}
        defaultOpen={false}
        count={searchResult && searchResult.hits.length > 0 ? searchResult.hits.length : undefined}
        summary={
          searchResult
            ? searchResult.searchable
              ? `${searchResult.totalCues} cues indexed`
              : (searchResult.reason ?? 'External sub required')
            : 'Jump straight to a spoken line'
        }
      >
        <form
          className="flex gap-1"
          onSubmit={(e) => {
            e.preventDefault();
            if (!dialogueQuery.trim()) return;
            const effectiveSearchTarget =
              secondarySubId !== null ? searchTarget : 'primary';
            void onSearchDialogue(dialogueQuery.trim(), effectiveSearchTarget);
          }}
        >
          <input
            type="text"
            value={dialogueQuery}
            onChange={(e) => setDialogueQuery(e.target.value)}
            placeholder="Search spoken dialogue…"
            className="min-w-0 flex-1 rounded-lg border border-white/10 bg-black/40 px-2 py-1 text-[11px] text-zinc-100 placeholder:text-zinc-500 focus:border-cyan-400/40 focus:outline-none"
          />
          {secondarySubId !== null && (
            <select
              aria-label="Dialogue search track"
              value={searchTarget}
              onChange={(e) =>
                setSearchTarget(e.target.value === 'secondary' ? 'secondary' : 'primary')
              }
              className="rounded-lg border border-white/10 bg-black/50 px-1.5 py-1 text-[10px] text-zinc-200"
            >
              <option value="primary">1st</option>
              <option value="secondary">2nd</option>
            </select>
          )}
          <button
            type="submit"
            disabled={searchLoading || !dialogueQuery.trim()}
            className="shrink-0 rounded-lg bg-cyan-500/20 px-2.5 py-1 text-[10px] font-semibold text-cyan-200 hover:bg-cyan-500/30 disabled:opacity-50"
          >
            {searchLoading ? '…' : 'Find'}
          </button>
        </form>

        {searchResult && !searchResult.searchable && (
          <p className="mt-2 rounded-lg border border-amber-400/25 bg-amber-500/10 px-2 py-1.5 text-[10px] text-amber-200">
            {searchResult.reason ??
              'Dialogue search requires an external or downloaded subtitle file.'}
          </p>
        )}

        {searchResult?.searchable && (
          <div className="mt-2 space-y-1">
            {searchResult.hits.length === 0 ? (
              <p className="text-[10px] text-zinc-500">
                No matching dialogue cues found.
              </p>
            ) : (
              <div className="fp-scroll max-h-40 space-y-1 overflow-y-auto pr-0.5">
                {searchResult.hits.map((hit) => (
                  <button
                    key={`${hit.index}-${hit.startSec}`}
                    type="button"
                    onClick={() => void onJumpToTime(hit.startSec)}
                    className="flex w-full items-start gap-2 rounded-lg border border-white/8 bg-white/[0.04] px-2 py-1 text-left transition-colors hover:border-cyan-400/35 hover:bg-white/[0.08]"
                  >
                    <span className="shrink-0 font-mono text-[10px] tabular-nums text-cyan-300">
                      {formatTimestamp(hit.startSec)}
                    </span>
                    <span className="min-w-0 flex-1 text-[10px] leading-snug text-zinc-200">
                      {hit.text}
                    </span>
                  </button>
                ))}
              </div>
            )}
          </div>
        )}
      </CollapsibleSection>

      {/* Drag & Drop hint */}
      <div className="flex items-center gap-1.5 rounded-lg border border-dashed border-white/12 bg-white/[0.02] px-2.5 py-1.5 text-[10px] text-zinc-400">
        <Upload className="h-3 w-3 shrink-0 text-cyan-300/80" />
        <span>Drag &amp; drop `.srt`, `.ass`, `.ssa`, or `.vtt` onto the player to attach</span>
      </div>
    </div>
  );
}
