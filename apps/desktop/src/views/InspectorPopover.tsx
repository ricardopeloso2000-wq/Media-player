import { useEffect, useState } from 'react';
import {
  AudioLines,
  Bookmark as BookmarkIcon,
  Check,
  Crop,
  FlipHorizontal,
  FlipVertical,
  Gamepad2,
  Keyboard,
  Plus,
  RefreshCw,
  Repeat,
  RotateCcw,
  RotateCw,
  Search,
  ShieldAlert,
  ShieldCheck,
  Sparkles,
  Sun,
  Trash2,
  Tv,
  X,
  Zap,
} from 'lucide-react';
import {
  ASPECT_RATIO_PRESETS,
  EQ_BAND_FREQUENCIES_HZ,
  SPEED_MAX,
  SPEED_MIN,
  VOLUME_MAX,
  VOLUME_MIN,
  type EqBandsDb,
} from '@floatplay/protocol';
import {
  EQ_PRESETS,
  SHADER_CARDS,
  formatDelayMs,
  formatEqFrequencyLabel,
  formatZoomMultiplier,
  getEqPresetBands,
  parseCropInputs,
  stepDelayMs,
  type InspectorTabId,
} from '../lib/inspector.ts';
import type {
  DesktopBridgeSnapshot,
  FloatPlayDesktopBridge,
} from '../lib/ipc.ts';
import { formatTimestamp } from '../lib/timeline.ts';

export interface InspectorPopoverProps {
  bridge: FloatPlayDesktopBridge;
  snapshot: DesktopBridgeSnapshot;
  standaloneWindow?: boolean;
  initialTab?: InspectorTabId;
  onClose?: () => void;
}

const TABS: Array<{ id: InspectorTabId; label: string; icon: typeof Zap }> = [
  { id: 'speed', label: 'Speed', icon: Zap },
  { id: 'transform', label: 'Crop', icon: Crop },
  { id: 'color', label: 'Color', icon: Sun },
  { id: 'audio', label: 'Audio', icon: AudioLines },
  { id: 'sync', label: 'Sync', icon: Tv },
];

export function InspectorPopover({
  bridge,
  snapshot,
  standaloneWindow = false,
  initialTab,
  onClose,
}: InspectorPopoverProps) {
  const { state, bookmarks, games, skipPrefs, trakt, openSubtitlesResults, openSubtitlesLoading } =
    snapshot;
  const mods = state.modifiers;

  const [activeTab, setActiveTab] = useState<InspectorTabId>(
    initialTab ?? snapshot.inspectorTab ?? 'speed',
  );
  const [bookmarkLabel, setBookmarkLabel] = useState('');
  const [cropW, setCropW] = useState('1920');
  const [cropH, setCropH] = useState('804');
  const [cropX, setCropX] = useState('0');
  const [cropY, setCropY] = useState('138');
  const [subQuery, setSubQuery] = useState('');
  const [gameAttachError, setGameAttachError] = useState<string | null>(null);

  useEffect(() => {
    if (initialTab) {
      setActiveTab(initialTab);
    }
  }, [initialTab]);

  useEffect(() => {
    setActiveTab(snapshot.inspectorTab);
  }, [snapshot.inspectorTab]);

  useEffect(() => {
    if (mods.crop && mods.crop !== 'auto') {
      setCropW(String(mods.crop.w));
      setCropH(String(mods.crop.h));
      setCropX(String(mods.crop.x));
      setCropY(String(mods.crop.y));
    }
  }, [mods.crop]);

  const audioTracks = state.tracks.filter((t) => t.type === 'audio');
  const subTracks = state.tracks.filter((t) => t.type === 'sub');

  const handleClose = () => {
    if (onClose) {
      onClose();
    } else {
      void bridge.toggleInspector(false);
    }
  };

  const selectTab = (tab: InspectorTabId) => {
    setActiveTab(tab);
    bridge.setInspectorTab(tab);
  };

  return (
    <aside
      data-hud-control="true"
      aria-label="FloatPlay Inspector"
      className={`flex flex-col overflow-hidden border border-white/12 bg-zinc-950/92 text-zinc-100 shadow-[0_24px_60px_rgba(0,0,0,0.8)] backdrop-blur-2xl ${
        standaloneWindow
          ? 'h-full w-full rounded-2xl'
          : 'h-[440px] w-[340px] rounded-2xl'
      }`}
    >
      {/* Header + Drag Handle */}
      <div
        data-tauri-drag-region
        className="flex items-center justify-between border-b border-white/10 px-3 py-2"
      >
        <div className="pointer-events-none min-w-0">
          <div className="flex items-center gap-1.5">
            <Sparkles className="h-3.5 w-3.5 text-cyan-400" />
            <span className="text-xs font-semibold tracking-tight text-white">
              Inspector
            </span>
          </div>
          <p className="max-w-[200px] truncate text-[10px] text-zinc-400">
            {state.media?.title ?? 'No media loaded'}
          </p>
        </div>

        <div className="flex items-center gap-1">
          <button
            type="button"
            title="Reset all modifiers"
            onClick={() => void bridge.resetModifiers()}
            className="flex items-center gap-1 rounded-lg border border-white/10 bg-white/5 px-2 py-1 text-[10px] font-medium text-zinc-300 hover:bg-white/10 hover:text-white"
          >
            <RotateCcw className="h-3 w-3" />
            Reset
          </button>
          <button
            type="button"
            aria-label="Close Inspector"
            onClick={handleClose}
            className="rounded-lg p-1 text-zinc-400 hover:bg-white/10 hover:text-white"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      {/* 5-Tab Navigation Bar */}
      <div
        role="tablist"
        aria-label="Inspector sections"
        className="grid grid-cols-5 gap-1 border-b border-white/10 bg-white/[0.02] p-1.5"
      >
        {TABS.map(({ id, label, icon: Icon }) => {
          const active = activeTab === id;
          return (
            <button
              key={id}
              role="tab"
              type="button"
              aria-selected={active}
              onClick={() => selectTab(id)}
              className={`flex flex-col items-center justify-center gap-0.5 rounded-xl py-1.5 text-[10px] font-medium transition-colors ${
                active
                  ? 'bg-cyan-400/20 text-cyan-200 border border-cyan-400/35'
                  : 'text-zinc-400 hover:bg-white/8 hover:text-zinc-200 border border-transparent'
              }`}
            >
              <Icon className="h-3.5 w-3.5" />
              <span>{label}</span>
            </button>
          );
        })}
      </div>

      {/* Scrollable Tab Body */}
      <div className="fp-scroll min-h-0 flex-1 overflow-y-auto p-3 text-xs">
        {/* TAB 1: SPEED & SKIP */}
        {activeTab === 'speed' && (
          <div className="space-y-3">
            {/* Speed slider + presets */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="mb-1.5 flex items-center justify-between">
                <span className="font-medium text-zinc-200">Playback Speed</span>
                <span className="font-mono text-xs font-semibold text-cyan-300">
                  {mods.speed.toFixed(2)}×
                </span>
              </div>
              <input
                type="range"
                aria-label="Playback speed"
                min={SPEED_MIN}
                max={SPEED_MAX}
                step={0.05}
                value={mods.speed}
                onChange={(e) =>
                  void bridge.setModifiers({ speed: Number(e.target.value) })
                }
                className="fp-slider w-full"
              />
              <div className="mt-2 flex flex-wrap gap-1">
                {[0.5, 1.0, 1.25, 1.5, 2.0, 3.0].map((val) => (
                  <button
                    key={val}
                    type="button"
                    onClick={() => void bridge.setModifiers({ speed: val })}
                    className={`rounded-md px-2 py-0.5 font-mono text-[10px] ${
                      Math.abs(mods.speed - val) < 0.01
                        ? 'bg-cyan-400/25 text-cyan-200 border border-cyan-400/40'
                        : 'bg-white/5 text-zinc-300 hover:bg-white/10 border border-white/10'
                    }`}
                  >
                    {val}×
                  </button>
                ))}
              </div>

              {/* Pitch correction & Hold-to-Boost multiplier */}
              <div className="mt-2.5 flex items-center justify-between gap-2 border-t border-white/10 pt-2">
                <span className="text-[11px] text-zinc-400">Pitch Engine</span>
                <div className="flex rounded-lg border border-white/10 bg-black/30 p-0.5">
                  {(['scaletempo2', 'rubberband'] as const).map((mode) => (
                    <button
                      key={mode}
                      type="button"
                      onClick={() =>
                        void bridge.setModifiers({ pitchCorrection: mode })
                      }
                      className={`rounded-md px-2 py-0.5 text-[10px] font-medium ${
                        mods.pitchCorrection === mode
                          ? 'bg-cyan-400/25 text-cyan-200'
                          : 'text-zinc-400 hover:text-zinc-200'
                      }`}
                    >
                      {mode}
                    </button>
                  ))}
                </div>
              </div>

              <div className="mt-2 flex items-center justify-between gap-2">
                <span className="text-[11px] text-zinc-400">
                  Hold-to-Boost (Space / R-Click)
                </span>
                <div className="flex items-center gap-1.5">
                  <input
                    type="range"
                    aria-label="Hold-to-Boost multiplier"
                    min={1.25}
                    max={5.0}
                    step={0.25}
                    value={snapshot.holdBoostMultiplier}
                    onChange={(e) =>
                      bridge.setHoldBoostMultiplier(Number(e.target.value))
                    }
                    className="fp-slider w-16"
                  />
                  <span className="w-9 text-right font-mono text-[10px] text-amber-300">
                    {snapshot.holdBoostMultiplier.toFixed(1)}×
                  </span>
                </div>
              </div>
            </section>

            {/* Smart Silence Skipper */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="flex items-center justify-between">
                <div className="flex items-center gap-1.5">
                  <span className="font-medium text-zinc-200">
                    Smart Silence Skipper
                  </span>
                  {state.silenceActive && (
                    <span className="inline-flex h-2 w-2 animate-ping rounded-full bg-emerald-400" />
                  )}
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={mods.silenceSkip.enabled}
                  onClick={() =>
                    void bridge.setModifiers({
                      silenceSkip: { enabled: !mods.silenceSkip.enabled },
                    })
                  }
                  className={`rounded-full px-2.5 py-0.5 text-[10px] font-semibold ${
                    mods.silenceSkip.enabled
                      ? 'bg-emerald-500/25 text-emerald-200 border border-emerald-400/40'
                      : 'bg-white/10 text-zinc-400 border border-white/10'
                  }`}
                >
                  {mods.silenceSkip.enabled ? 'On' : 'Off'}
                </button>
              </div>

              <div className="mt-2 space-y-1.5 text-[11px]">
                <div className="flex items-center justify-between">
                  <span className="text-zinc-400">Threshold</span>
                  <span className="font-mono text-zinc-200">
                    {mods.silenceSkip.thresholdDb} dB
                  </span>
                </div>
                <input
                  type="range"
                  aria-label="Silence threshold dB"
                  min={-65}
                  max={-10}
                  step={1}
                  value={mods.silenceSkip.thresholdDb}
                  onChange={(e) =>
                    void bridge.setModifiers({
                      silenceSkip: { thresholdDb: Number(e.target.value) },
                    })
                  }
                  className="fp-slider w-full"
                />

                <div className="flex items-center justify-between">
                  <span className="text-zinc-400">Min Duration</span>
                  <span className="font-mono text-zinc-200">
                    {mods.silenceSkip.minSilenceSec.toFixed(2)}s
                  </span>
                </div>
                <input
                  type="range"
                  aria-label="Minimum silence duration"
                  min={0.1}
                  max={2.0}
                  step={0.05}
                  value={mods.silenceSkip.minSilenceSec}
                  onChange={(e) =>
                    void bridge.setModifiers({
                      silenceSkip: { minSilenceSec: Number(e.target.value) },
                    })
                  }
                  className="fp-slider w-full"
                />

                <div className="flex items-center justify-between">
                  <span className="text-zinc-400">Skip Speed</span>
                  <span className="font-mono text-emerald-300">
                    {mods.silenceSkip.skipSpeed.toFixed(1)}×
                  </span>
                </div>
                <input
                  type="range"
                  aria-label="Silence skip speed"
                  min={1.2}
                  max={8.0}
                  step={0.2}
                  value={mods.silenceSkip.skipSpeed}
                  onChange={(e) =>
                    void bridge.setModifiers({
                      silenceSkip: { skipSpeed: Number(e.target.value) },
                    })
                  }
                  className="fp-slider w-full"
                />
              </div>
            </section>

            {/* SponsorBlock / AniSkip toggles */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="mb-1.5 font-medium text-zinc-200">
                Segment Auto-Skip
              </div>
              <div className="grid grid-cols-3 gap-1.5 text-[10px]">
                <button
                  type="button"
                  onClick={() =>
                    void bridge.setSkipPreferences({
                      sponsorBlockEnabled: !skipPrefs.sponsorBlockEnabled,
                    })
                  }
                  className={`rounded-lg border px-2 py-1.5 font-medium ${
                    skipPrefs.sponsorBlockEnabled
                      ? 'border-emerald-400/40 bg-emerald-500/20 text-emerald-200'
                      : 'border-white/10 bg-white/5 text-zinc-400'
                  }`}
                >
                  SponsorBlock
                </button>
                <button
                  type="button"
                  onClick={() =>
                    void bridge.setSkipPreferences({
                      aniSkipEnabled: !skipPrefs.aniSkipEnabled,
                    })
                  }
                  className={`rounded-lg border px-2 py-1.5 font-medium ${
                    skipPrefs.aniSkipEnabled
                      ? 'border-cyan-400/40 bg-cyan-500/20 text-cyan-200'
                      : 'border-white/10 bg-white/5 text-zinc-400'
                  }`}
                >
                  AniSkip
                </button>
                <button
                  type="button"
                  onClick={() =>
                    void bridge.setSkipPreferences({
                      chapterAutoSkipEnabled: !skipPrefs.chapterAutoSkipEnabled,
                    })
                  }
                  className={`rounded-lg border px-2 py-1.5 font-medium ${
                    skipPrefs.chapterAutoSkipEnabled
                      ? 'border-sky-400/40 bg-sky-500/20 text-sky-200'
                      : 'border-white/10 bg-white/5 text-zinc-400'
                  }`}
                >
                  Chapters
                </button>
              </div>
            </section>

            {/* A-B Loop & Bookmarks */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="flex items-center justify-between">
                <span className="flex items-center gap-1 font-medium text-zinc-200">
                  <Repeat className="h-3.5 w-3.5 text-amber-300" />
                  A–B Loop
                </span>
                <span className="font-mono text-[10px] text-zinc-400">
                  {state.abLoop.aSec !== null
                    ? formatTimestamp(state.abLoop.aSec)
                    : '--:--'}{' '}
                  →{' '}
                  {state.abLoop.bSec !== null
                    ? formatTimestamp(state.abLoop.bSec)
                    : '--:--'}
                </span>
              </div>
              <div className="mt-2 grid grid-cols-4 gap-1 text-[10px]">
                <button
                  type="button"
                  onClick={() => void bridge.setAbLoopPoint('a')}
                  className="rounded-md border border-white/10 bg-white/5 py-1 font-semibold hover:bg-white/10"
                >
                  Set A
                </button>
                <button
                  type="button"
                  onClick={() => void bridge.setAbLoopPoint('b')}
                  className="rounded-md border border-white/10 bg-white/5 py-1 font-semibold hover:bg-white/10"
                >
                  Set B
                </button>
                <button
                  type="button"
                  onClick={() => void bridge.setAbLoopPoint('toggle')}
                  className={`rounded-md border py-1 font-semibold ${
                    state.abLoop.enabled
                      ? 'border-amber-400/50 bg-amber-400/20 text-amber-200'
                      : 'border-white/10 bg-white/5 text-zinc-300'
                  }`}
                >
                  {state.abLoop.enabled ? 'Active' : 'Toggle'}
                </button>
                <button
                  type="button"
                  onClick={() => void bridge.setAbLoopPoint('clear')}
                  className="rounded-md border border-white/10 bg-white/5 py-1 text-zinc-400 hover:bg-white/10 hover:text-white"
                >
                  Clear
                </button>
              </div>

              {/* Bookmarks */}
              <div className="mt-3 border-t border-white/10 pt-2">
                <div className="mb-1.5 flex items-center gap-1 font-medium text-zinc-200">
                  <BookmarkIcon className="h-3.5 w-3.5 text-amber-300" />
                  Bookmarks ({bookmarks.length})
                </div>
                <form
                  className="flex gap-1"
                  onSubmit={(e) => {
                    e.preventDefault();
                    void bridge.addBookmark(bookmarkLabel);
                    setBookmarkLabel('');
                  }}
                >
                  <input
                    type="text"
                    value={bookmarkLabel}
                    onChange={(e) => setBookmarkLabel(e.target.value)}
                    placeholder={`Bookmark at ${formatTimestamp(state.timePosSec)}…`}
                    className="min-w-0 flex-1 rounded-lg border border-white/10 bg-black/40 px-2 py-1 text-[11px] text-zinc-100 placeholder:text-zinc-500 focus:border-cyan-400/40 focus:outline-none"
                  />
                  <button
                    type="submit"
                    title="Add bookmark"
                    className="rounded-lg bg-amber-400/20 px-2 py-1 text-amber-200 hover:bg-amber-400/30"
                  >
                    <Plus className="h-3.5 w-3.5" />
                  </button>
                </form>

                <div className="mt-2 max-h-28 space-y-1 overflow-y-auto fp-scroll">
                  {bookmarks.map((bm) => (
                    <div
                      key={bm.id}
                      className="flex items-center justify-between gap-1.5 rounded-lg bg-white/5 px-2 py-1"
                    >
                      <button
                        type="button"
                        onClick={() => void bridge.seek(bm.timeSec, false)}
                        className="flex min-w-0 flex-1 items-center gap-1.5 text-left hover:text-cyan-200"
                      >
                        <span className="font-mono text-[10px] text-amber-300">
                          {formatTimestamp(bm.timeSec)}
                        </span>
                        <span className="truncate text-[11px]">{bm.label}</span>
                      </button>
                      <button
                        type="button"
                        aria-label={`Delete ${bm.label}`}
                        onClick={() => void bridge.removeBookmark(bm.id)}
                        className="rounded p-0.5 text-zinc-500 hover:bg-rose-500/20 hover:text-rose-300"
                      >
                        <Trash2 className="h-3 w-3" />
                      </button>
                    </div>
                  ))}
                </div>
              </div>
            </section>
          </div>
        )}

        {/* TAB 2: TRANSFORM & CROP */}
        {activeTab === 'transform' && (
          <div className="space-y-3">
            {/* Zoom & Pan */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="flex items-center justify-between">
                <div>
                  <div className="font-medium text-zinc-200">
                    Cursor-Focal Zoom & Pan
                  </div>
                  <div className="font-mono text-[10px] text-zinc-400">
                    Scale {formatZoomMultiplier(mods.zoom)} · Pan ({mods.panX.toFixed(2)},{' '}
                    {mods.panY.toFixed(2)})
                  </div>
                </div>
                <button
                  type="button"
                  onClick={() =>
                    void bridge.setModifiers({ zoom: 0, panX: 0, panY: 0 })
                  }
                  className="rounded-lg border border-white/10 bg-white/5 px-2.5 py-1 text-[11px] font-medium text-zinc-200 hover:bg-white/10"
                >
                  Reset
                </button>
              </div>
              <input
                type="range"
                aria-label="Zoom level"
                min={-1}
                max={3}
                step={0.05}
                value={mods.zoom}
                onChange={(e) =>
                  void bridge.setModifiers({ zoom: Number(e.target.value) })
                }
                className="fp-slider mt-2 w-full"
              />
            </section>

            {/* Crop + Auto Black-Bar Crop */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="flex items-center justify-between gap-2">
                <span className="font-medium text-zinc-200">Crop</span>
                <div className="flex items-center gap-1">
                  <button
                    type="button"
                    onClick={() => void bridge.autoBlackBarCrop()}
                    className="rounded-lg border border-cyan-400/40 bg-cyan-400/20 px-2 py-1 text-[10px] font-semibold text-cyan-200 hover:bg-cyan-400/30"
                  >
                    Auto Black-Bar Crop
                  </button>
                  <button
                    type="button"
                    onClick={() => void bridge.setModifiers({ crop: undefined })}
                    className="rounded-lg border border-white/10 bg-white/5 px-2 py-1 text-[10px] text-zinc-300 hover:bg-white/10"
                  >
                    Clear
                  </button>
                </div>
              </div>

              <div className="mt-2 grid grid-cols-4 gap-1.5">
                {[
                  { label: 'W', value: cropW, set: setCropW },
                  { label: 'H', value: cropH, set: setCropH },
                  { label: 'X', value: cropX, set: setCropX },
                  { label: 'Y', value: cropY, set: setCropY },
                ].map((field) => (
                  <label key={field.label} className="block">
                    <span className="text-[10px] text-zinc-400">{field.label}</span>
                    <input
                      type="number"
                      value={field.value}
                      onChange={(e) => field.set(e.target.value)}
                      className="mt-0.5 w-full rounded-md border border-white/10 bg-black/40 px-1.5 py-1 font-mono text-[11px] text-zinc-100 focus:border-cyan-400/40 focus:outline-none"
                    />
                  </label>
                ))}
              </div>
              <button
                type="button"
                onClick={() => {
                  const rect = parseCropInputs(cropW, cropH, cropX, cropY);
                  if (rect) {
                    void bridge.setModifiers({ crop: rect });
                  }
                }}
                className="mt-2 w-full rounded-lg border border-white/10 bg-white/8 py-1 text-[11px] font-medium text-zinc-200 hover:bg-white/15"
              >
                Apply Manual Crop
              </button>
            </section>

            {/* Aspect Ratio Pills */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="mb-1.5 font-medium text-zinc-200">Aspect Ratio</div>
              <div className="grid grid-cols-4 gap-1.5">
                {ASPECT_RATIO_PRESETS.map((ratio) => {
                  const active = (mods.aspectOverride ?? 'auto') === ratio;
                  return (
                    <button
                      key={ratio}
                      type="button"
                      onClick={() =>
                        void bridge.setModifiers({ aspectOverride: ratio })
                      }
                      className={`rounded-lg border py-1 text-[11px] font-medium ${
                        active
                          ? 'border-cyan-400/50 bg-cyan-400/20 text-cyan-200'
                          : 'border-white/10 bg-white/5 text-zinc-300 hover:bg-white/10'
                      }`}
                    >
                      {ratio}
                    </button>
                  );
                })}
              </div>
            </section>

            {/* Rotate Dial + Flip H/V */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="flex items-center justify-between">
                <div className="flex items-center gap-2">
                  {/* Visual Rotary Dial */}
                  <div className="relative flex h-9 w-9 items-center justify-center rounded-full border border-white/15 bg-black/40">
                    <div
                      className="h-3.5 w-0.5 origin-bottom rounded-full bg-cyan-400"
                      style={{
                        transform: `translateY(-4px) rotate(${mods.rotateDeg}deg)`,
                      }}
                    />
                  </div>
                  <div>
                    <div className="font-medium text-zinc-200">Rotate</div>
                    <div className="font-mono text-[10px] text-cyan-300">
                      {mods.rotateDeg}°
                    </div>
                  </div>
                </div>
                <div className="flex items-center gap-1">
                  <button
                    type="button"
                    onClick={() =>
                      void bridge.setModifiers({
                        rotateDeg: (mods.rotateDeg + 90) % 360,
                      })
                    }
                    className="flex items-center gap-1 rounded-lg border border-white/10 bg-white/5 px-2 py-1 text-[10px] hover:bg-white/10"
                  >
                    <RotateCw className="h-3 w-3" />
                    +90°
                  </button>
                  <button
                    type="button"
                    onClick={() => void bridge.setModifiers({ rotateDeg: 0 })}
                    className="rounded-lg border border-white/10 bg-white/5 px-2 py-1 text-[10px] text-zinc-400 hover:text-white"
                  >
                    0°
                  </button>
                </div>
              </div>
              <input
                type="range"
                aria-label="Rotation angle"
                min={0}
                max={359}
                step={1}
                value={mods.rotateDeg}
                onChange={(e) =>
                  void bridge.setModifiers({ rotateDeg: Number(e.target.value) })
                }
                className="fp-slider mt-2 w-full"
              />

              <div className="mt-2.5 grid grid-cols-2 gap-1.5 border-t border-white/10 pt-2">
                <button
                  type="button"
                  onClick={() => void bridge.setModifiers({ flipH: !mods.flipH })}
                  className={`flex items-center justify-center gap-1.5 rounded-lg border py-1.5 text-[11px] font-medium ${
                    mods.flipH
                      ? 'border-cyan-400/50 bg-cyan-400/20 text-cyan-200'
                      : 'border-white/10 bg-white/5 text-zinc-300 hover:bg-white/10'
                  }`}
                >
                  <FlipHorizontal className="h-3.5 w-3.5" />
                  Flip H
                </button>
                <button
                  type="button"
                  onClick={() => void bridge.setModifiers({ flipV: !mods.flipV })}
                  className={`flex items-center justify-center gap-1.5 rounded-lg border py-1.5 text-[11px] font-medium ${
                    mods.flipV
                      ? 'border-cyan-400/50 bg-cyan-400/20 text-cyan-200'
                      : 'border-white/10 bg-white/5 text-zinc-300 hover:bg-white/10'
                  }`}
                >
                  <FlipVertical className="h-3.5 w-3.5" />
                  Flip V
                </button>
              </div>
            </section>
          </div>
        )}

        {/* TAB 3: COLOR & SHADERS */}
        {activeTab === 'color' && (
          <div className="space-y-3">
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5 space-y-2">
              {(
                [
                  ['brightness', 'Brightness', -100, 100, 1, mods.color.brightness],
                  ['contrast', 'Contrast', -100, 100, 1, mods.color.contrast],
                  ['saturation', 'Saturation', -100, 100, 1, mods.color.saturation],
                  ['gamma', 'Gamma', -100, 100, 1, mods.color.gamma],
                  ['hue', 'Hue', -100, 100, 1, mods.color.hue],
                ] as const
              ).map(([key, label, min, max, step, value]) => (
                <div key={key}>
                  <div className="flex items-center justify-between text-[11px]">
                    <span className="text-zinc-300">{label}</span>
                    <button
                      type="button"
                      title={`Reset ${label}`}
                      onClick={() =>
                        void bridge.setModifiers({ color: { [key]: 0 } })
                      }
                      className="font-mono text-zinc-300 hover:text-cyan-300"
                    >
                      {value > 0 ? `+${value}` : value}
                    </button>
                  </div>
                  <input
                    type="range"
                    aria-label={label}
                    min={min}
                    max={max}
                    step={step}
                    value={value}
                    onChange={(e) =>
                      void bridge.setModifiers({
                        color: { [key]: Number(e.target.value) },
                      })
                    }
                    className="fp-slider w-full"
                  />
                </div>
              ))}

              <div>
                <div className="flex items-center justify-between text-[11px]">
                  <span className="text-zinc-300">Sharpen</span>
                  <button
                    type="button"
                    onClick={() => void bridge.setModifiers({ sharpen: 0 })}
                    className="font-mono text-zinc-300 hover:text-cyan-300"
                  >
                    {mods.sharpen.toFixed(1)}
                  </button>
                </div>
                <input
                  type="range"
                  aria-label="Sharpen"
                  min={0}
                  max={5}
                  step={0.1}
                  value={mods.sharpen}
                  onChange={(e) =>
                    void bridge.setModifiers({ sharpen: Number(e.target.value) })
                  }
                  className="fp-slider w-full"
                />
              </div>

              <div className="flex items-center justify-between border-t border-white/10 pt-2">
                <span className="text-[11px] font-medium text-zinc-200">
                  Deband Filter
                </span>
                <button
                  type="button"
                  role="switch"
                  aria-checked={mods.deband}
                  onClick={() =>
                    void bridge.setModifiers({ deband: !mods.deband })
                  }
                  className={`rounded-full px-2.5 py-0.5 text-[10px] font-semibold ${
                    mods.deband
                      ? 'border border-cyan-400/40 bg-cyan-400/20 text-cyan-200'
                      : 'border border-white/10 bg-white/5 text-zinc-400'
                  }`}
                >
                  {mods.deband ? 'On' : 'Off'}
                </button>
              </div>
            </section>

            {/* 1-Click Shader Cards */}
            <section className="space-y-1.5">
              <div className="font-medium text-zinc-200">GLSL Shader Presets</div>
              <div className="grid grid-cols-2 gap-1.5">
                {SHADER_CARDS.map((card) => {
                  const active = mods.shaderPreset === card.id;
                  return (
                    <button
                      key={card.id}
                      type="button"
                      onClick={() =>
                        void bridge.setModifiers({ shaderPreset: card.id })
                      }
                      className={`rounded-xl border p-2 text-left transition-colors ${
                        active
                          ? 'border-cyan-400/60 bg-cyan-400/15 text-white'
                          : 'border-white/10 bg-white/[0.03] text-zinc-300 hover:bg-white/8'
                      }`}
                    >
                      <div className="flex items-center justify-between gap-1">
                        <span className="truncate text-[11px] font-semibold">
                          {card.name}
                        </span>
                        <span className="rounded bg-white/10 px-1 py-0.5 text-[9px] text-zinc-300">
                          {card.badge}
                        </span>
                      </div>
                      <p className="mt-0.5 line-clamp-2 text-[10px] text-zinc-400">
                        {card.subtitle}
                      </p>
                    </button>
                  );
                })}
              </div>
            </section>
          </div>
        )}

        {/* TAB 4: AUDIO & EQ */}
        {activeTab === 'audio' && (
          <div className="space-y-3">
            {/* Volume 0-300% + Night Mode */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="flex items-center justify-between">
                <span className="font-medium text-zinc-200">
                  Volume {mods.audio.volume > 100 ? '(Boost)' : ''}
                </span>
                <span
                  className={`font-mono text-xs font-semibold ${
                    mods.audio.volume > 100 ? 'text-amber-300' : 'text-cyan-300'
                  }`}
                >
                  {mods.audio.volume}%
                </span>
              </div>
              <input
                type="range"
                aria-label="Volume percentage"
                min={VOLUME_MIN}
                max={VOLUME_MAX}
                step={5}
                value={mods.audio.volume}
                onChange={(e) =>
                  void bridge.setModifiers({
                    audio: { volume: Number(e.target.value) },
                  })
                }
                className="fp-slider mt-1.5 w-full"
              />

              <div className="mt-2.5 flex items-center justify-between border-t border-white/10 pt-2">
                <div>
                  <div className="text-[11px] font-medium text-zinc-200">
                    Night Mode (dynaudnorm)
                  </div>
                  <div className="text-[10px] text-zinc-400">
                    Dynamic loudness compression
                  </div>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={mods.audio.nightMode}
                  onClick={() =>
                    void bridge.setModifiers({
                      audio: { nightMode: !mods.audio.nightMode },
                    })
                  }
                  className={`rounded-full px-2.5 py-0.5 text-[10px] font-semibold ${
                    mods.audio.nightMode
                      ? 'border border-emerald-400/40 bg-emerald-500/20 text-emerald-200'
                      : 'border border-white/10 bg-white/5 text-zinc-400'
                  }`}
                >
                  {mods.audio.nightMode ? 'On' : 'Off'}
                </button>
              </div>
            </section>

            {/* 10-Band EQ + Presets */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="mb-2 flex items-center justify-between">
                <span className="font-medium text-zinc-200">10-Band EQ</span>
                <div className="flex flex-wrap gap-1">
                  {EQ_PRESETS.map((preset) => (
                    <button
                      key={preset.id}
                      type="button"
                      onClick={() =>
                        void bridge.setModifiers({
                          audio: { eqBandsDb: getEqPresetBands(preset.id) },
                        })
                      }
                      className="rounded border border-white/10 bg-white/5 px-1.5 py-0.5 text-[9px] font-medium text-zinc-300 hover:bg-white/12 hover:text-white"
                    >
                      {preset.label}
                    </button>
                  ))}
                </div>
              </div>

              <div className="grid grid-cols-5 gap-2">
                {EQ_BAND_FREQUENCIES_HZ.map((hz, idx) => {
                  const val = mods.audio.eqBandsDb[idx] ?? 0;
                  return (
                    <div key={hz} className="flex flex-col items-center gap-1">
                      <span className="font-mono text-[9px] text-zinc-400">
                        {val > 0 ? `+${val}` : val}
                      </span>
                      <input
                        type="range"
                        aria-label={`EQ ${hz}Hz`}
                        min={-24}
                        max={24}
                        step={1}
                        value={val}
                        onChange={(e) => {
                          const nextBands = [...mods.audio.eqBandsDb] as EqBandsDb;
                          nextBands[idx] = Number(e.target.value);
                          void bridge.setModifiers({
                            audio: { eqBandsDb: nextBands },
                          });
                        }}
                        className="fp-slider w-full"
                      />
                      <span className="text-[9px] text-zinc-400">
                        {formatEqFrequencyLabel(hz)}
                      </span>
                    </div>
                  );
                })}
              </div>
            </section>

            {/* Audio Delay (±50ms steps) */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="flex items-center justify-between">
                <span className="font-medium text-zinc-200">Audio Delay</span>
                <div className="flex items-center gap-1">
                  <button
                    type="button"
                    onClick={() =>
                      void bridge.setModifiers({
                        audio: {
                          delayMs: stepDelayMs(mods.audio.delayMs, -50, -10000, 10000),
                        },
                      })
                    }
                    className="rounded border border-white/10 bg-white/5 px-2 py-0.5 text-[10px] hover:bg-white/10"
                  >
                    -50ms
                  </button>
                  <button
                    type="button"
                    title="Reset audio delay"
                    onClick={() =>
                      void bridge.setModifiers({ audio: { delayMs: 0 } })
                    }
                    className="min-w-[54px] text-center font-mono text-[11px] text-cyan-300"
                  >
                    {formatDelayMs(mods.audio.delayMs)}
                  </button>
                  <button
                    type="button"
                    onClick={() =>
                      void bridge.setModifiers({
                        audio: {
                          delayMs: stepDelayMs(mods.audio.delayMs, 50, -10000, 10000),
                        },
                      })
                    }
                    className="rounded border border-white/10 bg-white/5 px-2 py-0.5 text-[10px] hover:bg-white/10"
                  >
                    +50ms
                  </button>
                </div>
              </div>
            </section>
          </div>
        )}

        {/* TAB 5: TRACKS, SUBS & SYNC */}
        {activeTab === 'sync' && (
          <div className="space-y-3">
            {/* Audio & Subtitle Track Switchers */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="mb-1.5 font-medium text-zinc-200">Audio Tracks</div>
              <div className="space-y-1">
                {audioTracks.length === 0 ? (
                  <p className="text-[10px] text-zinc-500">No audio tracks reported.</p>
                ) : (
                  audioTracks.map((tr) => (
                    <button
                      key={tr.id}
                      type="button"
                      onClick={() => void bridge.selectTrack('audio', tr.id)}
                      className={`flex w-full items-center justify-between rounded-lg border px-2 py-1 text-left text-[11px] ${
                        tr.selected
                          ? 'border-cyan-400/50 bg-cyan-400/15 text-cyan-100'
                          : 'border-white/10 bg-white/5 text-zinc-300 hover:bg-white/10'
                      }`}
                    >
                      <span className="truncate">
                        {tr.title ?? tr.lang ?? `Track ${tr.id}`}
                      </span>
                      <span className="shrink-0 font-mono text-[9px] text-zinc-400">
                        {tr.codec ?? ''} {tr.channels ? `${tr.channels}ch` : ''}
                      </span>
                    </button>
                  ))
                )}
              </div>

              <div className="mb-1.5 mt-3 flex items-center justify-between border-t border-white/10 pt-2">
                <span className="font-medium text-zinc-200">Subtitle Tracks</span>
                <button
                  type="button"
                  onClick={() => void bridge.selectTrack('sub', null)}
                  className="rounded border border-white/10 bg-white/5 px-1.5 py-0.5 text-[10px] text-zinc-400 hover:text-white"
                >
                  Sub Off
                </button>
              </div>
              <div className="space-y-1">
                {subTracks.map((tr) => (
                  <button
                    key={tr.id}
                    type="button"
                    onClick={() => void bridge.selectTrack('sub', tr.id)}
                    className={`flex w-full items-center justify-between rounded-lg border px-2 py-1 text-left text-[11px] ${
                      tr.selected
                        ? 'border-cyan-400/50 bg-cyan-400/15 text-cyan-100'
                        : 'border-white/10 bg-white/5 text-zinc-300 hover:bg-white/10'
                    }`}
                  >
                    <span className="truncate">
                      {tr.title ?? tr.lang ?? `Subtitle ${tr.id}`}
                    </span>
                    <span className="shrink-0 font-mono text-[9px] text-zinc-400">
                      {tr.lang ?? ''}
                    </span>
                  </button>
                ))}
              </div>

              {/* Subtitle Delay (±50ms) */}
              <div className="mt-2.5 flex items-center justify-between border-t border-white/10 pt-2">
                <span className="text-[11px] text-zinc-300">Subtitle Delay</span>
                <div className="flex items-center gap-1">
                  <button
                    type="button"
                    onClick={() =>
                      void bridge.setModifiers({
                        subDelayMs: stepDelayMs(mods.subDelayMs, -50, -60000, 60000),
                      })
                    }
                    className="rounded border border-white/10 bg-white/5 px-2 py-0.5 text-[10px] hover:bg-white/10"
                  >
                    -50ms
                  </button>
                  <button
                    type="button"
                    onClick={() => void bridge.setModifiers({ subDelayMs: 0 })}
                    className="min-w-[54px] text-center font-mono text-[11px] text-cyan-300"
                  >
                    {formatDelayMs(mods.subDelayMs)}
                  </button>
                  <button
                    type="button"
                    onClick={() =>
                      void bridge.setModifiers({
                        subDelayMs: stepDelayMs(mods.subDelayMs, 50, -60000, 60000),
                      })
                    }
                    className="rounded border border-white/10 bg-white/5 px-2 py-0.5 text-[10px] hover:bg-white/10"
                  >
                    +50ms
                  </button>
                </div>
              </div>
            </section>

            {/* OpenSubtitles 1-Click Search/Fetch */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="mb-1.5 font-medium text-zinc-200">
                OpenSubtitles 1-Click Search
              </div>
              <form
                className="flex gap-1"
                onSubmit={(e) => {
                  e.preventDefault();
                  void bridge.searchOpenSubtitles(subQuery);
                }}
              >
                <input
                  type="text"
                  value={subQuery}
                  onChange={(e) => setSubQuery(e.target.value)}
                  placeholder="Title, IMDb, or leave blank for hash…"
                  className="min-w-0 flex-1 rounded-lg border border-white/10 bg-black/40 px-2 py-1 text-[11px] text-zinc-100 placeholder:text-zinc-500 focus:border-cyan-400/40 focus:outline-none"
                />
                <button
                  type="submit"
                  disabled={openSubtitlesLoading}
                  className="flex items-center gap-1 rounded-lg bg-cyan-500/20 px-2.5 py-1 text-[11px] font-semibold text-cyan-200 hover:bg-cyan-500/30"
                >
                  <Search className="h-3 w-3" />
                  Find
                </button>
              </form>

              {openSubtitlesResults.length > 0 && (
                <div className="mt-2 space-y-1">
                  {openSubtitlesResults.map((cand) => (
                    <div
                      key={cand.id}
                      className="flex items-center justify-between gap-1.5 rounded-lg bg-white/5 px-2 py-1"
                    >
                      <div className="min-w-0 flex-1">
                        <div className="truncate text-[11px] font-medium text-zinc-100">
                          {cand.title}
                        </div>
                        <div className="text-[9px] text-zinc-400">
                          {cand.hashMatched ? '64KB Hash Match · ' : ''}
                          {cand.downloads.toLocaleString()} downloads
                        </div>
                      </div>
                      <button
                        type="button"
                        onClick={() => void bridge.loadOpenSubtitleCandidate(cand)}
                        className="shrink-0 rounded-md bg-cyan-400/20 px-2 py-0.5 text-[10px] font-semibold text-cyan-200 hover:bg-cyan-400/30"
                      >
                        Load
                      </button>
                    </div>
                  ))}
                </div>
              )}
            </section>

            {/* Trakt OAuth2 Device-Code Card */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="flex items-center justify-between">
                <div>
                  <div className="font-medium text-zinc-200">
                    Trakt Scrobble & Resume
                  </div>
                  <div className="text-[10px] text-zinc-400">
                    {trakt.connected
                      ? `Connected as ${trakt.username ?? 'Trakt User'}`
                      : trakt.statusMessage ?? 'Sync progress with Stremio & Trakt'}
                  </div>
                </div>
                {trakt.connected ? (
                  <button
                    type="button"
                    onClick={() => void bridge.disconnectTrakt()}
                    className="rounded-lg border border-rose-400/30 bg-rose-500/15 px-2 py-1 text-[10px] font-medium text-rose-200 hover:bg-rose-500/25"
                  >
                    Disconnect
                  </button>
                ) : (
                  <button
                    type="button"
                    onClick={() => void bridge.startTraktDeviceAuth()}
                    className="rounded-lg border border-rose-400/40 bg-rose-500/20 px-2.5 py-1 text-[10px] font-semibold text-rose-200 hover:bg-rose-500/30"
                  >
                    Connect Trakt
                  </button>
                )}
              </div>

              {trakt.pendingCode && !trakt.connected && (
                <div className="mt-2 flex items-center justify-between rounded-lg border border-white/10 bg-black/40 px-2.5 py-1.5">
                  <div>
                    <div className="text-[10px] text-zinc-400">
                      Visit {trakt.pendingCode.verificationUrl}
                    </div>
                    <div className="font-mono text-sm font-bold tracking-widest text-cyan-300">
                      {trakt.pendingCode.userCode}
                    </div>
                  </div>
                  <button
                    type="button"
                    onClick={() => void bridge.pollTraktDeviceAuth()}
                    className="flex items-center gap-1 rounded-md bg-emerald-500/20 px-2 py-1 text-[10px] font-semibold text-emerald-200 hover:bg-emerald-500/30"
                  >
                    <Check className="h-3 w-3" />
                    Verify
                  </button>
                </div>
              )}
            </section>

            {/* Opt-In Fullscreen Game Process Picker */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="flex items-center justify-between">
                <div className="flex items-center gap-1.5">
                  <Gamepad2 className="h-3.5 w-3.5 text-cyan-300" />
                  <span className="font-medium text-zinc-200">
                    Fullscreen Game Overlay
                  </span>
                </div>
                <button
                  type="button"
                  title="Refresh game processes"
                  onClick={() => {
                    setGameAttachError(null);
                    void bridge.refreshGameProcesses();
                  }}
                  className="rounded-md p-1 text-zinc-400 hover:bg-white/10 hover:text-white"
                >
                  <RefreshCw className="h-3 w-3" />
                </button>
              </div>

              <div className="mt-1.5 flex items-center gap-1.5 rounded-lg border border-cyan-400/20 bg-cyan-500/10 px-2 py-1 text-[10px] text-cyan-200">
                <Keyboard className="h-3 w-3 shrink-0" />
                <span>
                  Opt-in hook · Press <kbd className="font-mono font-bold">Ctrl+Shift+Space</kbd>{' '}
                  in-game to toggle cursor/HUD
                </span>
              </div>

              {gameAttachError && (
                <div className="mt-1.5 rounded-lg border border-rose-400/30 bg-rose-500/15 px-2 py-1 text-[10px] text-rose-200">
                  {gameAttachError}
                </div>
              )}

              <div className="mt-2 space-y-1.5">
                {games.map((game) => (
                  <div
                    key={game.pid}
                    className="flex items-center justify-between gap-2 rounded-lg border border-white/10 bg-black/35 px-2 py-1.5"
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5">
                        <span className="truncate text-[11px] font-semibold text-zinc-100">
                          {game.exeName}
                        </span>
                        {game.graphicsApi && (
                          <span className="rounded bg-white/10 px-1 py-0.5 font-mono text-[9px] uppercase text-zinc-300">
                            {game.graphicsApi}
                          </span>
                        )}
                      </div>
                      <div className="truncate text-[10px] text-zinc-400">
                        {game.blockedByAntiCheat
                          ? game.antiCheatReason ?? 'Anti-cheat protected'
                          : game.windowTitle}
                      </div>
                    </div>

                    {game.blockedByAntiCheat ? (
                      <span
                        title={game.antiCheatReason ?? 'Blocked by Anti-Cheat Guard'}
                        className="flex shrink-0 items-center gap-1 rounded-md border border-rose-400/40 bg-rose-500/15 px-2 py-1 text-[10px] font-semibold text-rose-200"
                      >
                        <ShieldAlert className="h-3 w-3" />
                        Locked
                      </span>
                    ) : game.attached ? (
                      <button
                        type="button"
                        onClick={() => void bridge.detachFromGame()}
                        className="flex shrink-0 items-center gap-1 rounded-md border border-emerald-400/50 bg-emerald-500/20 px-2 py-1 text-[10px] font-semibold text-emerald-200 hover:bg-emerald-500/30"
                      >
                        <ShieldCheck className="h-3 w-3" />
                        Detach
                      </button>
                    ) : (
                      <button
                        type="button"
                        onClick={async () => {
                          setGameAttachError(null);
                          const res = await bridge.attachToGame(game.pid);
                          if (!res.ok && res.error) {
                            setGameAttachError(res.error);
                          }
                        }}
                        className="shrink-0 rounded-md border border-cyan-400/40 bg-cyan-400/20 px-2 py-1 text-[10px] font-semibold text-cyan-200 hover:bg-cyan-400/30"
                      >
                        Attach
                      </button>
                    )}
                  </div>
                ))}
              </div>
            </section>
          </div>
        )}
      </div>
    </aside>
  );
}
