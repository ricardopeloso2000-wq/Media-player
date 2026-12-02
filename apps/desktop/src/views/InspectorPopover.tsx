import { useEffect, useState } from 'react';
import {
  Check,
  Crop,
  FlipHorizontal,
  FlipVertical,
  Gamepad2,
  KeyRound,
  Keyboard,
  ListVideo,
  Play,
  RefreshCw,
  RotateCcw,
  RotateCw,
  Search,
  ShieldAlert,
  ShieldCheck,
  SkipForward,
  Sparkles,
  Sun,
  Tv,
  X,
  Zap,
} from 'lucide-react';
import {
  ASPECT_RATIO_PRESETS,
  SPEED_MAX,
  SPEED_MIN,
} from '@floatplay/protocol';
import {
  SHADER_CARDS,
  formatDelayMs,
  formatZoomMultiplier,
  parseCropInputs,
  stepDelayMs,
  type InspectorTabId,
} from '../lib/inspector.ts';
import {
  DEFAULT_KEYBINDS,
  KEYBIND_DEFINITIONS,
  formatComboForPlatform,
  formatKeyCombo,
  type KeybindActionId,
} from '../lib/keybinds.ts';
import {
  findNextStremioEpisode,
  type DesktopBridgeSnapshot,
  type FloatPlayDesktopBridge,
  type StremioAddonStream,
  type StremioEpisodeItem,
} from '../lib/ipc.ts';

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
  { id: 'color', label: 'Shaders', icon: Sun },
  { id: 'sync', label: 'Sync', icon: Tv },
  { id: 'keys', label: 'Keys', icon: Keyboard },
];

export function InspectorPopover({
  bridge,
  snapshot,
  standaloneWindow = false,
  initialTab,
  onClose,
}: InspectorPopoverProps) {
  const {
    state,
    games,
    skipPrefs,
    trakt,
    stremioAuth,
    stremioContext,
    openSubtitlesResults,
    openSubtitlesLoading,
    keybinds,
    platformCapabilities,
  } = snapshot;
  const mods = state.modifiers;

  const visibleTabs = stremioContext
    ? [...TABS, { id: 'episodes' as InspectorTabId, label: 'Episodes', icon: ListVideo }]
    : TABS;

  const [activeTab, setActiveTab] = useState<InspectorTabId>(
    initialTab && initialTab !== 'audio'
      ? initialTab
      : snapshot.inspectorTab && snapshot.inspectorTab !== 'audio'
        ? snapshot.inspectorTab
        : 'speed',
  );
  const [cropW, setCropW] = useState('1920');
  const [cropH, setCropH] = useState('804');
  const [cropX, setCropX] = useState('0');
  const [cropY, setCropY] = useState('138');
  const [subQuery, setSubQuery] = useState('');
  const [gameAttachError, setGameAttachError] = useState<string | null>(null);
  const [recordingKeybind, setRecordingKeybind] = useState<KeybindActionId | null>(null);
  const [keybindStatus, setKeybindStatus] = useState<string | null>(null);

  // Stremio Episodes tab state
  const [selectedSeason, setSelectedSeason] = useState<number>(
    stremioContext?.activeSeason ?? stremioContext?.seasons[0] ?? 1,
  );
  const [expandedEpisodeId, setExpandedEpisodeId] = useState<string | null>(null);
  const [episodeStreams, setEpisodeStreams] = useState<StremioAddonStream[]>([]);
  const [streamsLoading, setStreamsLoading] = useState(false);
  const [streamsError, setStreamsError] = useState<string | null>(null);
  const [switchingEpisodeId, setSwitchingEpisodeId] = useState<string | null>(null);

  // Stremio Account & Custom Addons state
  const [stremioEmail, setStremioEmail] = useState('');
  const [stremioPassword, setStremioPassword] = useState('');
  const [stremioAuthKey, setStremioAuthKey] = useState('');
  const [stremioAddonUrl, setStremioAddonUrl] = useState('');
  const [showAuthKeyInput, setShowAuthKeyInput] = useState(false);
  const [stremioLoading, setStremioLoading] = useState(false);
  const [stremioError, setStremioError] = useState<string | null>(null);
  const nextStremioEpisode = findNextStremioEpisode(stremioContext);

  useEffect(() => {
    if (!stremioContext) return;
    if (stremioContext.activeSeason != null) {
      setSelectedSeason(stremioContext.activeSeason);
    } else if (
      stremioContext.seasons.length > 0 &&
      !stremioContext.seasons.includes(selectedSeason)
    ) {
      setSelectedSeason(stremioContext.seasons[0]!);
    }
  }, [stremioContext?.imdbId, stremioContext?.activeSeason]);

  useEffect(() => {
    if (!recordingKeybind) return;
    const onCapture = (event: KeyboardEvent) => {
      event.preventDefault();
      event.stopPropagation();
      if (event.key === 'Escape') {
        setRecordingKeybind(null);
        setKeybindStatus('Cancelled');
        return;
      }
      const combo = formatKeyCombo(event);
      if (!combo) return;
      const targetId = recordingKeybind;
      setRecordingKeybind(null);
      setKeybindStatus(null);
      void bridge.setKeybinds({ [targetId]: combo }).catch((err) => {
        setKeybindStatus(err instanceof Error ? err.message : 'Failed to save keybind');
      });
    };
    window.addEventListener('keydown', onCapture, true);
    return () => window.removeEventListener('keydown', onCapture, true);
  }, [bridge, recordingKeybind]);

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

      {/* Dynamic Tab Navigation Bar */}
      <div
        role="tablist"
        aria-label="Inspector sections"
        className={`grid gap-1 border-b border-white/10 bg-white/[0.02] p-1.5 ${
          visibleTabs.length === 6 ? 'grid-cols-6' : 'grid-cols-5'
        }`}
      >
        {visibleTabs.map(({ id, label, icon: Icon }) => {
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

        {/* TAB 3: SHADERS */}
        {activeTab === 'color' && (
          <div className="space-y-3">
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

            {/* Stremio Account Card */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5 space-y-2">
              <div className="flex items-center justify-between gap-2">
                <div className="min-w-0">
                  <div className="font-medium text-zinc-200">
                    Stremio Account
                  </div>
                  <div className="truncate text-[10px] text-zinc-400">
                    {stremioAuth.connected
                      ? `Connected as ${stremioAuth.email ?? 'Stremio User'}`
                      : stremioAuth.statusMessage ??
                        'Exact timestamp sync & addon episode streams'}
                  </div>
                </div>
                {stremioAuth.connected && (
                  <button
                    type="button"
                    disabled={stremioLoading}
                    onClick={() => {
                      setStremioError(null);
                      setStremioLoading(true);
                      void bridge
                        .disconnectStremio()
                        .catch((err) =>
                          setStremioError(
                            err instanceof Error ? err.message : String(err),
                          ),
                        )
                        .finally(() => setStremioLoading(false));
                    }}
                    className="shrink-0 rounded-lg border border-rose-400/30 bg-rose-500/15 px-2 py-1 text-[10px] font-medium text-rose-200 hover:bg-rose-500/25 disabled:opacity-50"
                  >
                    Disconnect
                  </button>
                )}
              </div>

              {stremioAuth.connected ? (
                <div className="flex items-center justify-between gap-2 rounded-lg border border-white/8 bg-black/25 px-2.5 py-1.5">
                  <span className="text-[11px] text-zinc-200">
                    Sync playback timestamp with Stremio
                  </span>
                  <button
                    type="button"
                    role="switch"
                    aria-label="Sync playback timestamp with Stremio"
                    aria-checked={stremioAuth.syncProgressEnabled}
                    onClick={() => {
                      setStremioError(null);
                      void bridge
                        .setStremioSyncEnabled(!stremioAuth.syncProgressEnabled)
                        .catch((err) =>
                          setStremioError(
                            err instanceof Error ? err.message : String(err),
                          ),
                        );
                    }}
                    className={`relative h-4 w-7 shrink-0 rounded-full transition-colors ${
                      stremioAuth.syncProgressEnabled
                        ? 'bg-cyan-500'
                        : 'bg-zinc-700'
                    }`}
                  >
                    <span
                      className={`absolute top-0.5 left-0.5 h-3 w-3 rounded-full bg-white transition-transform ${
                        stremioAuth.syncProgressEnabled ? 'translate-x-3' : ''
                      }`}
                    />
                  </button>
                </div>
              ) : (
                <div className="space-y-1.5">
                  {!showAuthKeyInput ? (
                    <form
                      onSubmit={(e) => {
                        e.preventDefault();
                        setStremioError(null);
                        setStremioLoading(true);
                        void bridge
                          .loginStremio(stremioEmail, stremioPassword)
                          .then(() => {
                            setStremioPassword('');
                          })
                          .catch((err) =>
                            setStremioError(
                              err instanceof Error ? err.message : String(err),
                            ),
                          )
                          .finally(() => setStremioLoading(false));
                      }}
                      className="space-y-1.5"
                    >
                      <input
                        type="email"
                        aria-label="Stremio Email"
                        placeholder="Stremio email"
                        value={stremioEmail}
                        onChange={(e) => setStremioEmail(e.target.value)}
                        className="w-full rounded-lg border border-white/10 bg-black/40 px-2 py-1 text-[11px] text-zinc-100 placeholder:text-zinc-500 focus:border-cyan-400/50 focus:outline-none"
                      />
                      <div className="flex gap-1.5">
                        <input
                          type="password"
                          aria-label="Stremio Password"
                          placeholder="Password"
                          value={stremioPassword}
                          onChange={(e) => setStremioPassword(e.target.value)}
                          className="min-w-0 flex-1 rounded-lg border border-white/10 bg-black/40 px-2 py-1 text-[11px] text-zinc-100 placeholder:text-zinc-500 focus:border-cyan-400/50 focus:outline-none"
                        />
                        <button
                          type="submit"
                          disabled={stremioLoading}
                          className="shrink-0 rounded-lg border border-cyan-400/40 bg-cyan-500/20 px-2.5 py-1 text-[10px] font-semibold text-cyan-200 hover:bg-cyan-500/30 disabled:opacity-50"
                        >
                          {stremioLoading ? 'Signing in…' : 'Sign in'}
                        </button>
                      </div>
                    </form>
                  ) : (
                    <form
                      onSubmit={(e) => {
                        e.preventDefault();
                        setStremioError(null);
                        setStremioLoading(true);
                        void bridge
                          .connectStremioAuthKey(stremioAuthKey)
                          .then(() => {
                            setStremioAuthKey('');
                          })
                          .catch((err) =>
                            setStremioError(
                              err instanceof Error ? err.message : String(err),
                            ),
                          )
                          .finally(() => setStremioLoading(false));
                      }}
                      className="flex gap-1.5"
                    >
                      <input
                        type="password"
                        aria-label="Stremio Auth Key"
                        placeholder="Paste Stremio authKey"
                        value={stremioAuthKey}
                        onChange={(e) => setStremioAuthKey(e.target.value)}
                        className="min-w-0 flex-1 rounded-lg border border-white/10 bg-black/40 px-2 py-1 text-[11px] text-zinc-100 placeholder:text-zinc-500 focus:border-cyan-400/50 focus:outline-none"
                      />
                      <button
                        type="submit"
                        disabled={stremioLoading}
                        className="shrink-0 rounded-lg border border-cyan-400/40 bg-cyan-500/20 px-2.5 py-1 text-[10px] font-semibold text-cyan-200 hover:bg-cyan-500/30 disabled:opacity-50"
                      >
                        {stremioLoading ? 'Connecting…' : 'Connect'}
                      </button>
                    </form>
                  )}

                  <button
                    type="button"
                    onClick={() => {
                      setShowAuthKeyInput((prev) => !prev);
                      setStremioError(null);
                    }}
                    className="flex items-center gap-1 text-[10px] text-zinc-400 hover:text-cyan-300"
                  >
                    <KeyRound className="h-3 w-3" />
                    {showAuthKeyInput ? 'Use Email & Password' : 'Use Auth Key'}
                  </button>
                </div>
              )}

              {stremioError && (
                <div className="rounded-lg border border-rose-500/30 bg-rose-500/10 px-2 py-1 text-[10px] text-rose-200">
                  {stremioError}
                </div>
              )}

              {/* Custom Stremio Addon Manifest URLs (e.g. Torrentio) */}
              <div className="space-y-1.5 border-t border-white/10 pt-2">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[10px] font-medium text-zinc-300">
                    Custom Stremio Addons (Torrentio, etc.)
                  </span>
                </div>
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    if (!stremioAddonUrl.trim()) return;
                    setStremioError(null);
                    setStremioLoading(true);
                    void bridge
                      .addStremioAddon(stremioAddonUrl)
                      .then(() => setStremioAddonUrl(''))
                      .catch((err) =>
                        setStremioError(
                          err instanceof Error ? err.message : String(err),
                        ),
                      )
                      .finally(() => setStremioLoading(false));
                  }}
                  className="flex gap-1.5"
                >
                  <input
                    type="text"
                    aria-label="Stremio Addon Manifest URL"
                    placeholder="https://torrentio.strem.fun/manifest.json"
                    value={stremioAddonUrl}
                    onChange={(e) => setStremioAddonUrl(e.target.value)}
                    className="min-w-0 flex-1 rounded-lg border border-white/10 bg-black/40 px-2 py-1 text-[11px] text-zinc-100 placeholder:text-zinc-500 focus:border-cyan-400/50 focus:outline-none"
                  />
                  <button
                    type="submit"
                    disabled={stremioLoading || !stremioAddonUrl.trim()}
                    className="shrink-0 rounded-lg border border-violet-400/40 bg-violet-500/20 px-2.5 py-1 text-[10px] font-semibold text-violet-200 hover:bg-violet-500/30 disabled:opacity-50"
                  >
                    Add
                  </button>
                </form>
                {(stremioAuth.customAddons ?? []).length > 0 && (
                  <div className="space-y-1">
                    {(stremioAuth.customAddons ?? []).map((addonUrl) => (
                      <div
                        key={addonUrl}
                        className="flex items-center justify-between gap-2 rounded-md border border-white/8 bg-black/30 px-2 py-1 text-[10px]"
                      >
                        <span className="min-w-0 flex-1 truncate font-mono text-zinc-300">
                          {addonUrl}
                        </span>
                        <button
                          type="button"
                          aria-label={`Remove ${addonUrl}`}
                          onClick={() => void bridge.removeStremioAddon(addonUrl)}
                          className="shrink-0 rounded p-0.5 text-zinc-400 hover:bg-white/10 hover:text-rose-300"
                        >
                          <X className="h-3 w-3" />
                        </button>
                      </div>
                    ))}
                  </div>
                )}
              </div>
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

            {/* Screen Sharing & Privacy */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5 space-y-2">
              <div className="font-medium text-zinc-200">
                Screen Sharing &amp; Privacy
              </div>

              <div className="flex items-center justify-between gap-2">
                <div className="min-w-0">
                  <div className="text-[11px] font-medium text-zinc-200">
                    Hide from Screen Capture
                  </div>
                  <div className="text-[10px] text-zinc-400">
                    {platformCapabilities.supportsExcludeFromCapture
                      ? 'Invisible to Discord, OBS & monitor shares'
                      : 'Not supported by Linux display servers'}
                  </div>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-label="Hide from Screen Capture"
                  aria-checked={Boolean(state.excludeFromCapture)}
                  disabled={!platformCapabilities.supportsExcludeFromCapture}
                  title={
                    !platformCapabilities.supportsExcludeFromCapture
                      ? 'Not supported by Linux display servers'
                      : undefined
                  }
                  onClick={() =>
                    void bridge.setExcludeFromCapture(!state.excludeFromCapture)
                  }
                  className={`shrink-0 rounded-full px-2.5 py-0.5 text-[10px] font-semibold disabled:cursor-not-allowed disabled:opacity-45 ${
                    state.excludeFromCapture
                      ? 'border border-cyan-400/40 bg-cyan-400/20 text-cyan-200'
                      : 'border border-white/10 bg-white/5 text-zinc-400'
                  }`}
                >
                  {state.excludeFromCapture ? 'On' : 'Off'}
                </button>
              </div>

              {platformCapabilities.supportsScreenShareMode ? (
                <div className="flex items-center justify-between gap-2 border-t border-white/10 pt-2">
                  <div className="min-w-0">
                    <div className="text-[11px] font-medium text-zinc-200">
                      Discord / OBS Single-Window Share Mode
                    </div>
                    <div className="text-[10px] text-zinc-400">
                      Select <span className="text-zinc-200">FloatPlay Video (Screen Share)</span> in Discord or OBS Window Capture
                    </div>
                  </div>
                  <button
                    type="button"
                    role="switch"
                    aria-label="Discord / OBS Single-Window Share Mode"
                    aria-checked={Boolean(state.screenShareMode)}
                    onClick={() =>
                      void bridge.setScreenShareMode(!state.screenShareMode)
                    }
                    className={`shrink-0 rounded-full px-2.5 py-0.5 text-[10px] font-semibold ${
                      state.screenShareMode
                        ? 'border border-emerald-400/40 bg-emerald-500/20 text-emerald-200'
                        : 'border border-white/10 bg-white/5 text-zinc-400'
                    }`}
                  >
                    {state.screenShareMode ? 'On' : 'Off'}
                  </button>
                </div>
              ) : (
                <div className="border-t border-white/10 pt-2">
                  <div className="text-[11px] font-medium text-zinc-200">
                    Window Capture
                  </div>
                  <div className="text-[10px] text-zinc-400">
                    Standard Window Capture in Discord or OBS already captures FloatPlay directly on this platform.
                  </div>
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
                {platformCapabilities.supportsGameHook ? (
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
                ) : (
                  <span className="rounded bg-white/10 px-1.5 py-0.5 text-[9px] font-medium text-zinc-400">
                    Windows only
                  </span>
                )}
              </div>

              {!platformCapabilities.supportsGameHook ? (
                <p className="mt-1.5 text-[10px] text-zinc-400">
                  Windows only (DirectX/Vulkan). Use Always-on-Top overlay mode on this platform.
                </p>
              ) : (
                <>
                  <div className="mt-1.5 flex items-center gap-1.5 rounded-lg border border-cyan-400/20 bg-cyan-500/10 px-2 py-1 text-[10px] text-cyan-200">
                    <Keyboard className="h-3 w-3 shrink-0" />
                    <span>
                      Opt-in hook · Press{' '}
                      <kbd className="font-mono font-bold">
                        {formatComboForPlatform(
                          'Ctrl+Shift+Space',
                          platformCapabilities.primaryModifierLabel,
                        )}
                      </kbd>{' '}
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
                </>
              )}
            </section>
          </div>
        )}

        {activeTab === 'keys' && (
          <div className="space-y-4">
            <div className="flex items-center justify-between gap-2">
              <div className="text-[11px] font-medium text-white/75">
                Click a shortcut to rebind. Press <span className="text-white">Esc</span> to cancel.
              </div>
              <button
                type="button"
                onClick={() => {
                  setRecordingKeybind(null);
                  setKeybindStatus('Defaults restored');
                  void bridge.resetKeybinds();
                }}
                className="flex shrink-0 items-center gap-1 rounded-md border border-white/15 bg-white/5 px-2 py-1 text-[10px] font-semibold text-white/80 hover:bg-white/10"
              >
                <RotateCcw className="h-3 w-3" />
                Reset All
              </button>
            </div>

            {keybindStatus && (
              <div className="rounded-md border border-cyan-400/30 bg-cyan-500/10 px-2.5 py-1.5 text-[11px] text-cyan-200">
                {keybindStatus}
              </div>
            )}

            {(['player', 'global'] as const).map((category) => (
              <section key={category} className="space-y-1.5">
                <div className="text-[10px] font-semibold tracking-wider text-white/50 uppercase">
                  {category === 'player' ? 'Player Hotkeys' : 'Global Desktop Shortcuts'}
                </div>
                <div className="space-y-1.5">
                  {KEYBIND_DEFINITIONS.filter((def) => def.category === category).map((def) => {
                    const isRecording = recordingKeybind === def.id;
                    const currentCombo = keybinds[def.id] ?? DEFAULT_KEYBINDS[def.id];
                    const isModified = currentCombo !== def.defaultCombo;
                    return (
                      <div
                        key={def.id}
                        className="flex items-center justify-between gap-2 rounded-lg border border-white/10 bg-white/[0.03] px-2.5 py-1.5"
                      >
                        <span className="truncate text-[11px] font-medium text-white/85">
                          {def.label}
                        </span>
                        <div className="flex shrink-0 items-center gap-1">
                          <button
                            type="button"
                            onClick={() => {
                              setKeybindStatus(null);
                              setRecordingKeybind(isRecording ? null : def.id);
                            }}
                            className={`rounded-md border px-2 py-0.5 font-mono text-[10px] font-semibold transition ${
                              isRecording
                                ? 'border-cyan-400 bg-cyan-500/25 text-cyan-100 animate-pulse'
                                : 'border-white/15 bg-black/40 text-white/90 hover:border-white/30'
                            }`}
                          >
                            {isRecording
                              ? 'Press keys…'
                              : formatComboForPlatform(
                                  currentCombo,
                                  platformCapabilities.primaryModifierLabel,
                                )}
                          </button>
                          {isModified && (
                            <button
                              type="button"
                              title={`Reset to ${formatComboForPlatform(
                                def.defaultCombo,
                                platformCapabilities.primaryModifierLabel,
                              )}`}
                              onClick={() => {
                                setKeybindStatus(null);
                                void bridge.setKeybinds({ [def.id]: def.defaultCombo });
                              }}
                              className="rounded-md p-1 text-white/50 hover:bg-white/10 hover:text-white"
                            >
                              <RotateCcw className="h-3 w-3" />
                            </button>
                          )}
                        </div>
                      </div>
                    );
                  })}
                </div>
              </section>
            ))}
          </div>
        )}

        {/* TAB 6: EPISODES (Dynamic Stremio Series) */}
        {activeTab === 'episodes' && (
          <div className="space-y-2.5">
            {!stremioContext ? (
              <div className="rounded-xl border border-white/10 bg-white/[0.03] p-4 text-center text-[11px] text-zinc-400">
                No Stremio series is currently active.
              </div>
            ) : (
              <>
                <div className="flex items-center justify-between gap-2">
                  <div className="min-w-0">
                    <div className="truncate font-semibold text-zinc-100">
                      {stremioContext.seriesTitle}
                    </div>
                    <div className="text-[10px] text-zinc-400">
                      {stremioContext.imdbId}
                      {stremioContext.activeSeason != null &&
                      stremioContext.activeEpisode != null
                        ? ` · S${String(stremioContext.activeSeason).padStart(2, '0')}E${String(stremioContext.activeEpisode).padStart(2, '0')}`
                        : ''}
                    </div>
                  </div>
                  {nextStremioEpisode && (
                    <button
                      type="button"
                      disabled={switchingEpisodeId !== null}
                      onClick={() => {
                        setSwitchingEpisodeId(nextStremioEpisode.id);
                        setStreamsError(null);
                        void bridge
                          .playNextStremioEpisode()
                          .then((res) => {
                            if (!res.switched && res.message) {
                              setStreamsError(res.message);
                            }
                          })
                          .catch((err) =>
                            setStreamsError(
                              err instanceof Error ? err.message : String(err),
                            ),
                          )
                          .finally(() => setSwitchingEpisodeId(null));
                      }}
                      className="flex shrink-0 items-center gap-1 rounded-lg border border-cyan-400/40 bg-cyan-500/20 px-2 py-1 text-[10px] font-semibold text-cyan-200 hover:bg-cyan-500/30 disabled:opacity-50"
                    >
                      <SkipForward className="h-3 w-3 fill-current" />
                      Next S{String(nextStremioEpisode.season).padStart(2, '0')}E
                      {String(nextStremioEpisode.episode).padStart(2, '0')}
                    </button>
                  )}
                </div>

                {/* Season Selector Pills */}
                {stremioContext.seasons.length > 0 && (
                  <div className="flex flex-wrap gap-1">
                    {stremioContext.seasons.map((seasonNum) => {
                      const active = selectedSeason === seasonNum;
                      return (
                        <button
                          key={seasonNum}
                          type="button"
                          onClick={() => {
                            setSelectedSeason(seasonNum);
                            setExpandedEpisodeId(null);
                            setStreamsError(null);
                          }}
                          className={`rounded-lg border px-2 py-0.5 text-[10px] font-semibold transition-colors ${
                            active
                              ? 'border-cyan-400/45 bg-cyan-500/20 text-cyan-200'
                              : 'border-white/10 bg-white/5 text-zinc-400 hover:bg-white/10 hover:text-zinc-200'
                          }`}
                        >
                          S{seasonNum}
                        </button>
                      );
                    })}
                  </div>
                )}

                {/* Episode List */}
                <div className="space-y-1.5">
                  {stremioContext.episodes
                    .filter((ep) => ep.season === selectedSeason)
                    .map((ep: StremioEpisodeItem) => {
                      const sPad = String(ep.season).padStart(2, '0');
                      const ePad = String(ep.episode).padStart(2, '0');
                      const epTitle = `${stremioContext.seriesTitle} · S${sPad}E${ePad} — ${ep.title}`;
                      const hasInstant =
                        ep.localFileIndex != null && Boolean(stremioContext.activeInfoHash);
                      const isExpanded = expandedEpisodeId === ep.id;

                      const handleEpisodeClick = () => {
                        if (hasInstant && stremioContext.activeInfoHash) {
                          setSwitchingEpisodeId(ep.id);
                          setStreamsError(null);
                          void bridge
                            .playStremioLocalEpisode(
                              stremioContext.activeInfoHash,
                              ep.localFileIndex!,
                              epTitle,
                              stremioContext.imdbId,
                              ep.season,
                              ep.episode,
                            )
                            .catch((err) =>
                              setStreamsError(
                                err instanceof Error ? err.message : String(err),
                              ),
                            )
                            .finally(() => setSwitchingEpisodeId(null));
                          return;
                        }

                        if (isExpanded) {
                          setExpandedEpisodeId(null);
                          return;
                        }

                        setExpandedEpisodeId(ep.id);
                        setEpisodeStreams([]);
                        setStreamsError(null);
                        setStreamsLoading(true);
                        void bridge
                          .fetchStremioEpisodeStreams(
                            stremioContext.imdbId,
                            ep.season,
                            ep.episode,
                          )
                          .then((streams) => setEpisodeStreams(streams))
                          .catch((err) =>
                            setStreamsError(
                              err instanceof Error ? err.message : String(err),
                            ),
                          )
                          .finally(() => setStreamsLoading(false));
                      };

                      return (
                        <div
                          key={ep.id}
                          className={`rounded-xl border transition-colors ${
                            ep.isCurrent
                              ? 'border-cyan-400/45 bg-cyan-500/12'
                              : 'border-white/10 bg-white/[0.03] hover:border-white/20'
                          }`}
                        >
                          <div className="flex items-center gap-2 p-2">
                            <button
                              type="button"
                              disabled={switchingEpisodeId === ep.id}
                              onClick={handleEpisodeClick}
                              className="flex min-w-0 flex-1 items-center gap-2 text-left"
                            >
                              {ep.thumbnail ? (
                                <img
                                  src={ep.thumbnail}
                                  alt={ep.title}
                                  className="h-9 w-16 shrink-0 rounded-md object-cover bg-black/40"
                                />
                              ) : (
                                <div className="flex h-9 w-12 shrink-0 items-center justify-center rounded-md border border-white/10 bg-black/40 font-mono text-[10px] font-bold text-zinc-300">
                                  E{ePad}
                                </div>
                              )}
                              <div className="min-w-0 flex-1">
                                <div className="flex items-center gap-1.5">
                                  <span className="font-mono text-[10px] font-semibold text-cyan-300">
                                    E{ePad}
                                  </span>
                                  {ep.isCurrent && (
                                    <span className="rounded bg-cyan-400/20 px-1.5 py-0.5 text-[9px] font-semibold text-cyan-200">
                                      Now Playing
                                    </span>
                                  )}
                                  {hasInstant && (
                                    <span className="rounded bg-emerald-500/20 px-1.5 py-0.5 text-[9px] font-semibold text-emerald-300">
                                      Instant
                                    </span>
                                  )}
                                  {ep.watched && !ep.isCurrent && (
                                    <span className="rounded bg-white/10 px-1.5 py-0.5 text-[9px] text-zinc-400">
                                      Watched
                                    </span>
                                  )}
                                </div>
                                <div className="truncate text-[11px] font-medium text-zinc-100">
                                  {ep.title}
                                </div>
                              </div>
                            </button>

                            <button
                              type="button"
                              onClick={() => {
                                if (isExpanded) {
                                  setExpandedEpisodeId(null);
                                  return;
                                }
                                setExpandedEpisodeId(ep.id);
                                setEpisodeStreams([]);
                                setStreamsError(null);
                                setStreamsLoading(true);
                                void bridge
                                  .fetchStremioEpisodeStreams(
                                    stremioContext.imdbId,
                                    ep.season,
                                    ep.episode,
                                  )
                                  .then((streams) => setEpisodeStreams(streams))
                                  .catch((err) =>
                                    setStreamsError(
                                      err instanceof Error ? err.message : String(err),
                                    ),
                                  )
                                  .finally(() => setStreamsLoading(false));
                              }}
                              className="shrink-0 rounded-lg border border-white/10 bg-white/5 px-2 py-1 text-[10px] font-medium text-zinc-300 hover:bg-white/10 hover:text-white"
                            >
                              Streams
                            </button>
                          </div>

                          {isExpanded && (
                            <div className="border-t border-white/8 bg-black/30 p-2 space-y-1.5">
                              {streamsLoading && (
                                <div className="text-[10px] text-zinc-400">
                                  Querying Stremio addons…
                                </div>
                              )}
                              {streamsError && (
                                <div className="rounded-md border border-rose-500/30 bg-rose-500/10 px-2 py-1 text-[10px] text-rose-200">
                                  {streamsError}
                                </div>
                              )}
                              {!streamsLoading &&
                                !streamsError &&
                                episodeStreams.length === 0 && (
                                  <div className="flex items-center justify-between gap-2 text-[10px] text-zinc-400">
                                    <span>
                                      {stremioAuth.connected ||
                                      (stremioAuth.customAddons?.length ?? 0) > 0
                                        ? 'No addon streams found for this episode.'
                                        : 'Sign in to Stremio or add a custom addon URL (e.g. Torrentio) in Sync.'}
                                    </span>
                                    {!stremioAuth.connected && (
                                      <button
                                        type="button"
                                        onClick={() => selectTab('sync')}
                                        className="shrink-0 rounded-md bg-cyan-500/20 px-2 py-0.5 font-semibold text-cyan-200 hover:bg-cyan-500/30"
                                      >
                                        Sync → Addons
                                      </button>
                                    )}
                                  </div>
                                )}
                              {!streamsLoading &&
                                episodeStreams.map((stream, idx) => (
                                  <div
                                    key={`${ep.id}-stream-${idx}`}
                                    className="flex items-center justify-between gap-2 rounded-lg border border-white/8 bg-white/[0.03] px-2 py-1.5"
                                  >
                                    <div className="min-w-0 flex-1">
                                      <div className="flex items-center gap-1.5">
                                        <span className="rounded bg-violet-500/20 px-1.5 py-0.5 text-[9px] font-semibold text-violet-200">
                                          {stream.addonName}
                                        </span>
                                        {stream.name && (
                                          <span className="truncate text-[10px] font-medium text-zinc-200">
                                            {stream.name}
                                          </span>
                                        )}
                                      </div>
                                      {(stream.title || stream.description) && (
                                        <div className="mt-0.5 line-clamp-2 text-[10px] text-zinc-400">
                                          {stream.title ?? stream.description}
                                        </div>
                                      )}
                                    </div>
                                    <button
                                      type="button"
                                      onClick={() => {
                                        setSwitchingEpisodeId(ep.id);
                                        void bridge
                                          .playStremioAddonStream(
                                            stream,
                                            stremioContext.imdbId,
                                            ep.season,
                                            ep.episode,
                                            epTitle,
                                          )
                                          .catch((err) =>
                                            setStreamsError(
                                              err instanceof Error
                                                ? err.message
                                                : String(err),
                                            ),
                                          )
                                          .finally(() => setSwitchingEpisodeId(null));
                                      }}
                                      className="flex shrink-0 items-center gap-1 rounded-md bg-cyan-500/20 px-2 py-1 text-[10px] font-semibold text-cyan-200 hover:bg-cyan-500/30"
                                    >
                                      <Play className="h-2.5 w-2.5 fill-current" />
                                      Play
                                    </button>
                                  </div>
                                ))}
                            </div>
                          )}
                        </div>
                      );
                    })}
                </div>
              </>
            )}
          </div>
        )}
      </div>
    </aside>
  );
}
