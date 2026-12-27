import { Moon, RotateCcw, Sliders, Volume2, VolumeX } from 'lucide-react';
import {
  EQ_BAND_FREQUENCIES_HZ,
  VOLUME_MAX,
  VOLUME_MIN,
  type AudioSettings,
  type EqBandsDb,
  type PartialVideoModifiers,
  type TrackInfo,
} from '@floatplay/protocol';
import {
  EQ_PRESETS,
  formatDelayMs,
  formatEqFrequencyLabel,
  getEqPresetBands,
  stepDelayMs,
  type EqPresetId,
} from '../lib/inspector.ts';
import { CollapsibleSection } from './CollapsibleSection.tsx';

export interface AudioEqSectionProps {
  audio: AudioSettings;
  audioTracks: readonly TrackInfo[];
  onPatchModifiers: (patch: PartialVideoModifiers) => void | Promise<void>;
  onSelectAudioTrack: (trackId: number) => void | Promise<void>;
  onToggleMute: () => void | Promise<void>;
}

function detectActiveEqPreset(bands: EqBandsDb): EqPresetId | null {
  for (const preset of EQ_PRESETS) {
    if (preset.bands.every((gain, idx) => Math.abs(gain - (bands[idx] ?? 0)) < 0.25)) {
      return preset.id;
    }
  }
  return null;
}

export function AudioEqSection({
  audio,
  audioTracks,
  onPatchModifiers,
  onSelectAudioTrack,
  onToggleMute,
}: AudioEqSectionProps) {
  const activePreset = detectActiveEqPreset(audio.eqBandsDb);
  const selectedTrack = audioTracks.find((tr) => tr.selected);
  const isFlat = activePreset === 'flat';
  const activeEqLabel = activePreset
    ? (EQ_PRESETS.find((p) => p.id === activePreset)?.label ?? 'Custom')
    : 'Custom';

  const setBand = (index: number, db: number) => {
    const next = [...audio.eqBandsDb] as EqBandsDb;
    next[index] = db;
    void onPatchModifiers({ audio: { eqBandsDb: next } });
  };

  return (
    <div className="space-y-2.5">
      {/* Volume & Night Mode */}
      <CollapsibleSection
        title="Volume & Night Mode"
        icon={
          audio.volume === 0 ? (
            <VolumeX className="h-3.5 w-3.5 text-rose-300" />
          ) : (
            <Volume2 className="h-3.5 w-3.5 text-cyan-300" />
          )
        }
        defaultOpen={true}
        summary={`${Math.round(audio.volume)}%${audio.nightMode ? ' · Night Mode' : ''}`}
        headerAction={
          <button
            type="button"
            onClick={() => void onToggleMute()}
            className="rounded border border-white/10 bg-white/5 px-1.5 py-0.5 text-[10px] text-zinc-300 hover:bg-white/10 hover:text-white"
          >
            {audio.volume === 0 ? 'Unmute' : 'Mute'}
          </button>
        }
      >
        <div className="space-y-2.5">
          <div>
            <div className="mb-1 flex items-center justify-between text-[10px]">
              <span className="text-zinc-400">Output Volume (up to 300% boost)</span>
              <span
                className={`font-mono ${
                  audio.volume > 100 ? 'text-amber-300' : 'text-cyan-300'
                }`}
              >
                {Math.round(audio.volume)}%
              </span>
            </div>
            <input
              type="range"
              aria-label="Audio output volume"
              min={VOLUME_MIN}
              max={VOLUME_MAX}
              step={1}
              value={audio.volume}
              onChange={(e) =>
                void onPatchModifiers({ audio: { volume: Number(e.target.value) } })
              }
              className="fp-slider w-full"
            />
          </div>

          <div className="flex items-center justify-between gap-2 border-t border-white/10 pt-2">
            <div className="flex items-center gap-1.5">
              <Moon className="h-3.5 w-3.5 text-indigo-300" />
              <div>
                <div className="text-[11px] font-medium text-zinc-200">Night Mode</div>
                <div className="text-[9px] text-zinc-400">
                  Dynamic loudness boost (dynaudnorm)
                </div>
              </div>
            </div>
            <button
              type="button"
              role="switch"
              aria-label="Night Mode"
              aria-checked={audio.nightMode}
              onClick={() =>
                void onPatchModifiers({ audio: { nightMode: !audio.nightMode } })
              }
              className={`shrink-0 rounded-full border px-2.5 py-0.5 text-[10px] font-semibold ${
                audio.nightMode
                  ? 'border-indigo-400/45 bg-indigo-500/25 text-indigo-100'
                  : 'border-white/10 bg-white/10 text-zinc-400'
              }`}
            >
              {audio.nightMode ? 'On' : 'Off'}
            </button>
          </div>
        </div>
      </CollapsibleSection>

      {/* Audio Sync Delay */}
      <CollapsibleSection
        title="Audio Sync Delay"
        defaultOpen={true}
        summary={formatDelayMs(audio.delayMs)}
        headerAction={
          audio.delayMs !== 0 ? (
            <button
              type="button"
              onClick={() => void onPatchModifiers({ audio: { delayMs: 0 } })}
              className="rounded border border-white/10 bg-white/5 px-1.5 py-0.5 text-[10px] text-zinc-300 hover:bg-white/10 hover:text-white"
            >
              Reset
            </button>
          ) : undefined
        }
      >
        <div className="flex items-center justify-between gap-1.5">
          <button
            type="button"
            onClick={() =>
              void onPatchModifiers({
                audio: { delayMs: stepDelayMs(audio.delayMs, -100, -10000, 10000) },
              })
            }
            className="rounded border border-white/10 bg-white/5 px-1.5 py-1 text-[10px] hover:bg-white/10"
          >
            -100
          </button>
          <button
            type="button"
            onClick={() =>
              void onPatchModifiers({
                audio: { delayMs: stepDelayMs(audio.delayMs, -50, -10000, 10000) },
              })
            }
            className="rounded border border-white/10 bg-white/5 px-2 py-1 text-[10px] hover:bg-white/10"
          >
            -50ms
          </button>
          <button
            type="button"
            onClick={() => void onPatchModifiers({ audio: { delayMs: 0 } })}
            className="min-w-[60px] text-center font-mono text-[11px] text-cyan-300 hover:text-cyan-200"
          >
            {formatDelayMs(audio.delayMs)}
          </button>
          <button
            type="button"
            onClick={() =>
              void onPatchModifiers({
                audio: { delayMs: stepDelayMs(audio.delayMs, 50, -10000, 10000) },
              })
            }
            className="rounded border border-white/10 bg-white/5 px-2 py-1 text-[10px] hover:bg-white/10"
          >
            +50ms
          </button>
          <button
            type="button"
            onClick={() =>
              void onPatchModifiers({
                audio: { delayMs: stepDelayMs(audio.delayMs, 100, -10000, 10000) },
              })
            }
            className="rounded border border-white/10 bg-white/5 px-1.5 py-1 text-[10px] hover:bg-white/10"
          >
            +100
          </button>
        </div>
        <p className="mt-1.5 text-[9.5px] text-zinc-500">
          Saved per episode/movie on Stremio without affecting other titles.
        </p>
      </CollapsibleSection>

      {/* 10-Band Graphic Equalizer + Presets */}
      <CollapsibleSection
        title="10-Band Equalizer"
        icon={<Sliders className="h-3.5 w-3.5 text-emerald-300" />}
        defaultOpen={true}
        summary={activeEqLabel}
        headerAction={
          !isFlat ? (
            <button
              type="button"
              onClick={() =>
                void onPatchModifiers({ audio: { eqBandsDb: getEqPresetBands('flat') } })
              }
              className="flex items-center gap-0.5 rounded border border-white/10 bg-white/5 px-1.5 py-0.5 text-[10px] text-zinc-300 hover:bg-white/10 hover:text-white"
            >
              <RotateCcw className="h-2.5 w-2.5" />
              Flat
            </button>
          ) : undefined
        }
      >
        <div className="mb-2.5 flex flex-wrap gap-1">
          {EQ_PRESETS.map((preset) => {
            const active = activePreset === preset.id;
            return (
              <button
                key={preset.id}
                type="button"
                onClick={() =>
                  void onPatchModifiers({
                    audio: { eqBandsDb: getEqPresetBands(preset.id) },
                  })
                }
                className={`rounded-md border px-2 py-0.5 text-[10px] font-medium transition-colors ${
                  active
                    ? 'border-cyan-400/45 bg-cyan-400/20 text-cyan-200'
                    : 'border-white/10 bg-white/5 text-zinc-300 hover:bg-white/10'
                }`}
              >
                {preset.label}
              </button>
            );
          })}
        </div>

        <div className="space-y-1">
          {EQ_BAND_FREQUENCIES_HZ.map((hz, idx) => {
            const db = audio.eqBandsDb[idx] ?? 0;
            return (
              <div key={hz} className="flex items-center gap-2 text-[10px]">
                <span className="w-8 shrink-0 font-mono text-zinc-400">
                  {formatEqFrequencyLabel(hz)}
                </span>
                <input
                  type="range"
                  aria-label={`EQ ${formatEqFrequencyLabel(hz)} Hz`}
                  min={-12}
                  max={12}
                  step={0.5}
                  value={db}
                  onChange={(e) => setBand(idx, Number(e.target.value))}
                  className="fp-slider min-w-0 flex-1"
                />
                <span
                  className={`w-10 shrink-0 text-right font-mono tabular-nums ${
                    Math.abs(db) < 0.1
                      ? 'text-zinc-500'
                      : db > 0
                        ? 'text-emerald-300'
                        : 'text-amber-300'
                  }`}
                >
                  {db > 0 ? `+${db.toFixed(1)}` : db.toFixed(1)}
                </span>
              </div>
            );
          })}
        </div>
      </CollapsibleSection>

      {/* Quick Audio Track Switcher when multiple audio streams exist */}
      {audioTracks.length > 1 && (
        <CollapsibleSection
          title="Active Audio Track"
          defaultOpen={false}
          count={audioTracks.length}
          summary={
            selectedTrack
              ? (selectedTrack.title ?? selectedTrack.lang ?? `Track ${selectedTrack.id}`)
              : 'Default'
          }
        >
          <div className="space-y-1">
            {audioTracks.map((tr) => (
              <button
                key={tr.id}
                type="button"
                onClick={() => void onSelectAudioTrack(tr.id)}
                className={`flex w-full items-center justify-between rounded-lg border px-2 py-1 text-left text-[11px] ${
                  tr.selected
                    ? 'border-cyan-400/50 bg-cyan-400/15 text-cyan-100'
                    : 'border-white/10 bg-white/5 text-zinc-300 hover:bg-white/10'
                }`}
              >
                <span className="truncate">{tr.title ?? tr.lang ?? `Track ${tr.id}`}</span>
                <span className="shrink-0 font-mono text-[9px] text-zinc-400">
                  {tr.lang ?? ''} {tr.channels ? `${tr.channels}ch` : ''}
                </span>
              </button>
            ))}
          </div>
        </CollapsibleSection>
      )}
    </div>
  );
}
