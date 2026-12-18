import { useCallback, useEffect, useRef, useState } from 'react';
import {
  AlertTriangle,
  Check,
  ChevronDown,
  ChevronUp,
  Command,
  Crop,
  FlipHorizontal,
  FlipVertical,
  Gamepad2,
  KeyRound,
  Keyboard,
  Layers,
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
  Subtitles,
  Tv,
  X,
  Zap,
} from 'lucide-react';
import {
  ASPECT_RATIO_PRESETS,
  SPEED_MAX,
  SPEED_MIN,
  type BufferPreset,
  type SkipSegmentCategory,
} from '@floatplay/protocol';
import { formatTimestamp, getSkipCategoryVisual } from '../lib/timeline.ts';
import {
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
  resolveEffectiveSubLang,
  type DesktopBridgeSnapshot,
  type FloatPlayDesktopBridge,
  type StremioAddonStream,
  type StremioEpisodeItem,
  type StremioEpisodeStreamsPartialDto,
  type StremioEpisodeStreamsResponse,
  type StremioUserAddon,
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
  { id: 'tracks', label: 'Tracks', icon: Subtitles },
  { id: 'sync', label: 'Sync', icon: Tv },
  { id: 'overlay', label: 'Overlay', icon: Gamepad2 },
  { id: 'keys', label: 'Keys', icon: Keyboard },
];

const BUFFER_PRESET_OPTIONS: ReadonlyArray<{
  id: BufferPreset;
  label: string;
  detail: string;
}> = [
  { id: 'fast_start', label: 'Fast Start', detail: '20s · 64 MB' },
  { id: 'balanced', label: 'Balanced', detail: '60s · 128 MB' },
  { id: 'low_internet', label: 'Low Internet', detail: '120s · 256 MB' },
];

const SUBTITLE_LANGUAGE_OPTIONS: ReadonlyArray<{
  code: string;
  label: string;
}> = [
  { code: 'en', label: 'English (en)' },
  { code: 'pt-br', label: 'Portuguese (Brazil) (pt-br)' },
  { code: 'pt', label: 'Portuguese (pt)' },
  { code: 'es', label: 'Spanish (es)' },
  { code: 'fr', label: 'French (fr)' },
  { code: 'de', label: 'German (de)' },
  { code: 'it', label: 'Italian (it)' },
  { code: 'ja', label: 'Japanese (ja)' },
  { code: 'ko', label: 'Korean (ko)' },
  { code: 'zh', label: 'Chinese (zh)' },
  { code: 'ru', label: 'Russian (ru)' },
  { code: 'ar', label: 'Arabic (ar)' },
  { code: 'tr', label: 'Turkish (tr)' },
  { code: 'pl', label: 'Polish (pl)' },
  { code: 'nl', label: 'Dutch (nl)' },
];

const AUTO_SKIP_CATEGORY_CHIPS: ReadonlyArray<{
  id: string;
  label: string;
  categories: readonly SkipSegmentCategory[];
}> = [
  { id: 'intro', label: 'Intro', categories: ['intro'] },
  { id: 'op', label: 'Opening', categories: ['op'] },
  { id: 'recap', label: 'Recap', categories: ['recap'] },
  { id: 'outro', label: 'Outro', categories: ['outro', 'ed'] },
  { id: 'credits', label: 'Credits', categories: ['credits'] },
  { id: 'sponsor', label: 'Sponsor', categories: ['sponsor'] },
];

function normalizeVisibleTab(
  tab?: InspectorTabId,
  allowEpisodes = false,
): InspectorTabId {
  if (!tab || tab === 'audio' || tab === 'color') {
    return 'speed';
  }
  if (tab === 'episodes' && !allowEpisodes) {
    return 'sync';
  }
  return tab;
}

interface EpisodeStreamsEntry {
  loading: boolean;
  queriedAddons?: number;
  totalAddons?: number;
  response: StremioEpisodeStreamsResponse | null;
  error: string | null;
}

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
    stremioAddons,
    stremioContext,
    stremioPlayerFallback,
    openSubtitlesResults,
    openSubtitlesLoading,
    preferredSubLang,
    systemSubLang,
    autoRestoreLastMedia,
    availableSubtitles,
    availableAudioTracks,
    stremioDesktopIntegration,
    keybinds,
    platformCapabilities,
  } = snapshot;
  const mods = state.modifiers;

  const hasSignedInEpisodes = Boolean(stremioAuth.connected && stremioContext);
  const allowEpisodesTab =
    hasSignedInEpisodes ||
    stremioAuth.connected ||
    initialTab === 'episodes' ||
    snapshot.inspectorTab === 'episodes';
  const activeFallback = stremioAuth.connected ? stremioPlayerFallback : null;
  const visibleTabs = allowEpisodesTab
    ? [...TABS, { id: 'episodes' as InspectorTabId, label: 'Episodes', icon: ListVideo }]
    : TABS;

  const [activeTab, setActiveTab] = useState<InspectorTabId>(
    normalizeVisibleTab(initialTab ?? snapshot.inspectorTab, allowEpisodesTab),
  );
  const [cropW, setCropW] = useState('1920');
  const [cropH, setCropH] = useState('804');
  const [cropX, setCropX] = useState('0');
  const [cropY, setCropY] = useState('138');
  const [subQuery, setSubQuery] = useState('');
  const [openSubLangOverride, setOpenSubLangOverride] = useState<string | null>(null);
  const [loadingAudioId, setLoadingAudioId] = useState<string | null>(null);
  const [audioActionError, setAudioActionError] = useState<string | null>(null);
  const [loadingSubId, setLoadingSubId] = useState<string | null>(null);
  const [subActionError, setSubActionError] = useState<string | null>(null);
  const [desktopIntegrationLoading, setDesktopIntegrationLoading] = useState(false);
  const [desktopIntegrationError, setDesktopIntegrationError] = useState<string | null>(null);
  const [gameAttachError, setGameAttachError] = useState<string | null>(null);
  const [recordingKeybind, setRecordingKeybind] = useState<KeybindActionId | null>(null);
  const [keybindStatus, setKeybindStatus] = useState<string | null>(null);

  // Stremio Episodes & Addons state
  const [selectedSeason, setSelectedSeason] = useState<number>(
    stremioContext?.activeSeason ?? stremioContext?.seasons[0] ?? 1,
  );
  const [streamsError, setStreamsError] = useState<string | null>(null);
  const [switchingEpisodeId, setSwitchingEpisodeId] = useState<string | null>(null);
  const [switchingStreamKey, setSwitchingStreamKey] = useState<string | null>(null);
  const [failedThumbnails, setFailedThumbnails] = useState<Record<string, boolean>>({});
  const [addonsStripOpen, setAddonsStripOpen] = useState(false);
  const [addonsRefreshing, setAddonsRefreshing] = useState(false);
  const [togglingAddonId, setTogglingAddonId] = useState<string | null>(null);
  const [expandedEpisodeId, setExpandedEpisodeId] = useState<string | null>(null);
  const [episodeStreamsById, setEpisodeStreamsById] = useState<
    Record<string, EpisodeStreamsEntry>
  >({});
  const lastFallbackKeyRef = useRef<string | null>(null);
  const hydratedAddonsForEmailRef = useRef<string | null>(null);
  const wasStremioConnectedRef = useRef<boolean>(stremioAuth.connected);

  // Stremio Account & Custom Addons state
  const [stremioEmail, setStremioEmail] = useState('');
  const [stremioPassword, setStremioPassword] = useState('');
  const [stremioAuthKey, setStremioAuthKey] = useState('');
  const [stremioAddonUrl, setStremioAddonUrl] = useState('');
  const [showAuthKeyInput, setShowAuthKeyInput] = useState(false);
  const [stremioLoading, setStremioLoading] = useState(false);
  const [stremioError, setStremioError] = useState<string | null>(null);
  const nextStremioEpisode = hasSignedInEpisodes
    ? findNextStremioEpisode(stremioContext)
    : null;

  const streamCapableAddons = stremioAddons.filter((a) => a.supportsSeriesStreams);
  const enabledStreamAddonsCount = streamCapableAddons.filter((a) => a.enabled).length;
  const effectiveSearchLang = resolveEffectiveSubLang(
    preferredSubLang,
    systemSubLang,
    openSubLangOverride ?? undefined,
  );
  const desktopIntegrationActive = Boolean(
    stremioDesktopIntegration?.installed ||
      (stremioDesktopIntegration?.m3uAssociated &&
        stremioDesktopIntegration.serverJsPaths.length === 0),
  );

  const loadEpisodeStreams = useCallback(
    (
      imdbId: string,
      ep: Pick<StremioEpisodeItem, 'id' | 'season' | 'episode'>,
      forceRefresh = false,
    ) => {
      setEpisodeStreamsById((prev) => ({
        ...prev,
        [ep.id]: {
          loading: true,
          response: forceRefresh ? null : (prev[ep.id]?.response ?? null),
          error: null,
        },
      }));
      void bridge
        .fetchStremioEpisodeStreams(
          imdbId,
          ep.season,
          ep.episode,
          undefined,
          forceRefresh,
        )
        .then((response) => {
          setEpisodeStreamsById((prev) => ({
            ...prev,
            [ep.id]: {
              loading: false,
              queriedAddons: response.queriedAddons,
              totalAddons: prev[ep.id]?.totalAddons,
              response,
              error: null,
            },
          }));
        })
        .catch((err) => {
          setEpisodeStreamsById((prev) => ({
            ...prev,
            [ep.id]: {
              loading: false,
              response: null,
              error: err instanceof Error ? err.message : String(err),
            },
          }));
        });
    },
    [bridge],
  );

  useEffect(() => {
    return bridge.onStremioEpisodeStreamsPartial(
      (partial: StremioEpisodeStreamsPartialDto) => {
        if (!stremioContext || partial.imdbId !== stremioContext.imdbId) {
          return;
        }
        const epId =
          stremioContext.episodes.find(
            (ep) => ep.season === partial.season && ep.episode === partial.episode,
          )?.id ?? `${partial.imdbId}:${partial.season}:${partial.episode}`;
        setEpisodeStreamsById((prev) => ({
          ...prev,
          [epId]: {
            loading: !partial.done,
            queriedAddons: partial.queriedAddons,
            totalAddons: partial.totalAddons,
            response: {
              imdbId: partial.imdbId,
              season: partial.season,
              episode: partial.episode,
              streams: partial.streams,
              queriedAddons: partial.queriedAddons,
              errors: partial.errors,
            },
            error: null,
          },
        }));
      },
    );
  }, [bridge, stremioContext]);

  useEffect(() => {
    if (activeTab === 'sync' && stremioDesktopIntegration === null) {
      void bridge.getStremioDesktopIntegration();
    }
  }, [activeTab, bridge, stremioDesktopIntegration]);

  useEffect(() => {
    if (activeTab === 'overlay') {
      void bridge.ensureGameProcessesLoaded();
    }
  }, [activeTab, bridge]);

  // Redirect off Episodes only when a previously signed-in Stremio session signs out.
  useEffect(() => {
    const wasConnected = wasStremioConnectedRef.current;
    wasStremioConnectedRef.current = stremioAuth.connected;
    if (activeTab === 'episodes' && wasConnected && !stremioAuth.connected) {
      setActiveTab('sync');
      bridge.setInspectorTab('sync');
    }
  }, [activeTab, bridge, stremioAuth.connected]);

  // Clear per-episode stream cache when series changes or user disconnects.
  useEffect(() => {
    setExpandedEpisodeId(null);
    setEpisodeStreamsById({});
    setStreamsError(null);
  }, [stremioAuth.connected, stremioContext?.imdbId]);

  // Hydrate synced addons once per signed-in session when viewing Sync or Episodes.
  useEffect(() => {
    if (!stremioAuth.connected) {
      hydratedAddonsForEmailRef.current = null;
      return;
    }
    if (
      (activeTab === 'sync' || activeTab === 'episodes') &&
      stremioAddons.length === 0
    ) {
      const sessionKey = stremioAuth.email ?? '__connected__';
      if (hydratedAddonsForEmailRef.current === sessionKey) return;
      hydratedAddonsForEmailRef.current = sessionKey;
      setAddonsRefreshing(true);
      void bridge
        .listStremioAddons(false)
        .catch(() => undefined)
        .finally(() => setAddonsRefreshing(false));
    }
  }, [activeTab, bridge, stremioAddons.length, stremioAuth.connected, stremioAuth.email]);

  useEffect(() => {
    if (!stremioContext) return;
    const derivedSeasons =
      stremioContext.seasons.length > 0
        ? stremioContext.seasons
        : Array.from(new Set(stremioContext.episodes.map((ep) => ep.season))).sort(
            (a, b) => a - b,
          );
    if (stremioContext.activeSeason != null) {
      setSelectedSeason(stremioContext.activeSeason);
    } else if (derivedSeasons.length > 0) {
      setSelectedSeason((prev) =>
        derivedSeasons.includes(prev) ? prev : derivedSeasons[0]!,
      );
    }
  }, [
    stremioContext?.imdbId,
    stremioContext?.activeSeason,
    stremioContext?.seasons,
    stremioContext?.episodes,
  ]);

  // Auto-switch season and auto-expand the target episode when a player fallback arrives.
  useEffect(() => {
    if (!activeFallback || !stremioContext) {
      lastFallbackKeyRef.current = null;
      return;
    }
    const fallbackKey = `${activeFallback.imdbId}:${activeFallback.season}:${activeFallback.episode}:${activeFallback.reasonKind}:${activeFallback.message}`;
    if (lastFallbackKeyRef.current === fallbackKey) {
      return;
    }
    lastFallbackKeyRef.current = fallbackKey;
    setSelectedSeason(activeFallback.season);
    const matchingEp = stremioContext.episodes.find(
      (ep) =>
        ep.season === activeFallback.season && ep.episode === activeFallback.episode,
    );
    if (matchingEp) {
      setExpandedEpisodeId(matchingEp.id);
      loadEpisodeStreams(stremioContext.imdbId, matchingEp);
    }
    if (
      activeFallback.hasDisabledAddons &&
      activeFallback.sameAddonStreams.length === 0 &&
      activeFallback.otherAddonStreams.length === 0
    ) {
      setAddonsStripOpen(true);
    }
  }, [activeFallback, loadEpisodeStreams, stremioContext]);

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
      setActiveTab(normalizeVisibleTab(initialTab, allowEpisodesTab));
    }
  }, [allowEpisodesTab, initialTab]);

  useEffect(() => {
    setActiveTab(normalizeVisibleTab(snapshot.inspectorTab, allowEpisodesTab));
  }, [allowEpisodesTab, snapshot.inspectorTab]);

  const handleRefreshAddons = useCallback(() => {
    if (addonsRefreshing) return;
    setAddonsRefreshing(true);
    setStremioError(null);
    setStreamsError(null);
    void bridge
      .listStremioAddons(true)
      .then(() => {
        setEpisodeStreamsById({});
        if (expandedEpisodeId && stremioContext) {
          const ep = stremioContext.episodes.find((item) => item.id === expandedEpisodeId);
          if (ep) {
            loadEpisodeStreams(stremioContext.imdbId, ep, true);
          }
        }
      })
      .catch((err) => {
        const msg = err instanceof Error ? err.message : String(err);
        setStremioError(msg);
        setStreamsError(msg);
      })
      .finally(() => setAddonsRefreshing(false));
  }, [addonsRefreshing, bridge, expandedEpisodeId, loadEpisodeStreams, stremioContext]);

  const handleToggleAddon = useCallback(
    (addon: StremioUserAddon) => {
      if (togglingAddonId) return;
      setTogglingAddonId(addon.id);
      setStremioError(null);
      setStreamsError(null);
      void bridge
        .setStremioAddonEnabled(addon.id, !addon.enabled)
        .then(() => {
          setEpisodeStreamsById({});
          if (expandedEpisodeId && stremioContext) {
            const ep = stremioContext.episodes.find(
              (item) => item.id === expandedEpisodeId,
            );
            if (ep) {
              loadEpisodeStreams(stremioContext.imdbId, ep, true);
            }
          }
        })
        .catch((err) => {
          const msg = err instanceof Error ? err.message : String(err);
          setStremioError(msg);
          setStreamsError(msg);
        })
        .finally(() => setTogglingAddonId(null));
    },
    [bridge, expandedEpisodeId, loadEpisodeStreams, stremioContext, togglingAddonId],
  );

  const handlePlayAddonStream = useCallback(
    (
      stream: StremioAddonStream,
      imdbId: string,
      season: number,
      episode: number,
      episodeTitle: string,
    ) => {
      if (!stremioContext) return;
      const sPad = String(season).padStart(2, '0');
      const ePad = String(episode).padStart(2, '0');
      const fullTitle = `${stremioContext.seriesTitle} · S${sPad}E${ePad} — ${episodeTitle}`;
      setSwitchingStreamKey(stream.streamKey || `${stream.addonId}:${stream.name ?? ''}`);
      setStreamsError(null);
      void bridge
        .playStremioAddonStream(stream, imdbId, season, episode, fullTitle)
        .catch((err) => {
          setStreamsError(err instanceof Error ? err.message : String(err));
        })
        .finally(() => setSwitchingStreamKey(null));
    },
    [bridge, stremioContext],
  );

  useEffect(() => {
    if (mods.crop && mods.crop !== 'auto') {
      setCropW(String(mods.crop.w));
      setCropH(String(mods.crop.h));
      setCropX(String(mods.crop.x));
      setCropY(String(mods.crop.y));
    }
  }, [mods.crop]);

  useEffect(() => {
    setLoadingAudioId(null);
    setAudioActionError(null);
  }, [state.media?.url]);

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
        <div className="pointer-events-none min-w-0 flex-1 pr-2">
          <div className="flex items-center gap-1.5">
            <Sparkles className="h-3.5 w-3.5 text-cyan-400" />
            <span className="text-xs font-semibold tracking-tight text-white">
              Inspector
            </span>
          </div>
          <p className="truncate text-[10px] text-zinc-400">
            {state.media?.title ?? 'No media loaded'}
          </p>
        </div>

        <div className="flex shrink-0 items-center gap-1">
          <button
            type="button"
            title={`Command Palette (${platformCapabilities.primaryModifierLabel}+K)`}
            aria-label="Open Command Palette"
            onClick={() => void bridge.openCommandPalette()}
            className="flex items-center gap-1 rounded-lg border border-white/10 bg-white/5 px-2 py-1 text-[10px] font-medium text-zinc-300 hover:bg-white/10 hover:text-white"
          >
            <Command className="h-3 w-3" />
            Palette
          </button>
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
          visibleTabs.length >= 7
            ? 'grid-cols-4'
            : visibleTabs.length === 6
              ? 'grid-cols-6'
              : visibleTabs.length === 5
                ? 'grid-cols-5'
                : 'grid-cols-4'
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
              className={`flex flex-col items-center justify-center gap-0.5 rounded-xl px-0.5 py-1.5 text-[9.5px] font-medium leading-tight transition-colors ${
                active
                  ? 'bg-cyan-400/20 text-cyan-200 border border-cyan-400/35'
                  : 'text-zinc-400 hover:bg-white/8 hover:text-zinc-200 border border-transparent'
              }`}
            >
              <Icon className="h-3.5 w-3.5" />
              <span className="max-w-full truncate">{label}</span>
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
              <div className="mb-1.5 flex items-center justify-between gap-2">
                <span className="font-medium text-zinc-200">Playback Speed</span>
                <div className="flex items-center gap-1.5">
                  {(state.silenceActive ||
                    state.holdBoostActive ||
                    Math.abs(state.effectiveSpeed - mods.speed) > 0.01) && (
                    <span
                      title="Live effective playback speed"
                      className={`rounded-full border px-1.5 py-0.5 font-mono text-[10px] font-semibold ${
                        state.holdBoostActive
                          ? 'border-amber-400/50 bg-amber-400/20 text-amber-200'
                          : 'border-emerald-400/50 bg-emerald-400/20 text-emerald-200'
                      }`}
                    >
                      Live {state.effectiveSpeed.toFixed(2)}×
                    </span>
                  )}
                  <span className="font-mono text-xs font-semibold text-cyan-300">
                    {mods.speed.toFixed(2)}×
                  </span>
                </div>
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
                      void bridge.setHoldBoostMultiplier(Number(e.target.value))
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

            {/* Skip Sources, Auto-Skip & Next Episode Prompt */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="mb-1.5 flex items-center justify-between gap-2">
                <span className="font-medium text-zinc-200">
                  Skip Sections &amp; Providers
                </span>
              </div>
              <div className="grid grid-cols-2 gap-1.5 text-[10px]">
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
                      introDbEnabled: !skipPrefs.introDbEnabled,
                    })
                  }
                  className={`rounded-lg border px-2 py-1.5 font-medium ${
                    skipPrefs.introDbEnabled
                      ? 'border-violet-400/40 bg-violet-500/20 text-violet-200'
                      : 'border-white/10 bg-white/5 text-zinc-400'
                  }`}
                >
                  IntroDB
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

              <div className="mt-2.5 space-y-2 border-t border-white/10 pt-2">
                <div className="flex items-center justify-between gap-2">
                  <div className="min-w-0">
                    <div className="text-[11px] font-medium text-zinc-200">
                      Auto-Skip Segments
                    </div>
                    <div className="text-[10px] text-zinc-400">
                      When off, sections appear on the timeline with a manual Skip button.
                    </div>
                  </div>
                  <button
                    type="button"
                    role="switch"
                    aria-label="Auto-Skip Segments"
                    aria-checked={skipPrefs.autoSkipEnabled}
                    onClick={() =>
                      void bridge.setSkipPreferences({
                        autoSkipEnabled: !skipPrefs.autoSkipEnabled,
                      })
                    }
                    className={`shrink-0 rounded-full px-2.5 py-0.5 text-[10px] font-semibold ${
                      skipPrefs.autoSkipEnabled
                        ? 'border border-emerald-400/40 bg-emerald-500/25 text-emerald-200'
                        : 'border border-white/10 bg-white/10 text-zinc-400'
                    }`}
                  >
                    {skipPrefs.autoSkipEnabled ? 'On' : 'Off'}
                  </button>
                </div>

                <div
                  className={`flex flex-wrap gap-1 ${
                    skipPrefs.autoSkipEnabled ? '' : 'opacity-65'
                  }`}
                >
                  {AUTO_SKIP_CATEGORY_CHIPS.map((chip) => {
                    const enabled = chip.categories.some((cat) =>
                      skipPrefs.autoSkipCategories.includes(cat),
                    );
                    return (
                      <button
                        key={chip.id}
                        type="button"
                        aria-pressed={enabled}
                        onClick={() => {
                          const nextCategories = enabled
                            ? skipPrefs.autoSkipCategories.filter(
                                (cat) => !chip.categories.includes(cat),
                              )
                            : Array.from(
                                new Set([
                                  ...skipPrefs.autoSkipCategories,
                                  ...chip.categories,
                                ]),
                              );
                          void bridge.setSkipPreferences({
                            autoSkipCategories: nextCategories,
                          });
                        }}
                        className={`rounded-md border px-2 py-0.5 text-[10px] font-medium transition-colors ${
                          enabled
                            ? 'border-cyan-400/45 bg-cyan-500/20 text-cyan-100 hover:bg-cyan-500/30'
                            : 'border-white/10 bg-white/5 text-zinc-400 hover:bg-white/10 hover:text-zinc-200'
                        }`}
                      >
                        {chip.label}
                      </button>
                    );
                  })}
                </div>
              </div>

              <div className="mt-2 flex items-center justify-between gap-2 border-t border-white/10 pt-2">
                <div className="min-w-0">
                  <div className="text-[11px] font-medium text-zinc-200">
                    Next Episode Prompt
                  </div>
                  <div className="text-[10px] text-zinc-400">
                    Show floating Next Episode card at credits or end of Stremio episodes.
                  </div>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-label="Next Episode Prompt"
                  aria-checked={skipPrefs.nextEpisodePromptEnabled}
                  onClick={() =>
                    void bridge.setSkipPreferences({
                      nextEpisodePromptEnabled: !skipPrefs.nextEpisodePromptEnabled,
                    })
                  }
                  className={`shrink-0 rounded-full px-2.5 py-0.5 text-[10px] font-semibold ${
                    skipPrefs.nextEpisodePromptEnabled
                      ? 'border border-cyan-400/40 bg-cyan-500/25 text-cyan-200'
                      : 'border border-white/10 bg-white/10 text-zinc-400'
                  }`}
                >
                  {skipPrefs.nextEpisodePromptEnabled ? 'On' : 'Off'}
                </button>
              </div>

              <div className="mt-2 flex items-center justify-between gap-2 border-t border-white/10 pt-2">
                <div className="min-w-0">
                  <div className="text-[11px] font-medium text-zinc-200">
                    Auto-Play Next Episode
                  </div>
                  <div className="text-[10px] text-zinc-400">
                    Automatically start next Stremio episode after 10s unless Watch Credits is clicked.
                  </div>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-label="Auto-Play Next Episode"
                  aria-checked={skipPrefs.autoPlayNextEpisode}
                  onClick={() =>
                    void bridge.setSkipPreferences({
                      autoPlayNextEpisode: !skipPrefs.autoPlayNextEpisode,
                    })
                  }
                  className={`shrink-0 rounded-full px-2.5 py-0.5 text-[10px] font-semibold ${
                    skipPrefs.autoPlayNextEpisode
                      ? 'border border-emerald-400/40 bg-emerald-500/25 text-emerald-200'
                      : 'border border-white/10 bg-white/10 text-zinc-400'
                  } ${skipPrefs.nextEpisodePromptEnabled ? '' : 'opacity-50'}`}
                >
                  {skipPrefs.autoPlayNextEpisode ? 'On' : 'Off'}
                </button>
              </div>

              {state.skipSegments.length > 0 && (
                <div className="mt-2.5 space-y-1 border-t border-white/10 pt-2">
                  <div className="text-[10px] font-medium text-zinc-400">
                    Detected Sections ({state.skipSegments.length})
                  </div>
                  <div className="fp-scroll max-h-28 space-y-1 overflow-y-auto pr-0.5">
                    {state.skipSegments.map((seg) => {
                      const visual = getSkipCategoryVisual(seg.category);
                      const label = seg.label ?? visual.label;
                      return (
                        <div
                          key={seg.id}
                          className="flex items-center justify-between gap-1.5 rounded-lg border border-white/8 bg-black/30 px-2 py-1 text-[10px]"
                        >
                          <button
                            type="button"
                            onClick={() => void bridge.seek(seg.startSec, false)}
                            title={`Jump to ${label} (${formatTimestamp(seg.startSec)})`}
                            className="flex min-w-0 flex-1 items-center gap-1.5 text-left hover:text-white"
                          >
                            <span
                              className="h-2 w-2 shrink-0 rounded-full"
                              style={{ backgroundColor: visual.hexColor }}
                            />
                            <span className="truncate font-medium text-zinc-200">
                              {label}
                            </span>
                            <span className="shrink-0 font-mono text-[9px] text-zinc-400">
                              {formatTimestamp(seg.startSec)} – {formatTimestamp(seg.endSec)}
                            </span>
                          </button>
                          <button
                            type="button"
                            onClick={() => void bridge.triggerSkipSegment(seg)}
                            title={`Skip past ${label} (${formatTimestamp(seg.endSec)})`}
                            className="shrink-0 rounded border border-cyan-400/35 bg-cyan-500/15 px-1.5 py-0.5 text-[9px] font-semibold text-cyan-200 hover:bg-cyan-500/25"
                          >
                            Skip
                          </button>
                        </div>
                      );
                    })}
                  </div>
                </div>
              )}
            </section>

            {/* Network Buffer Preset */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="mb-1.5 flex items-center justify-between">
                <span className="font-medium text-zinc-200">Network Buffer</span>
                <span className="text-[10px] text-zinc-400">
                  {BUFFER_PRESET_OPTIONS.find((p) => p.id === snapshot.bufferPreset)?.label ??
                    'Balanced'}
                </span>
              </div>
              <div className="grid grid-cols-3 gap-1.5 text-[10px]">
                {BUFFER_PRESET_OPTIONS.map((opt) => {
                  const active = snapshot.bufferPreset === opt.id;
                  return (
                    <button
                      key={opt.id}
                      type="button"
                      aria-pressed={active}
                      onClick={() => void bridge.setBufferPreset(opt.id)}
                      className={`flex flex-col items-center rounded-lg border px-1.5 py-1.5 text-center transition-colors ${
                        active
                          ? 'border-cyan-400/50 bg-cyan-400/20 text-cyan-100'
                          : 'border-white/10 bg-white/5 text-zinc-300 hover:bg-white/10'
                      }`}
                    >
                      <span className="font-semibold">{opt.label}</span>
                      <span className="text-[9px] text-zinc-400">{opt.detail}</span>
                    </button>
                  );
                })}
              </div>
              <p className="mt-1.5 text-[10px] text-zinc-400">
                Higher readahead buffers more video ahead to prevent stalls on slow internet.
              </p>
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

        {/* TAB 3: TRACKS & SUBTITLES */}
        {activeTab === 'tracks' && (
          <div className="space-y-3">
            {/* Audio & Subtitle Track Switchers */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="mb-1.5 flex items-center justify-between font-medium text-zinc-200">
                <span>Audio Tracks</span>
                {availableAudioTracks.length > 0 && (
                  <span className="font-mono text-[10px] text-zinc-400">
                    ({availableAudioTracks.length})
                  </span>
                )}
              </div>
              {availableAudioTracks.length > 0 ? (
                <div className="space-y-1">
                  <div className="fp-scroll max-h-44 space-y-1 overflow-y-auto pr-0.5">
                    {availableAudioTracks.map((track) => {
                      const loadedTrack =
                        track.loadedTrackId != null
                          ? audioTracks.find((tr) => tr.id === track.loadedTrackId)
                          : undefined;
                      const isActive = track.selected || Boolean(loadedTrack?.selected);
                      const isLoading = loadingAudioId === track.id;
                      const codecBitrate = [
                        track.codec,
                        track.bitrateBps
                          ? `${Math.round(track.bitrateBps / 1000)}k`
                          : undefined,
                      ]
                        .filter(Boolean)
                        .join(' ');
                      return (
                        <button
                          key={track.id}
                          type="button"
                          disabled={isLoading}
                          onClick={() => {
                            setAudioActionError(null);
                            if (loadedTrack) {
                              void bridge.selectTrack('audio', loadedTrack.id);
                              return;
                            }
                            setLoadingAudioId(track.id);
                            void bridge
                              .loadAvailableAudioTrack(track.id)
                              .catch((err) => {
                                setAudioActionError(
                                  err instanceof Error ? err.message : String(err),
                                );
                              })
                              .finally(() => {
                                setLoadingAudioId((curr) =>
                                  curr === track.id ? null : curr,
                                );
                              });
                          }}
                          className={`flex w-full items-center justify-between gap-2 rounded-lg border px-2 py-1 text-left text-[11px] transition-colors disabled:opacity-60 ${
                            isActive
                              ? 'border-cyan-400/50 bg-cyan-400/15 text-cyan-100'
                              : 'border-white/10 bg-white/5 text-zinc-300 hover:bg-white/10'
                          }`}
                        >
                          <div className="flex min-w-0 flex-1 items-center gap-1.5">
                            <span className="truncate font-medium">{track.label}</span>
                            {track.isOriginal && (
                              <span className="shrink-0 rounded bg-emerald-500/20 px-1 py-0.5 text-[8px] font-semibold text-emerald-200">
                                Original
                              </span>
                            )}
                            {track.isAutoDubbed && (
                              <span className="shrink-0 rounded bg-amber-500/20 px-1 py-0.5 text-[8px] font-semibold text-amber-200">
                                Auto-dub
                              </span>
                            )}
                            {track.isDefault &&
                              !track.isOriginal &&
                              !track.isAutoDubbed && (
                                <span className="shrink-0 rounded bg-white/10 px-1 py-0.5 text-[8px] font-semibold text-zinc-300">
                                  Default
                                </span>
                              )}
                          </div>
                          <span className="shrink-0 font-mono text-[9px] text-zinc-400">
                            {isLoading ? 'Loading…' : codecBitrate}
                          </span>
                        </button>
                      );
                    })}
                  </div>
                  {audioActionError && (
                    <p className="rounded-lg border border-rose-400/30 bg-rose-500/10 px-2 py-1 text-[10px] text-rose-200">
                      {audioActionError}
                    </p>
                  )}
                </div>
              ) : (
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
              )}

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

              <div className="mb-2 flex items-center justify-between gap-2">
                <label
                  htmlFor="preferred-sub-lang"
                  className="text-[10px] text-zinc-400"
                >
                  Preferred Language
                </label>
                <select
                  id="preferred-sub-lang"
                  aria-label="Preferred Subtitle Language"
                  value={preferredSubLang}
                  onChange={(e) => {
                    setSubActionError(null);
                    void bridge.setPreferredSubLang(e.target.value).catch((err) => {
                      setSubActionError(
                        err instanceof Error ? err.message : String(err),
                      );
                    });
                  }}
                  className="max-w-[185px] rounded-lg border border-white/12 bg-black/50 px-2 py-1 text-[10px] text-zinc-100 focus:border-cyan-400/50 focus:outline-none"
                >
                  <option value="system">
                    System Default ({(systemSubLang || 'en').toUpperCase()})
                  </option>
                  <option value="off">Off</option>
                  {SUBTITLE_LANGUAGE_OPTIONS.map((opt) => (
                    <option key={opt.code} value={opt.code}>
                      {opt.label}
                    </option>
                  ))}
                  {preferredSubLang !== 'system' &&
                    preferredSubLang !== 'off' &&
                    !SUBTITLE_LANGUAGE_OPTIONS.some(
                      (opt) => opt.code === preferredSubLang,
                    ) && (
                      <option value={preferredSubLang}>{preferredSubLang}</option>
                    )}
                </select>
              </div>

              {subActionError && (
                <div className="mb-2 rounded-lg border border-rose-500/30 bg-rose-500/10 px-2 py-1 text-[10px] text-rose-200">
                  {subActionError}
                </div>
              )}

              <div className="space-y-1">
                {subTracks.length === 0 && availableSubtitles.length === 0 ? (
                  <p className="text-[10px] text-zinc-500">
                    No subtitle tracks available.
                  </p>
                ) : (
                  subTracks.map((tr) => (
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
                  ))
                )}
              </div>

              {availableSubtitles.length > 0 && (
                <div className="mt-2.5 space-y-1 border-t border-white/10 pt-2">
                  <div className="text-[10px] font-medium text-zinc-400">
                    Available Subtitles ({availableSubtitles.length})
                  </div>
                  <div className="fp-scroll max-h-44 space-y-1 overflow-y-auto pr-0.5">
                    {availableSubtitles.map((sub) => {
                      const loadedTrack =
                        sub.loadedTrackId != null
                          ? subTracks.find((tr) => tr.id === sub.loadedTrackId)
                          : undefined;
                      const isActive = Boolean(loadedTrack?.selected);
                      const isLoading = loadingSubId === sub.id;
                      const sourceBadge = sub.addonName || sub.source;
                      return (
                        <button
                          key={sub.id}
                          type="button"
                          disabled={isLoading}
                          onClick={() => {
                            setSubActionError(null);
                            if (loadedTrack) {
                              void bridge.selectTrack('sub', loadedTrack.id);
                              return;
                            }
                            setLoadingSubId(sub.id);
                            void bridge
                              .loadAvailableSubtitle(sub.id)
                              .catch((err) => {
                                setSubActionError(
                                  err instanceof Error ? err.message : String(err),
                                );
                              })
                              .finally(() => {
                                setLoadingSubId((curr) =>
                                  curr === sub.id ? null : curr,
                                );
                              });
                          }}
                          className={`flex w-full items-center justify-between gap-2 rounded-lg border px-2 py-1 text-left text-[10px] transition-colors disabled:opacity-60 ${
                            isActive
                              ? 'border-cyan-400/50 bg-cyan-400/15 text-cyan-100'
                              : 'border-white/10 bg-black/30 text-zinc-300 hover:bg-white/10'
                          }`}
                        >
                          <div className="min-w-0 flex-1">
                            <div className="flex items-center gap-1">
                              <span className="truncate font-medium">
                                {sub.label}
                              </span>
                              {sub.isAuto && (
                                <span className="shrink-0 rounded bg-amber-500/20 px-1 py-0.5 text-[8px] font-semibold text-amber-200">
                                  Auto
                                </span>
                              )}
                              {sourceBadge && (
                                <span className="shrink-0 rounded bg-cyan-500/15 px-1 py-0.5 text-[8px] font-medium text-cyan-200">
                                  {sourceBadge}
                                </span>
                              )}
                            </div>
                          </div>
                          <div className="flex shrink-0 items-center gap-1.5">
                            <span className="font-mono text-[9px] text-zinc-400">
                              {sub.lang}
                            </span>
                            <span
                              className={`rounded px-1.5 py-0.5 text-[9px] font-semibold ${
                                isActive
                                  ? 'bg-cyan-400/25 text-cyan-200'
                                  : loadedTrack
                                    ? 'bg-emerald-500/20 text-emerald-200'
                                    : 'bg-white/8 text-zinc-300'
                              }`}
                            >
                              {isLoading
                                ? 'Loading…'
                                : isActive
                                  ? 'Active'
                                  : loadedTrack
                                    ? 'Loaded'
                                    : 'Load'}
                            </span>
                          </div>
                        </button>
                      );
                    })}
                  </div>
                </div>
              )}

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
                  void bridge.searchOpenSubtitles(subQuery, effectiveSearchLang);
                }}
              >
                <input
                  type="text"
                  value={subQuery}
                  onChange={(e) => setSubQuery(e.target.value)}
                  placeholder="Title, IMDb, or leave blank for hash…"
                  className="min-w-0 flex-1 rounded-lg border border-white/10 bg-black/40 px-2 py-1 text-[11px] text-zinc-100 placeholder:text-zinc-500 focus:border-cyan-400/40 focus:outline-none"
                />
                <select
                  aria-label="OpenSubtitles Search Language"
                  value={openSubLangOverride ?? effectiveSearchLang}
                  onChange={(e) => setOpenSubLangOverride(e.target.value)}
                  className="w-[74px] shrink-0 rounded-lg border border-white/10 bg-black/50 px-1.5 py-1 text-[10px] text-zinc-100 focus:border-cyan-400/40 focus:outline-none"
                >
                  {SUBTITLE_LANGUAGE_OPTIONS.map((opt) => (
                    <option key={opt.code} value={opt.code}>
                      {opt.code}
                    </option>
                  ))}
                  {!SUBTITLE_LANGUAGE_OPTIONS.some(
                    (opt) => opt.code === (openSubLangOverride ?? effectiveSearchLang),
                  ) && (
                    <option value={openSubLangOverride ?? effectiveSearchLang}>
                      {openSubLangOverride ?? effectiveSearchLang}
                    </option>
                  )}
                </select>
                <button
                  type="submit"
                  disabled={openSubtitlesLoading}
                  className="flex shrink-0 items-center gap-1 rounded-lg bg-cyan-500/20 px-2.5 py-1 text-[11px] font-semibold text-cyan-200 hover:bg-cyan-500/30"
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
          </div>
        )}

        {/* TAB 4: SYNC (Stremio & Trakt) */}
        {activeTab === 'sync' && (
          <div className="space-y-3">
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
                <div className="space-y-2">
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

                  {/* Synced Stremio Addons */}
                  <div className="space-y-1.5 rounded-lg border border-white/8 bg-black/25 p-2">
                    <div className="flex items-center justify-between gap-2">
                      <div className="flex items-center gap-1.5">
                        <Layers className="h-3 w-3 text-cyan-300" />
                        <span className="text-[10px] font-semibold text-zinc-200">
                          Synced Stremio Addons
                        </span>
                        <span className="rounded bg-white/10 px-1 py-0.5 font-mono text-[9px] text-zinc-300">
                          {stremioAddons.filter((a) => a.enabled).length}/{stremioAddons.length}
                        </span>
                      </div>
                      <button
                        type="button"
                        disabled={addonsRefreshing}
                        onClick={handleRefreshAddons}
                        className="flex items-center gap-1 rounded-md border border-white/10 bg-white/5 px-1.5 py-0.5 text-[10px] font-medium text-zinc-300 hover:bg-white/10 hover:text-white disabled:opacity-50"
                      >
                        <RefreshCw
                          className={`h-2.5 w-2.5 ${addonsRefreshing ? 'animate-spin' : ''}`}
                        />
                        Refresh
                      </button>
                    </div>

                    {stremioAddons.length === 0 ? (
                      <p className="text-[10px] text-zinc-400">
                        {addonsRefreshing
                          ? 'Loading account addons…'
                          : 'No synced addons found. Click Refresh or add a custom addon below.'}
                      </p>
                    ) : (
                      <div className="max-h-40 space-y-1 overflow-y-auto pr-0.5">
                        {stremioAddons.map((addon) => (
                          <div
                            key={addon.id}
                            className="flex items-center justify-between gap-2 rounded-md border border-white/8 bg-zinc-950/55 px-2 py-1"
                          >
                            <div className="min-w-0 flex-1">
                              <div className="flex items-center gap-1">
                                <span className="truncate text-[10px] font-semibold text-zinc-100">
                                  {addon.name}
                                </span>
                                <span
                                  className={`shrink-0 rounded px-1 py-0.5 text-[8px] font-semibold uppercase ${
                                    addon.source === 'account'
                                      ? 'bg-cyan-500/20 text-cyan-200'
                                      : 'bg-violet-500/20 text-violet-200'
                                  }`}
                                >
                                  {addon.source === 'account' ? 'Account' : 'Custom'}
                                </span>
                                {addon.supportsSeriesStreams ? (
                                  <span className="shrink-0 rounded bg-emerald-500/20 px-1 py-0.5 text-[8px] font-semibold text-emerald-300">
                                    Streams
                                  </span>
                                ) : (
                                  <span className="shrink-0 rounded bg-white/8 px-1 py-0.5 text-[8px] text-zinc-400">
                                    Meta
                                  </span>
                                )}
                              </div>
                              {addon.description && (
                                <p className="truncate text-[9px] text-zinc-400">
                                  {addon.description}
                                </p>
                              )}
                            </div>
                            <button
                              type="button"
                              role="switch"
                              aria-label={`Toggle ${addon.name}`}
                              aria-checked={addon.enabled}
                              disabled={togglingAddonId === addon.id}
                              onClick={() => handleToggleAddon(addon)}
                              className={`relative h-4 w-7 shrink-0 rounded-full transition-colors disabled:opacity-50 ${
                                addon.enabled ? 'bg-cyan-500' : 'bg-zinc-700'
                              }`}
                            >
                              <span
                                className={`absolute top-0.5 left-0.5 h-3 w-3 rounded-full bg-white transition-transform ${
                                  addon.enabled ? 'translate-x-3' : ''
                                }`}
                              />
                            </button>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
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

              {/* Stremio Desktop Right-Click Integration */}
              <div className="space-y-1.5 border-t border-white/10 pt-2">
                <div className="flex items-center justify-between gap-2">
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-1.5">
                      <span className="text-[10px] font-medium text-zinc-200">
                        &ldquo;Play in FloatPlay&rdquo; in Stremio Desktop
                      </span>
                      <span
                        className={`shrink-0 rounded px-1.5 py-0.5 text-[8px] font-semibold uppercase ${
                          stremioDesktopIntegration?.installed
                            ? 'bg-emerald-500/20 text-emerald-300'
                            : stremioDesktopIntegration?.m3uAssociated
                              ? 'bg-cyan-500/20 text-cyan-200'
                              : 'bg-white/10 text-zinc-400'
                        }`}
                      >
                        {stremioDesktopIntegration?.installed
                          ? 'Installed'
                          : stremioDesktopIntegration?.m3uAssociated
                            ? 'M3U Ready'
                            : 'Not Installed'}
                      </span>
                    </div>
                    <p className="mt-0.5 text-[9px] leading-snug text-zinc-400">
                      {stremioDesktopIntegration?.message ??
                        "Adds 'Play in FloatPlay' to Stremio's active player menu (··· / player right-click or press R; creates server.js.floatplay.bak)."}
                    </p>
                    <p className="mt-0.5 text-[9px] leading-snug text-zinc-500">
                      In Stremio v5, start playback and click &ldquo;&middot;&middot;&middot;&rdquo;, right-click the player, or press R (stream-card right-click only copies or downloads).
                    </p>
                    {stremioDesktopIntegration?.needsStremioRestart &&
                      desktopIntegrationActive && (
                        <p className="mt-0.5 text-[9px] text-amber-300">
                          Restart Stremio Desktop to apply menu changes.
                        </p>
                      )}
                  </div>
                  <button
                    type="button"
                    disabled={desktopIntegrationLoading}
                    onClick={() => {
                      setDesktopIntegrationError(null);
                      setDesktopIntegrationLoading(true);
                      const action = desktopIntegrationActive
                        ? bridge.uninstallStremioDesktopIntegration()
                        : bridge.installStremioDesktopIntegration();
                      void action
                        .catch((err) => {
                          setDesktopIntegrationError(
                            err instanceof Error ? err.message : String(err),
                          );
                        })
                        .finally(() => setDesktopIntegrationLoading(false));
                    }}
                    className={`shrink-0 rounded-lg border px-2.5 py-1 text-[10px] font-semibold disabled:opacity-50 ${
                      desktopIntegrationActive
                        ? 'border-rose-400/35 bg-rose-500/15 text-rose-200 hover:bg-rose-500/25'
                        : 'border-cyan-400/40 bg-cyan-500/20 text-cyan-200 hover:bg-cyan-500/30'
                    }`}
                  >
                    {desktopIntegrationLoading
                      ? 'Working…'
                      : desktopIntegrationActive
                        ? 'Remove'
                        : 'Install'}
                  </button>
                </div>
                {stremioDesktopIntegration?.m3uAssociated &&
                  snapshot.platformCapabilities.os === 'windows' && (
                    <div className="flex items-center justify-between gap-2 rounded-lg border border-white/10 bg-white/[0.03] px-2 py-1">
                      <span className="text-[9px] text-zinc-400">
                        If another app opens .m3u, set FloatPlay as default in Windows.
                      </span>
                      <button
                        type="button"
                        onClick={() => void bridge.openWindowsDefaultApps()}
                        className="shrink-0 rounded-md border border-white/15 bg-white/10 px-2 py-0.5 text-[9px] font-medium text-zinc-200 hover:bg-white/15"
                      >
                        Default Apps
                      </button>
                    </div>
                  )}
                {desktopIntegrationError && (
                  <div className="rounded-lg border border-rose-500/30 bg-rose-500/10 px-2 py-1 text-[10px] text-rose-200">
                    {desktopIntegrationError}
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
          </div>
        )}

        {/* TAB 5: OVERLAY & PRIVACY */}
        {activeTab === 'overlay' && (
          <div className="space-y-3">
            {/* Startup & Resume */}
            <section className="rounded-xl border border-white/10 bg-white/[0.03] p-2.5">
              <div className="flex items-center justify-between gap-2">
                <div className="min-w-0">
                  <div className="text-[11px] font-medium text-zinc-200">
                    Auto-restore last video paused
                  </div>
                  <div className="text-[10px] text-zinc-400">
                    On startup, reopen your last unfinished video paused when no new link is passed.
                  </div>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-label="Auto-restore last video paused"
                  aria-checked={autoRestoreLastMedia}
                  onClick={() =>
                    void bridge.setAutoRestoreLastMedia(!autoRestoreLastMedia)
                  }
                  className={`shrink-0 rounded-full px-2.5 py-0.5 text-[10px] font-semibold ${
                    autoRestoreLastMedia
                      ? 'border border-cyan-400/40 bg-cyan-400/20 text-cyan-200'
                      : 'border border-white/10 bg-white/5 text-zinc-400'
                  }`}
                >
                  {autoRestoreLastMedia ? 'On' : 'Off'}
                </button>
              </div>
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
            {!stremioAuth.connected ? (
              <div className="space-y-2 rounded-xl border border-white/10 bg-white/[0.03] p-4 text-center text-[11px] text-zinc-300">
                <p>
                  Sign in to your Stremio account in the Sync tab to view series episodes and addon players.
                </p>
                <button
                  type="button"
                  onClick={() => {
                    setActiveTab('sync');
                    bridge.setInspectorTab('sync');
                  }}
                  className="rounded-lg border border-cyan-400/40 bg-cyan-500/20 px-3 py-1 text-[10px] font-semibold text-cyan-100 hover:bg-cyan-500/30"
                >
                  Open Sync Tab
                </button>
              </div>
            ) : !stremioContext ? (
              <div className="space-y-2 rounded-xl border border-white/10 bg-white/[0.03] p-4 text-center text-[11px] text-zinc-300">
                <div className="font-semibold text-zinc-100">
                  {state.loading
                    ? 'Loading series episodes…'
                    : 'No active series episode resolved'}
                </div>
                <p className="text-[10px] leading-snug text-zinc-400">
                  {state.loading
                    ? 'Resolving Stremio series metadata, seasons, and episode streams.'
                    : state.idle
                      ? 'Play a series episode from Stremio (or open a series stream) to browse seasons and episode players.'
                      : 'Series metadata has not resolved for the current playback yet. Play a series episode from Stremio or check Sync & Addons.'}
                </p>
                <button
                  type="button"
                  onClick={() => {
                    setActiveTab('sync');
                    bridge.setInspectorTab('sync');
                  }}
                  className="rounded-lg border border-white/15 bg-white/10 px-3 py-1 text-[10px] font-medium text-zinc-200 hover:bg-white/15"
                >
                  Open Sync &amp; Addons
                </button>
              </div>
            ) : (
              <>
                {/* Top Header: Series Title + Active Ep + Next Episode Button */}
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
                      disabled={switchingEpisodeId !== null || switchingStreamKey !== null}
                      onClick={() => {
                        setSwitchingEpisodeId(nextStremioEpisode.id);
                        setStreamsError(null);
                        void bridge
                          .playNextStremioEpisode()
                          .then((res) => {
                            if (!res.switched && !res.fallback && res.message) {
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

                {/* Active Player Path Pill */}
                {stremioContext.activePlayer && (
                  <div className="flex items-center justify-between gap-2 rounded-lg border border-cyan-400/30 bg-cyan-500/10 px-2.5 py-1.5 text-[10px]">
                    <div className="min-w-0 flex-1 truncate">
                      <span className="font-semibold text-cyan-300">Active Player: </span>
                      <span className="text-zinc-100">
                        {stremioContext.activePlayer.addonName}
                        {' · '}
                        {stremioContext.activePlayer.streamName ??
                          stremioContext.activePlayer.resolution ??
                          stremioContext.activePlayer.playerSignature ??
                          'Default'}
                      </span>
                    </div>
                    <button
                      type="button"
                      title="Clear locked addon player"
                      aria-label="Clear active player"
                      onClick={() => void bridge.clearStremioActivePlayer()}
                      className="shrink-0 rounded p-0.5 text-cyan-200 hover:bg-white/10 hover:text-white"
                    >
                      <X className="h-3 w-3" />
                    </button>
                  </div>
                )}

                {/* Collapsible User Addons Filter Strip */}
                <div className="rounded-xl border border-white/10 bg-white/[0.03]">
                  <div className="flex items-center justify-between gap-2 px-2.5 py-1.5">
                    <button
                      type="button"
                      aria-expanded={addonsStripOpen}
                      onClick={() => setAddonsStripOpen((prev) => !prev)}
                      className="flex min-w-0 flex-1 items-center gap-1.5 text-left text-[10px] font-semibold text-zinc-200 hover:text-white"
                    >
                      <Layers className="h-3 w-3 shrink-0 text-cyan-300" />
                      <span>
                        Addons ({enabledStreamAddonsCount}/{streamCapableAddons.length})
                      </span>
                      {addonsStripOpen ? (
                        <ChevronUp className="h-3 w-3 text-zinc-400" />
                      ) : (
                        <ChevronDown className="h-3 w-3 text-zinc-400" />
                      )}
                    </button>
                    <button
                      type="button"
                      title="Refresh Stremio addons"
                      aria-label="Refresh Stremio addons"
                      disabled={addonsRefreshing}
                      onClick={handleRefreshAddons}
                      className="rounded p-1 text-zinc-400 hover:bg-white/10 hover:text-white disabled:opacity-50"
                    >
                      <RefreshCw
                        className={`h-3 w-3 ${addonsRefreshing ? 'animate-spin' : ''}`}
                      />
                    </button>
                  </div>

                  {addonsStripOpen && (
                    <div className="border-t border-white/10 px-2.5 py-2">
                      {streamCapableAddons.length === 0 ? (
                        <p className="text-[10px] text-zinc-400">
                          No stream-capable addons found. Add a custom addon in the Sync tab or click Refresh.
                        </p>
                      ) : (
                        <div className="flex flex-wrap gap-1.5">
                          {streamCapableAddons.map((addon) => (
                            <button
                              key={addon.id}
                              type="button"
                              role="switch"
                              aria-checked={addon.enabled}
                              aria-label={`Toggle ${addon.name} addon`}
                              disabled={togglingAddonId === addon.id}
                              onClick={() => handleToggleAddon(addon)}
                              className={`flex items-center gap-1 rounded-full border px-2 py-0.5 text-[10px] font-medium transition-colors disabled:opacity-50 ${
                                addon.enabled
                                  ? 'border-cyan-400/45 bg-cyan-500/20 text-cyan-100 hover:bg-cyan-500/30'
                                  : 'border-white/10 bg-white/5 text-zinc-400 hover:bg-white/10 hover:text-zinc-200'
                              }`}
                            >
                              <span
                                className={`h-1.5 w-1.5 rounded-full ${
                                  addon.enabled ? 'bg-emerald-400' : 'bg-zinc-500'
                                }`}
                              />
                              <span className="max-w-[120px] truncate">{addon.name}</span>
                            </button>
                          ))}
                        </div>
                      )}
                    </div>
                  )}
                </div>

                {/* Player Fallback Suggestion Banner */}
                {activeFallback && (
                  <div className="space-y-2 rounded-xl border border-amber-400/40 bg-amber-500/10 p-2.5">
                    <div className="flex items-start justify-between gap-2">
                      <div className="flex min-w-0 items-start gap-1.5">
                        <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-300" />
                        <div className="min-w-0">
                          <div className="text-[11px] font-semibold text-amber-200">
                            Player Fallback · S
                            {String(activeFallback.season).padStart(2, '0')}E
                            {String(activeFallback.episode).padStart(2, '0')}
                          </div>
                          <p className="mt-0.5 break-words text-[10px] leading-snug text-amber-100/90">
                            {activeFallback.message}
                          </p>
                        </div>
                      </div>
                      <button
                        type="button"
                        aria-label="Dismiss fallback suggestion"
                        onClick={() => void bridge.dismissStremioPlayerFallback()}
                        className="shrink-0 rounded p-0.5 text-amber-200/80 hover:bg-white/10 hover:text-white"
                      >
                        <X className="h-3 w-3" />
                      </button>
                    </div>

                    {activeFallback.sameAddonStreams.length > 0 && (
                      <div className="space-y-1">
                        <div className="text-[10px] font-semibold text-amber-200">
                          Try another player from{' '}
                          {activeFallback.failedAddonName ?? 'same addon'}
                        </div>
                        <div className="space-y-1">
                          {activeFallback.sameAddonStreams.slice(0, 6).map((stream) => {
                            const isDirect = Boolean(stream.url && stream.url.trim());
                            const busy = switchingStreamKey === stream.streamKey;
                            return (
                              <div
                                key={stream.streamKey}
                                className="flex items-center justify-between gap-2 rounded-lg border border-amber-400/25 bg-black/35 px-2 py-1.5"
                              >
                                <div className="min-w-0 flex-1">
                                  <div className="flex items-center gap-1">
                                    <span className="truncate text-[10px] font-semibold text-zinc-100">
                                      {stream.name ?? stream.addonName}
                                    </span>
                                    <span
                                      className={`shrink-0 rounded px-1 py-0.5 text-[8px] font-semibold ${
                                        isDirect
                                          ? 'bg-emerald-500/20 text-emerald-300'
                                          : 'bg-violet-500/20 text-violet-200'
                                      }`}
                                    >
                                      {isDirect ? 'Direct' : 'P2P'}
                                    </span>
                                  </div>
                                  {(stream.title || stream.description) && (
                                    <p className="truncate text-[9px] text-zinc-400">
                                      {stream.title ?? stream.description}
                                    </p>
                                  )}
                                </div>
                                <button
                                  type="button"
                                  disabled={busy}
                                  onClick={() =>
                                    handlePlayAddonStream(
                                      stream,
                                      activeFallback.imdbId,
                                      activeFallback.season,
                                      activeFallback.episode,
                                      activeFallback.episodeTitle,
                                    )
                                  }
                                  className="flex shrink-0 items-center gap-1 rounded-md bg-cyan-500/25 px-2 py-1 text-[10px] font-semibold text-cyan-100 hover:bg-cyan-500/35 disabled:opacity-50"
                                >
                                  <Play className="h-2.5 w-2.5 fill-current" />
                                  {busy ? '…' : 'Play'}
                                </button>
                              </div>
                            );
                          })}
                        </div>
                      </div>
                    )}

                    {activeFallback.otherAddonStreams.length > 0 && (
                      <div className="space-y-1">
                        <div className="text-[10px] font-semibold text-zinc-200">
                          Switch to a different addon
                        </div>
                        <div className="space-y-1">
                          {activeFallback.otherAddonStreams.slice(0, 8).map((stream) => {
                            const isDirect = Boolean(stream.url && stream.url.trim());
                            const busy = switchingStreamKey === stream.streamKey;
                            return (
                              <div
                                key={stream.streamKey}
                                className="flex items-center justify-between gap-2 rounded-lg border border-white/10 bg-black/35 px-2 py-1.5"
                              >
                                <div className="min-w-0 flex-1">
                                  <div className="flex items-center gap-1">
                                    <span className="shrink-0 rounded bg-cyan-500/20 px-1 py-0.5 text-[8px] font-semibold text-cyan-200">
                                      {stream.addonName}
                                    </span>
                                    <span className="truncate text-[10px] font-semibold text-zinc-100">
                                      {stream.name ?? 'Stream'}
                                    </span>
                                    <span
                                      className={`shrink-0 rounded px-1 py-0.5 text-[8px] font-semibold ${
                                        isDirect
                                          ? 'bg-emerald-500/20 text-emerald-300'
                                          : 'bg-violet-500/20 text-violet-200'
                                      }`}
                                    >
                                      {isDirect ? 'Direct' : 'P2P'}
                                    </span>
                                  </div>
                                  {(stream.title || stream.description) && (
                                    <p className="truncate text-[9px] text-zinc-400">
                                      {stream.title ?? stream.description}
                                    </p>
                                  )}
                                </div>
                                <button
                                  type="button"
                                  disabled={busy}
                                  onClick={() =>
                                    handlePlayAddonStream(
                                      stream,
                                      activeFallback.imdbId,
                                      activeFallback.season,
                                      activeFallback.episode,
                                      activeFallback.episodeTitle,
                                    )
                                  }
                                  className="flex shrink-0 items-center gap-1 rounded-md bg-cyan-500/25 px-2 py-1 text-[10px] font-semibold text-cyan-100 hover:bg-cyan-500/35 disabled:opacity-50"
                                >
                                  <Play className="h-2.5 w-2.5 fill-current" />
                                  {busy ? '…' : 'Play'}
                                </button>
                              </div>
                            );
                          })}
                        </div>
                      </div>
                    )}

                    {(activeFallback.hasDisabledAddons ||
                      (activeFallback.sameAddonStreams.length === 0 &&
                        activeFallback.otherAddonStreams.length === 0)) && (
                      <div className="flex items-center gap-1.5 pt-0.5">
                        <button
                          type="button"
                          onClick={() => setAddonsStripOpen(true)}
                          className="rounded-md border border-amber-400/40 bg-amber-500/20 px-2 py-1 text-[10px] font-semibold text-amber-100 hover:bg-amber-500/30"
                        >
                          Manage Addons
                        </button>
                        <button
                          type="button"
                          disabled={switchingEpisodeId !== null}
                          onClick={() => {
                            const targetId = `${activeFallback.imdbId}:${activeFallback.season}:${activeFallback.episode}`;
                            setStreamsError(null);
                            if (
                              stremioContext.activeSeason === activeFallback.season &&
                              stremioContext.activeEpisode === activeFallback.episode
                            ) {
                              const matchingEp = stremioContext.episodes.find(
                                (ep) =>
                                  ep.season === activeFallback.season &&
                                  ep.episode === activeFallback.episode,
                              );
                              const targetEp = matchingEp ?? {
                                id: targetId,
                                season: activeFallback.season,
                                episode: activeFallback.episode,
                              };
                              setExpandedEpisodeId(targetEp.id);
                              loadEpisodeStreams(activeFallback.imdbId, targetEp, true);
                              return;
                            }
                            setSwitchingEpisodeId(targetId);
                            void bridge
                              .playNextStremioEpisode()
                              .then((res) => {
                                if (!res.switched && !res.fallback && res.message) {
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
                          className="rounded-md border border-white/15 bg-white/10 px-2 py-1 text-[10px] font-medium text-zinc-100 hover:bg-white/15 disabled:opacity-50"
                        >
                          Retry
                        </button>
                      </div>
                    )}
                  </div>
                )}

                {/* Season Selector Pills */}
                {(() => {
                  const availableSeasons =
                    stremioContext.seasons.length > 0
                      ? stremioContext.seasons
                      : Array.from(
                          new Set(stremioContext.episodes.map((ep) => ep.season)),
                        ).sort((a, b) => a - b);
                  return availableSeasons.length > 0 ? (
                    <div className="flex flex-wrap gap-1">
                      {availableSeasons.map((seasonNum) => {
                        const active = selectedSeason === seasonNum;
                        return (
                          <button
                            key={seasonNum}
                            type="button"
                            onClick={() => {
                              setSelectedSeason(seasonNum);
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
                  ) : null;
                })()}

                {streamsError && (
                  <div className="rounded-lg border border-rose-500/30 bg-rose-500/10 px-2.5 py-1.5 text-[10px] text-rose-200">
                    {streamsError}
                  </div>
                )}

                {/* Episode List with Inline Per-Episode Player Picker */}
                <div className="space-y-1.5">
                  {(() => {
                    const filteredEpisodes = stremioContext.episodes
                      .filter((ep) => ep.season === selectedSeason)
                      .slice()
                      .sort((a, b) => a.episode - b.episode);
                    if (filteredEpisodes.length === 0) {
                      return (
                        <div className="rounded-xl border border-white/10 bg-white/[0.03] px-3 py-4 text-center text-[11px] text-zinc-400">
                          {stremioContext.episodes.length === 0
                            ? 'No episodes metadata available for this series yet.'
                            : `No episodes found for Season ${selectedSeason}.`}
                        </div>
                      );
                    }
                    return filteredEpisodes.map((ep: StremioEpisodeItem) => {
                      const sPad = String(ep.season).padStart(2, '0');
                      const ePad = String(ep.episode).padStart(2, '0');
                      const epTitle = `${stremioContext.seriesTitle} · S${sPad}E${ePad} — ${ep.title}`;
                      const hasInstant =
                        ep.localFileIndex != null && Boolean(stremioContext.activeInfoHash);
                      const fallbackThumb = stremioContext.imdbId.startsWith('tt')
                        ? `https://episodes.metahub.space/${stremioContext.imdbId}/${ep.season}/${ep.episode}/w780.jpg`
                        : null;
                      const thumbUrl = ep.thumbnail || fallbackThumb;
                      const thumbFailed = Boolean(failedThumbnails[ep.id]);
                      const isExpanded = expandedEpisodeId === ep.id;
                      const streamsEntry = episodeStreamsById[ep.id];

                      const handleToggleExpand = () => {
                        if (isExpanded) {
                          setExpandedEpisodeId(null);
                          return;
                        }
                        setExpandedEpisodeId(ep.id);
                        setStreamsError(null);
                        const existing = episodeStreamsById[ep.id];
                        if (existing?.loading || (existing?.response && !existing.error)) {
                          return;
                        }
                        loadEpisodeStreams(stremioContext.imdbId, ep);
                      };

                      const handleInstantPlay = () => {
                        if (!hasInstant || !stremioContext.activeInfoHash) return;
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
                      };

                      return (
                        <div
                          key={ep.id}
                          className={`rounded-xl border transition-colors ${
                            ep.isCurrent
                              ? 'border-cyan-400/45 bg-cyan-500/12'
                              : isExpanded
                                ? 'border-white/20 bg-white/[0.05]'
                                : 'border-white/10 bg-white/[0.03] hover:border-white/20'
                          }`}
                        >
                          <div className="flex items-center gap-1.5 p-2">
                            <button
                              type="button"
                              aria-expanded={isExpanded}
                              onClick={handleToggleExpand}
                              className="flex min-w-0 flex-1 items-center gap-2 text-left"
                            >
                              {thumbUrl && !thumbFailed ? (
                                <img
                                  src={thumbUrl}
                                  alt={ep.title}
                                  loading="lazy"
                                  onError={(e) => {
                                    const img = e.currentTarget;
                                    const posterFallback = stremioContext.imdbId.startsWith('tt')
                                      ? `https://images.metahub.space/background/medium/${stremioContext.imdbId}/img`
                                      : null;
                                    if (
                                      posterFallback &&
                                      img.dataset.fallbackApplied !== '1' &&
                                      img.src !== posterFallback
                                    ) {
                                      img.dataset.fallbackApplied = '1';
                                      img.src = posterFallback;
                                    } else {
                                      setFailedThumbnails((prev) => ({
                                        ...prev,
                                        [ep.id]: true,
                                      }));
                                    }
                                  }}
                                  className="h-9 w-16 shrink-0 rounded-md object-cover bg-black/40"
                                />
                              ) : (
                                <div className="flex h-9 w-16 shrink-0 items-center justify-center rounded-md border border-white/10 bg-black/40 font-mono text-[10px] font-bold text-zinc-300">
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

                            <div className="flex shrink-0 items-center gap-1">
                              {hasInstant && (
                                <button
                                  type="button"
                                  disabled={switchingEpisodeId === ep.id}
                                  title="Play instant local torrent file"
                                  onClick={handleInstantPlay}
                                  className="flex items-center gap-0.5 rounded-md border border-emerald-400/40 bg-emerald-500/20 px-1.5 py-1 text-[9px] font-semibold text-emerald-200 hover:bg-emerald-500/30 disabled:opacity-50"
                                >
                                  <Play className="h-2.5 w-2.5 fill-current" />
                                  Instant
                                </button>
                              )}
                              <button
                                type="button"
                                aria-label={
                                  isExpanded
                                    ? `Collapse players for E${ePad}`
                                    : `Show players for E${ePad}`
                                }
                                onClick={handleToggleExpand}
                                className="rounded-md p-1 text-zinc-400 hover:bg-white/10 hover:text-zinc-100"
                              >
                                {isExpanded ? (
                                  <ChevronUp className="h-3.5 w-3.5" />
                                ) : (
                                  <ChevronDown className="h-3.5 w-3.5" />
                                )}
                              </button>
                            </div>
                          </div>

                          {/* Inline Per-Episode Stream / Player Picker */}
                          {isExpanded && (
                            <div className="space-y-1.5 border-t border-white/10 bg-black/30 px-2.5 py-2">
                              <div className="flex items-center justify-between gap-2">
                                <span className="text-[10px] font-semibold text-zinc-300">
                                  {streamsEntry?.loading
                                    ? streamsEntry.totalAddons
                                      ? `Querying addons (${streamsEntry.queriedAddons ?? 0}/${streamsEntry.totalAddons})…`
                                      : 'Querying enabled addons…'
                                    : streamsEntry?.response
                                      ? `Players (${streamsEntry.response.streams.length} from ${streamsEntry.response.queriedAddons} addon${streamsEntry.response.queriedAddons === 1 ? '' : 's'})`
                                      : 'Addon Players'}
                                </span>
                                <button
                                  type="button"
                                  title="Refresh episode streams"
                                  aria-label={`Refresh streams for E${ePad}`}
                                  disabled={streamsEntry?.loading}
                                  onClick={() =>
                                    loadEpisodeStreams(stremioContext.imdbId, ep, true)
                                  }
                                  className="flex items-center gap-1 rounded px-1.5 py-0.5 text-[9px] text-zinc-400 hover:bg-white/10 hover:text-white disabled:opacity-50"
                                >
                                  <RefreshCw
                                    className={`h-2.5 w-2.5 ${streamsEntry?.loading ? 'animate-spin' : ''}`}
                                  />
                                  Refresh
                                </button>
                              </div>

                              {streamsEntry?.error && (
                                <div className="rounded-md border border-rose-500/30 bg-rose-500/10 px-2 py-1 text-[10px] text-rose-200">
                                  {streamsEntry.error}
                                </div>
                              )}

                              {streamsEntry?.response &&
                                streamsEntry.response.errors.length > 0 && (
                                  <div className="rounded-md border border-amber-400/25 bg-amber-500/10 px-2 py-1 text-[9px] text-amber-200">
                                    {streamsEntry.response.errors.join(' · ')}
                                  </div>
                                )}

                              {!streamsEntry?.loading &&
                                streamsEntry?.response &&
                                streamsEntry.response.streams.length === 0 && (
                                  <div className="flex items-center justify-between gap-2 rounded-lg border border-white/8 bg-white/[0.02] px-2 py-1.5 text-[10px] text-zinc-400">
                                    <span>No streams found from enabled addons.</span>
                                    {streamCapableAddons.some((a) => !a.enabled) && (
                                      <button
                                        type="button"
                                        onClick={() => setAddonsStripOpen(true)}
                                        className="shrink-0 rounded bg-cyan-500/20 px-1.5 py-0.5 text-[9px] font-semibold text-cyan-200 hover:bg-cyan-500/30"
                                      >
                                        Enable Addons
                                      </button>
                                    )}
                                  </div>
                                )}

                              {streamsEntry?.response &&
                                streamsEntry.response.streams.length > 0 && (
                                  <div className="max-h-48 space-y-1 overflow-y-auto pr-0.5">
                                    {streamsEntry.response.streams.map((stream) => {
                                      const isDirect = Boolean(
                                        stream.url && stream.url.trim(),
                                      );
                                      const busy =
                                        switchingStreamKey === stream.streamKey;
                                      return (
                                        <div
                                          key={stream.streamKey}
                                          className="flex items-center justify-between gap-2 rounded-lg border border-white/10 bg-zinc-950/65 px-2 py-1.5"
                                        >
                                          <div className="min-w-0 flex-1">
                                            <div className="flex items-center gap-1">
                                              <span className="shrink-0 rounded bg-cyan-500/20 px-1 py-0.5 text-[8px] font-semibold text-cyan-200">
                                                {stream.addonName}
                                              </span>
                                              <span className="truncate text-[10px] font-semibold text-zinc-100">
                                                {stream.name ?? 'Stream'}
                                              </span>
                                              <span
                                                className={`shrink-0 rounded px-1 py-0.5 text-[8px] font-semibold ${
                                                  isDirect
                                                    ? 'bg-emerald-500/20 text-emerald-300'
                                                    : 'bg-violet-500/20 text-violet-200'
                                                }`}
                                              >
                                                {isDirect ? 'Direct' : 'P2P'}
                                              </span>
                                            </div>
                                            {(stream.title || stream.description) && (
                                              <p className="mt-0.5 line-clamp-2 whitespace-pre-line text-[9px] leading-tight text-zinc-400">
                                                {stream.title ?? stream.description}
                                              </p>
                                            )}
                                          </div>
                                          <button
                                            type="button"
                                            disabled={busy}
                                            onClick={() =>
                                              handlePlayAddonStream(
                                                stream,
                                                stremioContext.imdbId,
                                                ep.season,
                                                ep.episode,
                                                ep.title,
                                              )
                                            }
                                            className="flex shrink-0 items-center gap-1 rounded-md border border-cyan-400/40 bg-cyan-500/20 px-2 py-1 text-[10px] font-semibold text-cyan-100 hover:bg-cyan-500/30 disabled:opacity-50"
                                          >
                                            <Play className="h-2.5 w-2.5 fill-current" />
                                            {busy ? '…' : 'Play'}
                                          </button>
                                        </div>
                                      );
                                    })}
                                  </div>
                                )}
                            </div>
                          )}
                        </div>
                      );
                    });
                  })()}
                </div>
              </>
            )}
          </div>
        )}
      </div>
    </aside>
  );
}
