import { Suspense, lazy, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ChevronDown,
  Film,
  Gamepad2,
  Layers,
  Link2,
  ListVideo,
  Loader2,
  Maximize2,
  Minimize2,
  Pause,
  Pin,
  PinOff,
  Play,
  RotateCcw,
  ShieldAlert,
  SkipForward,
  Sliders,
  SunMedium,
  Volume2,
  VolumeX,
  X,
  Zap,
} from 'lucide-react';
import {
  DEFAULT_COLOR_SETTINGS,
  OPACITY_MAX,
  OPACITY_MIN,
  VOLUME_MAX,
  VOLUME_MIN,
  type SkipSegment,
} from '@floatplay/protocol';
import { DropZoneOverlay } from '../components/DropZoneOverlay.tsx';
import { EdgeGestureZone } from '../components/EdgeGestureZone.tsx';
import { TimelineScrubber } from '../components/TimelineScrubber.tsx';
import { VolumeSlider } from '../components/VolumeSlider.tsx';
import { WatchTogetherPill } from '../components/WatchTogetherPill.tsx';
import {
  classifyDroppedFiles,
  deriveDropMediaTitle,
  extractFileName,
  localPathToFileUrl,
  resolveDropZone,
  type DragDropTargetZone,
} from '../lib/dragDrop.ts';
import {
  matchesKeyCombo,
  shouldHandlePlayPauseInGlobalKeydown,
} from '../lib/keybinds.ts';

const CommandPalette = lazy(() =>
  import('../components/CommandPalette.tsx').then((m) => ({
    default: m.CommandPalette,
  })),
);
import { buildDefaultCommandList } from '../lib/commands.ts';
import type { WheelGestureAction } from '../lib/gestures.ts';
import { IDLE_HIDE_TIMEOUT_MS, shouldKeepHudVisible } from '../lib/hudState.ts';
import { stepDelayMs, type InspectorTabId } from '../lib/inspector.ts';
import {
  findNextStremioEpisode,
  isTauriRuntime,
  type DesktopBridgeSnapshot,
  type FloatPlayDesktopBridge,
  type ResumeEntryDto,
} from '../lib/ipc.ts';
import {
  countUpcomingQueueItems,
  deriveFallbackQueueThumbnailUrl,
  findNextUnplayedQueueItem,
  formatQueueItemTitle,
} from '../lib/queueProfiles.ts';
import {
  formatEpisodeTag,
  formatResumeProgress,
  formatResumeTitle,
  isResumeWatched,
  partitionRecentResumes,
} from '../lib/resume.ts';
import {
  NEXT_EPISODE_COUNTDOWN_SEC,
  evaluateOverlayPrompts,
  formatTimestamp,
  getSkipCategoryVisual,
} from '../lib/timeline.ts';

export interface PlayerOverlayProps {
  bridge: FloatPlayDesktopBridge;
  snapshot: DesktopBridgeSnapshot;
  onOpenInspectorTab?: (tab: InspectorTabId) => void;
}

interface ContextMenuState {
  x: number;
  y: number;
}

export function PlayerOverlay({
  bridge,
  snapshot,
  onOpenInspectorTab,
}: PlayerOverlayProps) {
  const {
    state,
    games,
    alwaysOnTop,
    inspectorOpen,
    authPrompt,
    undoSkipToast,
    stremioAuth,
    stremioContext,
    stremioPlayerFallback,
    skipPrefs,
    recentResumes,
    queueState,
    contextProfilesState,
    watchTogether,
    keybinds,
    platformCapabilities,
  } = snapshot;
  const primaryMod = platformCapabilities.primaryModifierLabel;
  const mods = state.modifiers;
  const inTauri = isTauriRuntime();
  const stremioSeriesReady = Boolean(stremioAuth.connected && stremioContext);
  const isStremioMovie = Boolean(
    stremioSeriesReady && stremioContext?.mediaType === 'movie',
  );
  const isStremioSeries = Boolean(
    stremioSeriesReady &&
      stremioContext &&
      stremioContext.mediaType !== 'movie' &&
      stremioContext.episodes.length > 0,
  );
  const activePlayerFallback = stremioAuth.connected ? stremioPlayerFallback : null;
  const nextQueueItem = useMemo(
    () => findNextUnplayedQueueItem(queueState.items, queueState.activeItemId),
    [queueState.items, queueState.activeItemId],
  );
  const unplayedQueueCount = useMemo(
    () => countUpcomingQueueItems(queueState.items, queueState.activeItemId),
    [queueState.items, queueState.activeItemId],
  );
  const watchTogetherConnected = watchTogether.status !== 'disconnected';
  const isRemoteStream = Boolean(
    state.media?.url && !state.media.url.trim().toLowerCase().startsWith('file://'),
  );

  const [paletteOpen, setPaletteOpen] = useState(false);
  const [paletteMounted, setPaletteMounted] = useState(false);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);
  const [opacityPopoverOpen, setOpacityPopoverOpen] = useState(false);
  const [hoveringControls, setHoveringControls] = useState(false);
  const [hoveringPrompts, setHoveringPrompts] = useState(false);
  const [pointerActive, setPointerActive] = useState(true);
  const [openUrlDraft, setOpenUrlDraft] = useState('');
  const [nextQueueLoading, setNextQueueLoading] = useState(false);
  const [nextQueueError, setNextQueueError] = useState<string | null>(null);
  const [dismissedNextQueueKey, setDismissedNextQueueKey] = useState<string | null>(null);
  const [nextQueueCountdownSec, setNextQueueCountdownSec] = useState<number | null>(null);
  const [failedNextQueueThumbKey, setFailedNextQueueThumbKey] = useState<string | null>(null);
  const [nextEpisodeLoading, setNextEpisodeLoading] = useState(false);
  const [nextEpisodeError, setNextEpisodeError] = useState<string | null>(null);
  const [dismissedError, setDismissedError] = useState<string | null>(null);
  const [dismissedSkipIds, setDismissedSkipIds] = useState<string[]>([]);
  const [dismissedNextEpisodeKey, setDismissedNextEpisodeKey] = useState<string | null>(null);
  const [nextEpisodeCountdownSec, setNextEpisodeCountdownSec] = useState<number | null>(null);
  const [failedNextThumbKey, setFailedNextThumbKey] = useState<string | null>(null);
  const [olderResumesOpen, setOlderResumesOpen] = useState(false);
  const [dropOverlay, setDropOverlay] = useState<{
    visible: boolean;
    subtitleCount: number;
    mediaCount: number;
    activeZone: DragDropTargetZone;
  }>({ visible: false, subtitleCount: 0, mediaCount: 0, activeZone: 'play' });
  const [noticeToast, setNoticeToast] = useState<string | null>(null);
  const noticeTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const opacityPopoverRef = useRef<HTMLDivElement | null>(null);
  const dragFilesRef = useRef<{ subtitles: string[]; media: string[] }>({
    subtitles: [],
    media: [],
  });
  const dropZoneRef = useRef<DragDropTargetZone>('play');
  const stateIdleRef = useRef(state.idle);
  stateIdleRef.current = state.idle;
  const activeQueueItemIdRef = useRef<string | null | undefined>(queueState.activeItemId);
  activeQueueItemIdRef.current = queueState.activeItemId;
  const autoTriggeredQueueKeyRef = useRef<string | null>(null);
  const autoTriggeredEpisodeKeyRef = useRef<string | null>(null);
  const idleTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const lastNonFullscreenModeRef = useRef<'overlay' | 'standard'>(
    state.windowMode === 'standard' ? 'standard' : 'overlay',
  );

  const showNoticeToast = useCallback((message: string) => {
    setNoticeToast(message);
    if (noticeTimerRef.current) {
      clearTimeout(noticeTimerRef.current);
    }
    noticeTimerRef.current = setTimeout(() => {
      setNoticeToast(null);
      noticeTimerRef.current = null;
    }, 3500);
  }, []);

  const lastWtToastIdRef = useRef<string | null>(null);
  useEffect(() => {
    const toast = watchTogether.lastToast;
    if (!toast || toast.id === lastWtToastIdRef.current) {
      return;
    }
    lastWtToastIdRef.current = toast.id;
    if (toast.message.trim()) {
      showNoticeToast(toast.message);
    }
  }, [watchTogether.lastToast, showNoticeToast]);

  useEffect(() => {
    return () => {
      if (noticeTimerRef.current) {
        clearTimeout(noticeTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    if (state.windowMode === 'overlay' || state.windowMode === 'standard') {
      lastNonFullscreenModeRef.current = state.windowMode;
    }
  }, [state.windowMode]);

  const mediaUrl = state.media?.url ?? null;
  useEffect(() => {
    setDismissedSkipIds([]);
  }, [mediaUrl]);

  useEffect(() => {
    setDismissedError(null);
  }, [state.error]);

  const queuePromptKey = `${mediaUrl ?? ''}|${nextQueueItem?.id ?? ''}`;
  useEffect(() => {
    setDismissedNextQueueKey(null);
    setNextQueueCountdownSec(null);
    setNextQueueError(null);
    setFailedNextQueueThumbKey(null);
    autoTriggeredQueueKeyRef.current = null;
  }, [queuePromptKey]);

  const episodeKey = `${mediaUrl ?? ''}|${stremioContext?.imdbId ?? ''}|${stremioContext?.activeSeason ?? ''}|${stremioContext?.activeEpisode ?? ''}`;
  useEffect(() => {
    setDismissedNextEpisodeKey(null);
    setNextEpisodeCountdownSec(null);
    setFailedNextThumbKey(null);
    autoTriggeredEpisodeKeyRef.current = null;
  }, [episodeKey]);

  useEffect(() => {
    if (!opacityPopoverOpen) return;
    const onOutside = (event: PointerEvent) => {
      if (
        opacityPopoverRef.current &&
        event.target instanceof Node &&
        !opacityPopoverRef.current.contains(event.target)
      ) {
        setOpacityPopoverOpen(false);
      }
    };
    window.addEventListener('pointerdown', onOutside);
    return () => window.removeEventListener('pointerdown', onOutside);
  }, [opacityPopoverOpen]);

  const isFullscreen = state.windowMode === 'fullscreen';

  const dismissedSkipSet = useMemo(() => new Set(dismissedSkipIds), [dismissedSkipIds]);
  const nextStremioEpisode = useMemo(
    () => (isStremioSeries ? findNextStremioEpisode(stremioContext) : null),
    [isStremioSeries, stremioContext],
  );
  const promptDecision = useMemo(
    () =>
      evaluateOverlayPrompts({
        timePosSec: state.timePosSec,
        durationSec: state.durationSec,
        segments: state.skipSegments,
        skippedSegmentIds: dismissedSkipSet,
        activeUndoToast: undoSkipToast !== null,
        nextQueueAvailable: Boolean(nextQueueItem),
        dismissedNextQueue: dismissedNextQueueKey === queuePromptKey,
        nextEpisodeAvailable: Boolean(isStremioSeries && nextStremioEpisode),
        nextEpisodePromptEnabled: skipPrefs.nextEpisodePromptEnabled,
        dismissedNextEpisode: dismissedNextEpisodeKey === episodeKey,
        eofReached: state.eofReached,
        isIdle: state.idle,
        isLoading: Boolean(state.loading),
        isLive: state.isLive,
        hasPlayerFallback: activePlayerFallback !== null,
      }),
    [
      state.timePosSec,
      state.durationSec,
      state.skipSegments,
      dismissedSkipSet,
      undoSkipToast,
      nextQueueItem,
      dismissedNextQueueKey,
      queuePromptKey,
      isStremioSeries,
      nextStremioEpisode,
      skipPrefs.nextEpisodePromptEnabled,
      dismissedNextEpisodeKey,
      episodeKey,
      state.eofReached,
      state.idle,
      state.loading,
      state.isLive,
      activePlayerFallback,
    ],
  );
  const {
    manualSkipSegment,
    manualSkipLabel,
    showNextQueueCard,
    showNextEpisodeCard,
  } = promptDecision;
  const showManualSkipPill = manualSkipSegment !== null && manualSkipLabel !== null;
  const showNextQueuePrompt = Boolean(showNextQueueCard && nextQueueItem);
  const showNextEpisodePrompt = Boolean(showNextEpisodeCard && nextStremioEpisode);
  const autoPlayNextQueueEnabled =
    queueState.autoAdvance && !watchTogetherConnected;
  const autoPlayNextEnabled =
    skipPrefs.autoPlayNextEpisode &&
    !(queueState.autoAdvance && unplayedQueueCount > 0) &&
    !watchTogetherConnected;
  const countdownPaused = state.paused && !state.eofReached;

  useEffect(() => {
    if (!showManualSkipPill && !showNextQueuePrompt && !showNextEpisodePrompt) {
      setHoveringPrompts(false);
    }
  }, [showManualSkipPill, showNextQueuePrompt, showNextEpisodePrompt]);

  const handleDismissNextQueue = useCallback(() => {
    setDismissedNextQueueKey(queuePromptKey);
    setNextQueueCountdownSec(null);
    autoTriggeredQueueKeyRef.current = queuePromptKey;
  }, [queuePromptKey]);

  const handleNextQueueItem = useCallback(async () => {
    if (
      !nextQueueItem ||
      nextQueueLoading ||
      activeQueueItemIdRef.current === nextQueueItem.id
    ) {
      return;
    }
    setNextQueueError(null);
    setNextQueueLoading(true);
    try {
      await bridge.playQueueItem(nextQueueItem.id);
    } catch (err) {
      setNextQueueError(err instanceof Error ? err.message : String(err));
    } finally {
      setNextQueueLoading(false);
    }
  }, [bridge, nextQueueItem, nextQueueLoading]);

  useEffect(() => {
    if (!showNextQueuePrompt || !autoPlayNextQueueEnabled) {
      setNextQueueCountdownSec(null);
      return;
    }
    setNextQueueCountdownSec((prev) => prev ?? NEXT_EPISODE_COUNTDOWN_SEC);
  }, [showNextQueuePrompt, autoPlayNextQueueEnabled, queuePromptKey]);

  useEffect(() => {
    if (
      !showNextQueuePrompt ||
      !autoPlayNextQueueEnabled ||
      countdownPaused ||
      nextQueueLoading ||
      nextQueueError !== null
    ) {
      return;
    }
    const timer = setInterval(() => {
      setNextQueueCountdownSec((prev) => {
        if (prev === null) return null;
        return prev > 0 ? prev - 1 : 0;
      });
    }, 1000);
    return () => clearInterval(timer);
  }, [
    showNextQueuePrompt,
    autoPlayNextQueueEnabled,
    countdownPaused,
    nextQueueLoading,
    nextQueueError,
  ]);

  useEffect(() => {
    if (
      !showNextQueuePrompt ||
      !autoPlayNextQueueEnabled ||
      countdownPaused ||
      nextQueueCountdownSec !== 0 ||
      nextQueueLoading ||
      nextQueueError !== null ||
      autoTriggeredQueueKeyRef.current === queuePromptKey
    ) {
      return;
    }
    if (nextQueueItem && activeQueueItemIdRef.current === nextQueueItem.id) {
      return;
    }
    autoTriggeredQueueKeyRef.current = queuePromptKey;
    void handleNextQueueItem();
  }, [
    showNextQueuePrompt,
    autoPlayNextQueueEnabled,
    countdownPaused,
    nextQueueCountdownSec,
    nextQueueLoading,
    nextQueueError,
    queuePromptKey,
    nextQueueItem,
    handleNextQueueItem,
  ]);

  const nextEpisodeThumbUrl = useMemo(() => {
    if (!nextStremioEpisode) return null;
    if (nextStremioEpisode.thumbnail) return nextStremioEpisode.thumbnail;
    if (stremioContext?.imdbId.startsWith('tt')) {
      return `https://episodes.metahub.space/${stremioContext.imdbId}/${nextStremioEpisode.season}/${nextStremioEpisode.episode}/w780.jpg`;
    }
    return null;
  }, [nextStremioEpisode, stremioContext?.imdbId]);

  const handleTriggerSkipSegment = useCallback(
    (segment: SkipSegment) => {
      setDismissedSkipIds((prev) =>
        prev.includes(segment.id) ? prev : [...prev, segment.id],
      );
      void bridge.triggerSkipSegment(segment);
    },
    [bridge],
  );

  const handleDismissNextEpisode = useCallback(() => {
    setDismissedNextEpisodeKey(episodeKey);
    setNextEpisodeCountdownSec(null);
    autoTriggeredEpisodeKeyRef.current = episodeKey;
  }, [episodeKey]);

  const handleNextEpisode = useCallback(async () => {
    if (!isStremioSeries || !nextStremioEpisode || nextEpisodeLoading) return;
    setNextEpisodeError(null);
    setNextEpisodeLoading(true);
    try {
      const res = await bridge.playNextStremioEpisode();
      if (!res.switched) {
        if (res.fallback) {
          setNextEpisodeError(null);
        } else if (res.message) {
          setNextEpisodeError(res.message);
        }
      }
    } catch (err) {
      setNextEpisodeError(err instanceof Error ? err.message : String(err));
    } finally {
      setNextEpisodeLoading(false);
    }
  }, [bridge, isStremioSeries, nextEpisodeLoading, nextStremioEpisode]);

  useEffect(() => {
    setNextEpisodeError(null);
  }, [
    stremioAuth.connected,
    stremioContext?.activeSeason,
    stremioContext?.activeEpisode,
    activePlayerFallback,
  ]);

  useEffect(() => {
    if (!showNextEpisodePrompt || !autoPlayNextEnabled) {
      setNextEpisodeCountdownSec(null);
      return;
    }
    setNextEpisodeCountdownSec((prev) => prev ?? NEXT_EPISODE_COUNTDOWN_SEC);
  }, [showNextEpisodePrompt, autoPlayNextEnabled, episodeKey]);

  useEffect(() => {
    if (
      !showNextEpisodePrompt ||
      !autoPlayNextEnabled ||
      countdownPaused ||
      nextEpisodeLoading ||
      nextEpisodeError !== null
    ) {
      return;
    }
    const timer = setInterval(() => {
      setNextEpisodeCountdownSec((prev) => {
        if (prev === null) return null;
        return prev > 0 ? prev - 1 : 0;
      });
    }, 1000);
    return () => clearInterval(timer);
  }, [
    showNextEpisodePrompt,
    autoPlayNextEnabled,
    countdownPaused,
    nextEpisodeLoading,
    nextEpisodeError,
  ]);

  useEffect(() => {
    if (
      !showNextEpisodePrompt ||
      !autoPlayNextEnabled ||
      countdownPaused ||
      nextEpisodeCountdownSec !== 0 ||
      nextEpisodeLoading ||
      nextEpisodeError !== null ||
      autoTriggeredEpisodeKeyRef.current === episodeKey
    ) {
      return;
    }
    autoTriggeredEpisodeKeyRef.current = episodeKey;
    void handleNextEpisode();
  }, [
    showNextEpisodePrompt,
    autoPlayNextEnabled,
    countdownPaused,
    nextEpisodeCountdownSec,
    nextEpisodeLoading,
    nextEpisodeError,
    episodeKey,
    handleNextEpisode,
  ]);

  const openCommandPalette = useCallback(
    (open: boolean) => {
      if (open) {
        setPaletteMounted(true);
        void bridge.ensureGameProcessesLoaded();
      }
      setPaletteOpen(open);
    },
    [bridge],
  );

  const registerActivity = useCallback(() => {
    setPointerActive(true);
    if (idleTimerRef.current) {
      clearTimeout(idleTimerRef.current);
    }
    idleTimerRef.current = setTimeout(() => {
      setPointerActive(false);
    }, IDLE_HIDE_TIMEOUT_MS);
  }, []);

  useEffect(() => {
    return bridge.onOpenCommandPalette(() => {
      registerActivity();
      setContextMenu(null);
      openCommandPalette(true);
    });
  }, [bridge, openCommandPalette, registerActivity]);

  useEffect(() => {
    registerActivity();
    return () => {
      if (idleTimerRef.current) {
        clearTimeout(idleTimerRef.current);
      }
    };
  }, [registerActivity]);

  // Tauri v2 native drag-and-drop listener for local subtitles (.srt/.ass/.ssa/.vtt) & videos (play/queue).
  useEffect(() => {
    if (!inTauri) return;
    let cancelled = false;
    let unlisten: (() => void) | null = null;

    const handleDropPaths = async (paths: readonly string[], zone: DragDropTargetZone) => {
      const classified = classifyDroppedFiles(paths);
      if (classified.subtitles.length === 0 && classified.media.length === 0) {
        if (classified.unknown.length > 0) {
          showNoticeToast('Unsupported file type dropped');
        }
        return;
      }

      if (classified.media.length > 0) {
        const shouldQueueAll = !stateIdleRef.current && zone === 'queue';
        if (shouldQueueAll) {
          let queued = 0;
          let lastError: string | null = null;
          for (const filePath of classified.media) {
            try {
              await bridge.addToQueue(
                {
                  url: localPathToFileUrl(filePath),
                  title: deriveDropMediaTitle(filePath),
                  sourceOrigin: 'local-drop',
                },
                { resolveWithYtdlp: false },
              );
              queued += 1;
            } catch (err) {
              lastError = err instanceof Error ? err.message : String(err);
            }
          }
          if (queued > 0) {
            showNoticeToast(
              lastError
                ? `Queued ${queued}/${classified.media.length} video${queued === 1 ? '' : 's'}: ${lastError}`
                : `Queued ${queued} video${queued === 1 ? '' : 's'}`,
            );
          } else if (lastError) {
            showNoticeToast(`Queue error: ${lastError}`);
          }
        } else {
          const [first, ...rest] = classified.media;
          let openedFirst = false;
          let lastError: string | null = null;
          if (first) {
            try {
              await bridge.openMedia(
                {
                  url: localPathToFileUrl(first),
                  title: deriveDropMediaTitle(first),
                  sourceOrigin: 'local-drop',
                },
                false,
              );
              openedFirst = true;
            } catch (err) {
              lastError = err instanceof Error ? err.message : String(err);
            }
          }
          let queued = 0;
          for (const filePath of rest) {
            try {
              await bridge.addToQueue(
                {
                  url: localPathToFileUrl(filePath),
                  title: deriveDropMediaTitle(filePath),
                  sourceOrigin: 'local-drop',
                },
                { resolveWithYtdlp: false },
              );
              queued += 1;
            } catch (err) {
              lastError = err instanceof Error ? err.message : String(err);
            }
          }
          if (openedFirst && queued > 0) {
            showNoticeToast(`Playing ${extractFileName(first!)} · queued ${queued} more`);
          } else if (openedFirst && !lastError) {
            showNoticeToast(`Opened ${extractFileName(first!)}`);
          } else if (openedFirst && lastError) {
            showNoticeToast(`Playing ${extractFileName(first!)} · queue error: ${lastError}`);
          } else if (queued > 0) {
            showNoticeToast(
              `Queued ${queued} video${queued === 1 ? '' : 's'}${lastError ? `: ${lastError}` : ''}`,
            );
          } else if (lastError) {
            showNoticeToast(`Open error: ${lastError}`);
          }
        }
      }

      if (classified.subtitles.length > 0) {
        if (stateIdleRef.current && classified.media.length === 0) {
          showNoticeToast('Load a video first to attach subtitles');
          return;
        }
        let attached = 0;
        let lastError: string | null = null;
        for (const subPath of classified.subtitles) {
          try {
            await bridge.attachDroppedSubtitleFile(subPath);
            attached += 1;
          } catch (err) {
            lastError = err instanceof Error ? err.message : String(err);
          }
        }
        if (attached > 0) {
          showNoticeToast(
            attached === 1
              ? `Attached subtitle: ${extractFileName(classified.subtitles[0]!)}`
              : `Attached ${attached} subtitles`,
          );
        } else if (lastError) {
          showNoticeToast(`Subtitle error: ${lastError}`);
        }
      }
    };

    void import('@tauri-apps/api/webview')
      .then(({ getCurrentWebview }) =>
        getCurrentWebview().onDragDropEvent((event) => {
          if (cancelled) return;
          const payload = event.payload;
          const dpr = window.devicePixelRatio || 1;
          if (payload.type === 'enter') {
            const classified = classifyDroppedFiles(payload.paths);
            dragFilesRef.current = {
              subtitles: classified.subtitles,
              media: classified.media,
            };
            const zone = resolveDropZone({
              mediaIdle: stateIdleRef.current,
              hasMediaFiles: classified.media.length > 0,
              cursorY: payload.position.y / dpr,
              containerHeight: window.innerHeight,
            });
            dropZoneRef.current = zone;
            setDropOverlay({
              visible: true,
              subtitleCount: classified.subtitles.length,
              mediaCount: classified.media.length,
              activeZone: zone,
            });
          } else if (payload.type === 'over') {
            const zone = resolveDropZone({
              mediaIdle: stateIdleRef.current,
              hasMediaFiles: dragFilesRef.current.media.length > 0,
              cursorY: payload.position.y / dpr,
              containerHeight: window.innerHeight,
            });
            if (zone !== dropZoneRef.current) {
              dropZoneRef.current = zone;
              setDropOverlay((prev) => (prev.visible ? { ...prev, activeZone: zone } : prev));
            }
          } else if (payload.type === 'drop') {
            const zone = dropZoneRef.current;
            dragFilesRef.current = { subtitles: [], media: [] };
            setDropOverlay({
              visible: false,
              subtitleCount: 0,
              mediaCount: 0,
              activeZone: 'play',
            });
            void handleDropPaths(payload.paths, zone);
          } else {
            dragFilesRef.current = { subtitles: [], media: [] };
            setDropOverlay({
              visible: false,
              subtitleCount: 0,
              mediaCount: 0,
              activeZone: 'play',
            });
          }
        }),
      )
      .then((fn) => {
        if (cancelled) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => undefined);

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [bridge, inTauri, showNoticeToast]);

  const hudVisible = shouldKeepHudVisible({
    idleMedia: state.idle,
    pointerActive,
    hoveringControls: hoveringControls || hoveringPrompts,
    paused: state.paused,
    menuOpen: contextMenu !== null || opacityPopoverOpen,
    paletteOpen,
    inspectorOpen,
    hasApprovalToast: authPrompt !== null,
    hasUndoToast: undoSkipToast !== null,
    hasPlayerFallbackToast: activePlayerFallback !== null,
  });
  const isIdleScreen = state.idle && !state.loading;
  const showBottomBar = hudVisible && !isIdleScreen;
  const {
    latest: lastResume,
    older: olderResumes,
    visible: playAgainEntries,
  } = useMemo(() => partitionRecentResumes(recentResumes), [recentResumes]);

  useEffect(() => {
    if (olderResumes.length === 0 && olderResumesOpen) {
      setOlderResumesOpen(false);
    }
  }, [olderResumes.length, olderResumesOpen]);

  const renderResumeRow = (entry: ResumeEntryDto) => {
    const title = formatResumeTitle(entry);
    const epTag = formatEpisodeTag(entry);
    const watched = isResumeWatched(entry);
    const progress = formatResumeProgress(entry);
    return (
      <div
        key={entry.mediaKey}
        className="group relative flex items-center gap-1 rounded-xl border border-white/8 bg-white/[0.04] transition-colors hover:border-cyan-400/35 hover:bg-white/[0.08] [@media(max-height:240px)]:rounded-lg"
      >
        <button
          type="button"
          aria-label={`Play again: ${title}${epTag ? ` (${epTag})` : ''}`}
          title={`${title}${epTag ? ` · ${epTag}` : ''} — ${progress.label}`}
          onClick={() => void bridge.resumeMedia(entry.mediaKey, false)}
          className="flex min-w-0 flex-1 cursor-pointer items-center gap-2 py-1.5 pl-2 text-left [@media(max-height:240px)]:gap-1.5 [@media(max-height:240px)]:py-1 [@media(max-height:240px)]:pl-1.5"
        >
          {watched ? (
            <RotateCcw className="h-3 w-3 shrink-0 text-zinc-400 transition-colors group-hover:text-cyan-300" />
          ) : (
            <Play className="h-3 w-3 shrink-0 fill-current text-cyan-300" />
          )}
          <div className="min-w-0 flex-1">
            <div className="flex min-w-0 items-center gap-1.5 [@media(max-height:240px)]:gap-1">
              <span className="truncate text-[11px] font-medium text-zinc-100">
                {title}
              </span>
              {epTag && (
                <span className="shrink-0 rounded bg-cyan-500/20 px-1 py-0.5 font-mono text-[9px] font-semibold text-cyan-200">
                  {epTag}
                </span>
              )}
              {entry.playbackBackend === 'webview' && (
                <span className="shrink-0 rounded bg-violet-500/20 px-1 py-0.5 text-[8px] font-semibold uppercase text-violet-200">
                  Web
                </span>
              )}
              <span className="ml-auto shrink-0 font-mono text-[9px] tabular-nums text-zinc-400">
                <span className="inline [@media(min-width:381px)]:hidden">
                  {progress.compactLabel}
                </span>
                <span className="hidden [@media(min-width:381px)]:inline">
                  {progress.label}
                </span>
              </span>
            </div>
            {entry.durationSec > 0 && (
              <div className="mt-1 h-[2px] w-full overflow-hidden rounded-full bg-white/10 [@media(max-height:240px)]:mt-0.5">
                <div
                  className="h-full rounded-full bg-cyan-400/80"
                  style={{ width: `${progress.percent}%` }}
                />
              </div>
            )}
          </div>
        </button>
        <button
          type="button"
          aria-label={`Remove ${title} from Play Again`}
          title="Remove from Play Again"
          onClick={(e) => {
            e.stopPropagation();
            void bridge.removeResume(entry.mediaKey);
          }}
          className="mr-1 shrink-0 cursor-pointer rounded-full p-1 text-zinc-500 transition-colors hover:bg-white/10 hover:text-zinc-200 [@media(max-height:240px)]:mr-0.5 [@media(max-height:240px)]:p-0.5"
        >
          <X className="h-3 w-3" />
        </button>
      </div>
    );
  };
  const visibleStateError =
    state.error && dismissedError !== state.error && !activePlayerFallback
      ? state.error
      : null;

  const openGamePicker = useCallback(async () => {
    await bridge.refreshGameProcesses();
    onOpenInspectorTab?.('overlay');
    await bridge.toggleInspector(true, 'overlay');
  }, [bridge, onOpenInspectorTab]);

  const commands = useMemo(
    () =>
      buildDefaultCommandList(
        {
          togglePause: () => bridge.togglePause(),
          seekRelative: (delta) => bridge.seek(delta, true),
          seekAbsolute: (sec) => bridge.seek(sec, false),
          frameStep: (dir) => bridge.frameStep(dir),
          closeMedia: () => bridge.closeMedia(),
          setSpeed: (speed) => bridge.setModifiers({ speed }),
          toggleSilenceSkip: () =>
            bridge.setModifiers({
              silenceSkip: { enabled: !mods.silenceSkip.enabled },
            }),
          autoCrop: () => bridge.autoBlackBarCrop(),
          clearCrop: () => bridge.setModifiers({ crop: undefined }),
          setAspectRatio: (preset) => bridge.setModifiers({ aspectOverride: preset }),
          rotate90: () =>
            bridge.setModifiers({ rotateDeg: (mods.rotateDeg + 90) % 360 }),
          toggleFlipH: () => bridge.setModifiers({ flipH: !mods.flipH }),
          toggleFlipV: () => bridge.setModifiers({ flipV: !mods.flipV }),
          resetZoomPan: () => bridge.setModifiers({ zoom: 0, panX: 0, panY: 0 }),
          setShaderPreset: (preset) => bridge.setModifiers({ shaderPreset: preset }),
          resetModifiers: () => bridge.resetModifiers(),
          toggleMute: () => bridge.toggleMute(),
          setWindowMode: (mode) => bridge.setWindowMode(mode),
          toggleInspector: () => bridge.toggleInspector(),
          toggleAlwaysOnTop: () => bridge.setAlwaysOnTop(!alwaysOnTop),
          openGamePicker,
          attachToGame: async (pid) => {
            await bridge.attachToGame(pid);
          },
          detachFromGame: () => bridge.detachFromGame(),
          toggleNightMode: () =>
            bridge.setModifiers({ audio: { nightMode: !mods.audio.nightMode } }),
          setEqPreset: (_presetId, bands) =>
            bridge.setModifiers({ audio: { eqBandsDb: bands } }),
          adjustAudioDelay: (deltaMs) =>
            bridge.setModifiers({
              audio: { delayMs: stepDelayMs(mods.audio.delayMs, deltaMs, -10000, 10000) },
            }),
          togglePipSubAutoScale: () =>
            bridge.setModifiers({
              subtitle: { autoScalePip: !(mods.subtitle?.autoScalePip ?? true) },
            }),
          clearSecondarySubtitle: () => bridge.selectSecondarySubtitle(null),
          openInspectorTab: (tab) => {
            onOpenInspectorTab?.(tab);
            return bridge.toggleInspector(true, tab);
          },
          playNextInQueue: () => bridge.playNextInQueue().then(() => undefined),
          clearQueue: () => bridge.clearQueue(false).then(() => undefined),
          setOpacity: (opacity) => bridge.setOpacity(opacity),
          resetColor: () => bridge.setModifiers({ color: { ...DEFAULT_COLOR_SETTINGS } }),
          toggleDeband: () => bridge.setModifiers({ deband: !mods.deband }),
          applyProfile: (profileId) =>
            bridge.applyContextProfile(profileId).then(() => undefined),
          createWatchTogetherRoom: () =>
            bridge.createWatchTogetherRoom().then(() => {
              onOpenInspectorTab?.('sync');
              return bridge.toggleInspector(true, 'sync');
            }),
          leaveWatchTogetherRoom: () =>
            bridge.leaveWatchTogetherRoom().then(() => undefined),
        },
        state,
        games,
        {
          queueCount: unplayedQueueCount,
          watchTogetherConnected,
          profiles: contextProfilesState.profiles,
          activeProfileId: contextProfilesState.activeProfileId,
        },
      ),
    [
      bridge,
      state,
      games,
      alwaysOnTop,
      mods,
      openGamePicker,
      onOpenInspectorTab,
      unplayedQueueCount,
      watchTogetherConnected,
      contextProfilesState.profiles,
      contextProfilesState.activeProfileId,
    ],
  );

  // Global hotkeys inside Overlay
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (matchesKeyCombo(event, keybinds.commandPalette, primaryMod)) {
        event.preventDefault();
        registerActivity();
        setContextMenu(null);
        openCommandPalette(!paletteOpen);
        return;
      }

      if (paletteOpen) return;
      if (
        event.target instanceof HTMLElement &&
        (event.target.tagName === 'INPUT' ||
          event.target.tagName === 'TEXTAREA' ||
          event.target.isContentEditable)
      ) {
        return;
      }

      if (event.key === 'Escape') {
        if (opacityPopoverOpen) {
          setOpacityPopoverOpen(false);
        } else if (contextMenu) {
          setContextMenu(null);
        } else if (state.windowMode === 'fullscreen') {
          void bridge.setWindowMode(lastNonFullscreenModeRef.current);
        }
        return;
      }

      if (
        event.key === 'Enter' &&
        !event.altKey &&
        !event.ctrlKey &&
        !event.metaKey &&
        !event.shiftKey &&
        !contextMenu
      ) {
        const targetEl = event.target instanceof Element ? event.target : null;
        const interactiveTarget = targetEl?.closest(
          'button, a, select, input, textarea, [contenteditable], [role="button"], [role="menuitem"], [role="switch"]',
        );
        if (!interactiveTarget) {
          if (showManualSkipPill && manualSkipSegment) {
            event.preventDefault();
            registerActivity();
            handleTriggerSkipSegment(manualSkipSegment);
            return;
          }
          if (showNextQueuePrompt && !nextQueueLoading) {
            event.preventDefault();
            registerActivity();
            void handleNextQueueItem();
            return;
          }
          if (showNextEpisodePrompt && !nextEpisodeLoading) {
            event.preventDefault();
            registerActivity();
            void handleNextEpisode();
            return;
          }
        }
      }

      if (
        shouldHandlePlayPauseInGlobalKeydown(
          event,
          keybinds.playPause,
          primaryMod,
          !paletteOpen,
        )
      ) {
        event.preventDefault();
        registerActivity();
        void bridge.togglePause();
      } else if (matchesKeyCombo(event, keybinds.seekBackLarge, primaryMod)) {
        event.preventDefault();
        registerActivity();
        void bridge.seek(-30, true);
      } else if (matchesKeyCombo(event, keybinds.seekForwardLarge, primaryMod)) {
        event.preventDefault();
        registerActivity();
        void bridge.seek(30, true);
      } else if (matchesKeyCombo(event, keybinds.seekBack, primaryMod)) {
        event.preventDefault();
        registerActivity();
        void bridge.seek(-5, true);
      } else if (matchesKeyCombo(event, keybinds.seekForward, primaryMod)) {
        event.preventDefault();
        registerActivity();
        void bridge.seek(5, true);
      } else if (matchesKeyCombo(event, keybinds.volumeUp, primaryMod)) {
        event.preventDefault();
        registerActivity();
        void bridge.setModifiers({
          audio: { volume: Math.min(300, mods.audio.volume + 5) },
        });
      } else if (matchesKeyCombo(event, keybinds.volumeDown, primaryMod)) {
        event.preventDefault();
        registerActivity();
        void bridge.setModifiers({
          audio: { volume: Math.max(0, mods.audio.volume - 5) },
        });
      } else if (matchesKeyCombo(event, keybinds.frameBack, primaryMod)) {
        event.preventDefault();
        registerActivity();
        void bridge.frameStep('backward');
      } else if (matchesKeyCombo(event, keybinds.frameForward, primaryMod)) {
        event.preventDefault();
        registerActivity();
        void bridge.frameStep('forward');
      } else if (matchesKeyCombo(event, keybinds.speedDown, primaryMod)) {
        event.preventDefault();
        registerActivity();
        void bridge.setModifiers({
          speed: Math.max(0.1, Number((mods.speed - 0.1).toFixed(2))),
        });
      } else if (matchesKeyCombo(event, keybinds.speedUp, primaryMod)) {
        event.preventDefault();
        registerActivity();
        void bridge.setModifiers({
          speed: Math.min(8.0, Number((mods.speed + 0.1).toFixed(2))),
        });
      } else if (matchesKeyCombo(event, keybinds.mute, primaryMod)) {
        event.preventDefault();
        registerActivity();
        void bridge.toggleMute();
      } else if (matchesKeyCombo(event, keybinds.inspector, primaryMod)) {
        event.preventDefault();
        registerActivity();
        void bridge.toggleInspector();
      } else if (matchesKeyCombo(event, keybinds.fullscreen, primaryMod)) {
        event.preventDefault();
        registerActivity();
        void bridge.setWindowMode(
          state.windowMode === 'fullscreen'
            ? lastNonFullscreenModeRef.current
            : 'fullscreen',
        );
      }
    };

    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [
    bridge,
    contextMenu,
    opacityPopoverOpen,
    handleNextQueueItem,
    handleNextEpisode,
    handleTriggerSkipSegment,
    keybinds,
    manualSkipSegment,
    mods.audio.volume,
    mods.speed,
    nextQueueLoading,
    nextEpisodeLoading,
    openCommandPalette,
    paletteOpen,
    primaryMod,
    registerActivity,
    showManualSkipPill,
    showNextQueuePrompt,
    showNextEpisodePrompt,
    state.windowMode,
  ]);

  const handleGestureAction = (action: WheelGestureAction) => {
    switch (action.type) {
      case 'opacity':
        void bridge.setOpacity(action.opacity);
        break;
      case 'brightness':
        void bridge.setModifiers({ color: { brightness: action.brightness } });
        break;
      case 'volume':
        void bridge.setModifiers({ audio: { volume: action.volume } });
        break;
      case 'speed':
        void bridge.setModifiers({ speed: action.speed });
        break;
      case 'zoom':
        void bridge.setModifiers({
          zoom: action.zoom,
          panX: action.panX,
          panY: action.panY,
        });
        break;
    }
  };

  // Visual CSS preview transform for standalone browser preview (never overlays real libmpv HWND in Tauri)
  const previewVideoStyle = !inTauri
    ? {
        opacity: state.opacity,
        transform: `translate(${mods.panX * 100}%, ${mods.panY * 100}%) scale(${2 ** mods.zoom}) rotate(${mods.rotateDeg}deg) scaleX(${mods.flipH ? -1 : 1}) scaleY(${mods.flipV ? -1 : 1})`,
        filter: `brightness(${100 + mods.color.brightness}%) contrast(${100 + mods.color.contrast}%) saturate(${100 + mods.color.saturation}%) hue-rotate(${mods.color.hue * 1.8}deg)`,
      }
    : undefined;

  if (state.playbackBackend === 'webview') {
    return (
      <div className="relative flex h-full w-full flex-col overflow-hidden bg-transparent">
        {/* Slim 28px top bar above embedded web player */}
        <div
          data-tauri-drag-region
          className="flex h-7 shrink-0 items-center justify-between gap-2 border-b border-white/10 bg-zinc-950/92 px-2.5 backdrop-blur-xl"
        >
          <div className="pointer-events-none flex min-w-0 flex-1 items-center gap-2">
            <span className="shrink-0 rounded bg-cyan-500/20 px-1.5 py-0.5 text-[9px] font-semibold uppercase tracking-wider text-cyan-200">
              DRM Web
            </span>
            <span className="truncate text-[11px] font-medium text-zinc-200">
              {state.media?.title ?? state.media?.sourceOrigin ?? state.media?.url ?? 'Web Player'}
            </span>
          </div>

          <div data-hud-control="true" className="flex shrink-0 items-center gap-1.5">
            <div
              title={`Overlay Opacity: ${Math.round(state.opacity * 100)}%`}
              className="flex items-center gap-1"
            >
              <span className="font-mono text-[10px] text-zinc-400">
                α {Math.round(state.opacity * 100)}%
              </span>
              <input
                type="range"
                aria-label="Web Player Opacity"
                min={OPACITY_MIN}
                max={OPACITY_MAX}
                step={0.01}
                value={state.opacity}
                onChange={(e) => void bridge.setOpacity(Number(e.target.value))}
                className="fp-slider w-12"
              />
            </div>

            <button
              type="button"
              title={alwaysOnTop ? 'Unpin Always-on-Top' : 'Pin Always-on-Top'}
              aria-label={alwaysOnTop ? 'Unpin Always-on-Top' : 'Pin Always-on-Top'}
              onClick={() => void bridge.setAlwaysOnTop(!alwaysOnTop)}
              className={`rounded p-1 transition-colors ${
                alwaysOnTop
                  ? 'bg-amber-400/15 text-amber-300'
                  : 'text-zinc-400 hover:bg-white/10 hover:text-zinc-100'
              }`}
            >
              {alwaysOnTop ? (
                <Pin className="h-3 w-3" />
              ) : (
                <PinOff className="h-3 w-3" />
              )}
            </button>

            <button
              type="button"
              title="Toggle Inspector Popover"
              aria-label="Toggle Inspector Popover"
              onClick={() => void bridge.toggleInspector()}
              className={`rounded p-1 transition-colors ${
                inspectorOpen
                  ? 'bg-cyan-400/20 text-cyan-200'
                  : 'text-zinc-400 hover:bg-white/10 hover:text-zinc-100'
              }`}
            >
              <Sliders className="h-3 w-3" />
            </button>

            <button
              type="button"
              onClick={() => void bridge.closeWebPlayer()}
              className="rounded-md border border-cyan-400/40 bg-cyan-500/20 px-2 py-0.5 text-[10px] font-semibold text-cyan-200 hover:bg-cyan-500/30"
            >
              Return to Native Player
            </button>

            <button
              type="button"
              title="Close Overlay"
              aria-label="Close Overlay"
              onClick={() => void bridge.closeOverlayWindow()}
              className="rounded p-1 text-zinc-400 hover:bg-rose-500/20 hover:text-rose-300"
            >
              <X className="h-3 w-3" />
            </button>
          </div>
        </div>

        {!inTauri && (
          <div className="flex flex-1 items-center justify-center bg-zinc-950/85 text-xs text-zinc-400">
            Embedded Web Player Viewport ({state.media?.url})
          </div>
        )}
      </div>
    );
  }

  return (
    <div
      className={`relative h-full w-full overflow-hidden bg-transparent ${
        hudVisible ? '' : 'cursor-none'
      }`}
      onPointerMove={registerActivity}
      onPointerDown={() => {
        registerActivity();
        if (contextMenu) setContextMenu(null);
      }}
      onDoubleClick={(event) => {
        if (
          event.target instanceof Element &&
          event.target.closest('[data-hud-control="true"]')
        ) {
          return;
        }
        void bridge.setWindowMode(
          state.windowMode === 'fullscreen'
            ? lastNonFullscreenModeRef.current
            : 'fullscreen',
        );
      }}
    >
      <EdgeGestureZone
        opacity={state.opacity}
        brightness={mods.color.brightness}
        volume={mods.audio.volume}
        speed={mods.speed}
        zoom={mods.zoom}
        panX={mods.panX}
        panY={mods.panY}
        holdBoostMultiplier={snapshot.holdBoostMultiplier}
        holdBoostActive={state.holdBoostActive}
        showZoneGuides={hudVisible}
        disableKeyboardGestures={paletteOpen}
        onAction={handleGestureAction}
        onTogglePause={() => void bridge.togglePause()}
        onHoldBoostChange={(active) => void bridge.setHoldBoost(active)}
        onOpenContextMenu={(x, y) => {
          registerActivity();
          setContextMenu({ x, y });
        }}
        onActivity={registerActivity}
      >
        {/* Browser-only simulated video backdrop so `vite` preview demonstrates transforms/filters */}
        {!inTauri && !state.idle && (
          <div
            className="pointer-events-none absolute inset-0 flex items-center justify-center overflow-hidden bg-zinc-950"
            style={previewVideoStyle}
          >
            <div className="relative flex h-full w-full flex-col items-center justify-center bg-[radial-gradient(circle_at_30%_30%,rgba(6,182,212,0.22),transparent_55%),radial-gradient(circle_at_75%_70%,rgba(99,102,241,0.2),transparent_50%),linear-gradient(160deg,#09090b_0%,#111827_55%,#09090b_100%)]">
              <div className="rounded-2xl border border-white/10 bg-black/30 px-5 py-3 text-center backdrop-blur-sm">
                <div className="text-[11px] font-semibold uppercase tracking-[0.22em] text-cyan-300/80">
                  Browser Preview · libmpv Surface
                </div>
                <div className="mt-1 max-w-md truncate text-sm font-medium text-zinc-100">
                  {state.media?.title ?? state.media?.url}
                </div>
                <div className="mt-1 flex flex-wrap items-center justify-center gap-2 text-[11px] text-zinc-400">
                  <span>Shader: {mods.shaderPreset}</span>
                  <span>·</span>
                  <span>Aspect: {mods.aspectOverride ?? 'auto'}</span>
                  {mods.crop && (
                    <>
                      <span>·</span>
                      <span className="text-cyan-300">
                        Crop:{' '}
                        {mods.crop === 'auto'
                          ? 'auto'
                          : `${mods.crop.w}×${mods.crop.h}`}
                      </span>
                    </>
                  )}
                </div>
              </div>
              {state.tracks.some((t) => t.type === 'sub' && t.selected) && (
                <div className="mt-8 rounded-md bg-black/65 px-3 py-1 text-xs font-medium text-white shadow">
                  [Subtitles active · delay {mods.subDelayMs} ms]
                </div>
              )}
            </div>
          </div>
        )}

        {/* Idle / Empty State Drop, Quick Open & Play Again Card */}
        {isIdleScreen && (
          <div className="absolute inset-0 flex items-center justify-center bg-zinc-950/75 px-3 pt-11 pb-3 backdrop-blur-xl [@media(max-height:220px)]:px-2 [@media(max-height:220px)]:pt-9 [@media(max-height:220px)]:pb-1.5">
            <div
              data-hud-control="true"
              className="flex max-h-full w-full max-w-sm flex-col overflow-hidden rounded-2xl border border-white/12 bg-zinc-900/90 p-3 shadow-2xl [@media(max-height:240px)]:rounded-xl [@media(max-height:240px)]:p-1.5"
            >
              <div className="flex shrink-0 items-center justify-between gap-2">
                <div className="flex min-w-0 items-center gap-2 [@media(max-height:240px)]:gap-1.5">
                  <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-xl bg-cyan-500/20 text-cyan-300 [@media(max-height:240px)]:h-5 [@media(max-height:240px)]:w-5 [@media(max-height:240px)]:rounded-md">
                    <Film className="h-4 w-4 [@media(max-height:240px)]:h-3 [@media(max-height:240px)]:w-3" />
                  </div>
                  <div className="min-w-0">
                    <h1 className="truncate text-xs font-semibold text-zinc-100 [@media(max-height:240px)]:text-[11px] [@media(max-height:240px)]:leading-tight">
                      FloatPlay<span className="max-[360px]:hidden"> Overlay</span>
                    </h1>
                    <p className="truncate text-[10px] text-zinc-400 [@media(max-height:240px)]:hidden">
                      {snapshot.wsConnected
                        ? 'Connected to localhost RPC (21470)'
                        : `Open stream URL, Stremio .m3u, or press ${primaryMod}+K`}
                    </p>
                  </div>
                </div>
                <button
                  type="button"
                  onClick={() => void bridge.toggleInspector(true)}
                  className="shrink-0 rounded-lg border border-white/10 bg-white/5 px-2 py-1 text-[11px] text-zinc-300 hover:bg-white/10 [@media(max-height:240px)]:px-1.5 [@media(max-height:240px)]:py-0.5 [@media(max-height:240px)]:text-[10px]"
                >
                  Inspector
                </button>
              </div>

              <form
                className="mt-2 flex shrink-0 gap-1.5 [@media(max-height:240px)]:mt-1"
                onSubmit={(e) => {
                  e.preventDefault();
                  const url = openUrlDraft.trim();
                  if (!url) return;
                  void bridge
                    .openMedia({ url, sourceOrigin: 'desktop-input' }, true)
                    .catch(() => undefined);
                  setOpenUrlDraft('');
                }}
              >
                <input
                  type="text"
                  value={openUrlDraft}
                  onChange={(e) => setOpenUrlDraft(e.target.value)}
                  placeholder="https://… or http://127.0.0.1:11470/…"
                  className="h-8 min-w-0 flex-1 rounded-lg border border-white/10 bg-black/40 px-2.5 text-xs text-zinc-100 placeholder:text-zinc-500 focus:border-cyan-400/50 focus:outline-none [@media(max-height:240px)]:h-6 [@media(max-height:240px)]:px-2 [@media(max-height:240px)]:text-[11px]"
                />
                <button
                  type="submit"
                  className="h-8 shrink-0 rounded-lg bg-cyan-500 px-3 text-xs font-semibold text-zinc-950 hover:bg-cyan-400 [@media(max-height:240px)]:h-6 [@media(max-height:240px)]:px-2.5 [@media(max-height:240px)]:text-[11px]"
                >
                  Play
                </button>
              </form>

              {lastResume && (
                <div className="mt-2 flex min-h-0 flex-col border-t border-white/10 pt-2 [@media(max-height:240px)]:mt-1 [@media(max-height:240px)]:pt-1">
                  <div className="mb-1 flex shrink-0 items-center justify-between gap-2 [@media(max-height:240px)]:mb-0.5">
                    <span className="text-[10px] font-semibold uppercase tracking-wider text-zinc-400 [@media(max-height:240px)]:text-[9px] [@media(max-height:240px)]:leading-none">
                      Play Again
                    </span>
                    <div className="flex shrink-0 items-center gap-1.5">
                      {olderResumes.length > 0 && (
                        <button
                          type="button"
                          aria-expanded={olderResumesOpen}
                          aria-label={
                            olderResumesOpen
                              ? `Hide ${olderResumes.length} older videos`
                              : `Show ${olderResumes.length} older videos`
                          }
                          onClick={() => setOlderResumesOpen((open) => !open)}
                          className="flex cursor-pointer items-center gap-0.5 rounded-md border border-white/10 bg-white/[0.05] px-1.5 py-0.5 text-[9px] font-medium text-zinc-300 transition-colors hover:border-cyan-400/35 hover:bg-white/10 hover:text-cyan-200 [@media(max-height:240px)]:py-0"
                        >
                          <span className="max-[360px]:hidden">
                            Older ({olderResumes.length})
                          </span>
                          <span className="hidden max-[360px]:inline">
                            +{olderResumes.length}
                          </span>
                          <ChevronDown
                            className={`h-3 w-3 transition-transform duration-200 ${
                              olderResumesOpen ? 'rotate-180' : ''
                            }`}
                          />
                        </button>
                      )}
                      {playAgainEntries.length > 1 && (
                        <button
                          type="button"
                          aria-label="Clear all Play Again history"
                          title="Clear all saved videos"
                          onClick={() => {
                            setOlderResumesOpen(false);
                            void bridge.clearResumes();
                          }}
                          className="cursor-pointer rounded px-1 py-0.5 text-[9px] font-medium text-zinc-400 transition-colors hover:bg-white/10 hover:text-rose-300 [@media(max-height:240px)]:py-0"
                        >
                          Clear all
                        </button>
                      )}
                    </div>
                  </div>
                  <div className="fp-scroll flex min-h-0 flex-col [@media(max-height:240px)]:overflow-y-auto [@media(max-height:240px)]:pr-0.5">
                    <div className="shrink-0">{renderResumeRow(lastResume)}</div>
                    {olderResumesOpen && olderResumes.length > 0 && (
                      <div className="fp-scroll mt-1 max-h-36 space-y-1 overflow-y-auto pr-0.5 [@media(max-height:240px)]:max-h-none [@media(max-height:240px)]:shrink-0 [@media(max-height:240px)]:overflow-visible [@media(max-height:240px)]:pr-0">
                        {olderResumes.map((entry) => renderResumeRow(entry))}
                      </div>
                    )}
                  </div>
                </div>
              )}

              <div className="mt-2 flex shrink-0 items-center justify-between gap-2 border-t border-white/8 pt-1.5 text-[10px] text-zinc-500 [@media(max-height:240px)]:hidden">
                <span className="truncate">Drop video or .srt/.ass/.vtt</span>
                {unplayedQueueCount > 0 && (
                  <button
                    type="button"
                    onClick={() => {
                      onOpenInspectorTab?.('queue');
                      void bridge.toggleInspector(true, 'queue');
                    }}
                    className="shrink-0 font-medium text-cyan-300 hover:text-cyan-200"
                  >
                    Up Next: {unplayedQueueCount}
                  </button>
                )}
              </div>
            </div>
          </div>
        )}

        {/* Loading & Buffering Spinner Overlay (independent of HUD auto-hide) */}
        {(state.loading || (state.buffering && !state.idle)) && !state.error && (
          <div className="pointer-events-none absolute inset-0 z-20 flex items-center justify-center p-4">
            <div className="flex max-w-[260px] flex-col items-center gap-2 rounded-2xl border border-white/12 bg-zinc-950/85 px-5 py-3.5 text-center shadow-2xl backdrop-blur-xl">
              <Loader2 className="h-6 w-6 animate-spin text-cyan-300" />
              <div className="text-xs font-semibold text-zinc-100">
                {state.bufferingReason
                  ? state.bufferingPercent !== undefined && !state.loading
                    ? `${state.bufferingReason} ${state.bufferingPercent}%`
                    : state.bufferingReason
                  : state.loading
                    ? 'Loading video…'
                    : state.bufferingPercent !== undefined
                      ? `Buffering… ${state.bufferingPercent}%`
                      : 'Buffering…'}
              </div>
              {(state.media?.title || state.media?.url) && (
                <div className="max-w-[220px] truncate text-[10px] text-zinc-400">
                  {state.media?.title ?? state.media?.url}
                </div>
              )}
            </div>
          </div>
        )}

        {/* Top Bar: Drag Region + Media Title + Top-Right Window Posture Pill */}
        <div
          className={`absolute inset-x-0 top-0 z-30 flex items-start justify-between gap-2 p-2.5 transition-opacity duration-300 [@media(max-height:220px)]:p-1.5 ${
            hudVisible
              ? 'opacity-100'
              : 'pointer-events-none opacity-0'
          }`}
        >
          {/* Frameless window drag handle + compact media badge */}
          <div
            data-tauri-drag-region
            className="flex min-w-0 flex-1 cursor-grab items-center gap-2 py-1 pl-1 active:cursor-grabbing"
          >
            {state.media?.title && (
              <div className="pointer-events-none max-w-[210px] truncate rounded-full border border-white/10 bg-zinc-950/70 px-2.5 py-1 text-[11px] font-medium text-zinc-100 shadow-lg backdrop-blur-xl">
                {state.media.title}
              </div>
            )}
            <WatchTogetherPill
              state={watchTogether}
              onClick={() => {
                onOpenInspectorTab?.('sync');
                void bridge.toggleInspector(true, 'sync');
              }}
            />
            {state.attachedGame && (
              <div
                data-hud-control="true"
                className="flex items-center gap-1 rounded-full border border-emerald-400/30 bg-emerald-950/80 px-2 py-0.5 text-[10px] font-medium text-emerald-200 backdrop-blur-md"
              >
                <Gamepad2 className="h-3 w-3" />
                <span className="max-w-[90px] truncate">
                  {state.attachedGame.exeName}
                </span>
                <button
                  type="button"
                  title="Detach from game"
                  onClick={() => void bridge.detachFromGame()}
                  className="ml-0.5 rounded-full p-0.5 hover:bg-white/10"
                >
                  <X className="h-2.5 w-2.5" />
                </button>
              </div>
            )}
          </div>

          {/* Top-right Window Posture & Pin/Close Pill */}
          <div
            data-hud-control="true"
            onPointerEnter={() => setHoveringControls(true)}
            onPointerLeave={() => setHoveringControls(false)}
            className="flex shrink-0 items-center gap-0.5 rounded-full border border-white/12 bg-zinc-950/78 p-1 shadow-xl backdrop-blur-xl"
          >
            <button
              type="button"
              title="Overlay"
              aria-label="Floating Overlay Mode"
              onClick={() => void bridge.setWindowMode('overlay')}
              className={`flex items-center gap-1 rounded-full px-2 py-1 text-[10px] font-medium transition-colors ${
                state.windowMode === 'overlay'
                  ? 'bg-cyan-400/20 text-cyan-200'
                  : 'text-zinc-300 hover:bg-white/10 hover:text-white'
              }`}
            >
              <Layers className="h-3 w-3" />
              <span className="hidden sm:inline">Overlay</span>
            </button>

            <button
              type="button"
              title={isFullscreen ? 'Switch to Standard Window' : 'Switch to Fullscreen'}
              aria-label={isFullscreen ? 'Switch to Standard Window' : 'Switch to Fullscreen'}
              onClick={() =>
                void bridge.setWindowMode(isFullscreen ? 'standard' : 'fullscreen')
              }
              className={`flex items-center gap-1 rounded-full px-2 py-1 text-[10px] font-medium transition-colors ${
                isFullscreen || state.windowMode === 'standard'
                  ? 'bg-cyan-400/20 text-cyan-200'
                  : 'text-zinc-300 hover:bg-white/10 hover:text-white'
              }`}
            >
              {isFullscreen ? (
                <Minimize2 className="h-3 w-3" />
              ) : (
                <Maximize2 className="h-3 w-3" />
              )}
              <span className="hidden sm:inline">
                {isFullscreen ? 'Standard' : 'Fullscreen'}
              </span>
            </button>

            <button
              type="button"
              title={
                state.attachedGame
                  ? `Attached: ${state.attachedGame.exeName} (Click to manage)`
                  : 'Attach to Fullscreen Game (Opt-in)'
              }
              onClick={() => void openGamePicker()}
              className={`flex items-center gap-1 rounded-full px-2 py-1 text-[10px] font-medium transition-colors ${
                state.windowMode === 'game_hook' || state.attachedGame
                  ? 'bg-emerald-400/20 text-emerald-200'
                  : 'text-zinc-300 hover:bg-white/10 hover:text-white'
              }`}
            >
              <Gamepad2 className="h-3 w-3" />
              <span className="hidden md:inline">Attach to Game</span>
            </button>

            {isStremioSeries && stremioContext && (
              <button
                type="button"
                title={`Episodes (${stremioContext.seriesTitle})`}
                aria-label="Open Episodes"
                onClick={() => {
                  onOpenInspectorTab?.('episodes');
                  void bridge.toggleInspector(true, 'episodes');
                }}
                className="flex items-center gap-1 rounded-full bg-cyan-500/15 px-2 py-1 text-[10px] font-semibold text-cyan-200 transition-colors hover:bg-cyan-500/25"
              >
                <ListVideo className="h-3 w-3" />
                <span className="hidden sm:inline">Episodes</span>
              </button>
            )}

            {isStremioMovie && stremioContext && (
              <button
                type="button"
                title={`Players (${stremioContext.seriesTitle})`}
                aria-label="Open Players"
                onClick={() => {
                  onOpenInspectorTab?.('players');
                  void bridge.toggleInspector(true, 'players');
                }}
                className="flex items-center gap-1 rounded-full bg-cyan-500/15 px-2 py-1 text-[10px] font-semibold text-cyan-200 transition-colors hover:bg-cyan-500/25"
              >
                <Layers className="h-3 w-3" />
                <span className="hidden sm:inline">Players</span>
              </button>
            )}

            <div className="mx-0.5 h-3.5 w-px bg-white/12" />

            {!state.idle && (
              <button
                type="button"
                title="Unload video & load another"
                aria-label="Unload video and load another"
                onClick={(e) => {
                  e.currentTarget.blur();
                  setNextEpisodeError(null);
                  void bridge.closeMedia();
                }}
                className="flex items-center gap-1 rounded-full px-2 py-1 text-[10px] font-medium text-zinc-300 transition-colors hover:bg-white/10 hover:text-cyan-200"
              >
                <Link2 className="h-3 w-3" />
                <span className="hidden sm:inline">Unload</span>
              </button>
            )}

            <button
              type="button"
              title={alwaysOnTop ? 'Unpin Always-on-Top' : 'Pin Always-on-Top'}
              aria-label={alwaysOnTop ? 'Unpin Always-on-Top' : 'Pin Always-on-Top'}
              onClick={() => void bridge.setAlwaysOnTop(!alwaysOnTop)}
              className={`rounded-full p-1 transition-colors ${
                alwaysOnTop
                  ? 'bg-amber-400/15 text-amber-300'
                  : 'text-zinc-400 hover:bg-white/10 hover:text-zinc-100'
              }`}
            >
              {alwaysOnTop ? (
                <Pin className="h-3 w-3" />
              ) : (
                <PinOff className="h-3 w-3" />
              )}
            </button>

            <button
              type="button"
              title="Close Overlay"
              aria-label="Close Overlay"
              onClick={() => void bridge.closeOverlayWindow()}
              className="rounded-full p-1 text-zinc-400 transition-colors hover:bg-rose-500/20 hover:text-rose-300"
            >
              <X className="h-3 w-3" />
            </button>
          </div>
        </div>

        {/* Unified Bottom-Right Toasts & Skip / Next Episode Prompts Stack */}
        {(nextQueueError ||
          nextEpisodeError ||
          visibleStateError ||
          activePlayerFallback ||
          authPrompt ||
          undoSkipToast ||
          noticeToast ||
          showManualSkipPill ||
          showNextQueuePrompt ||
          showNextEpisodePrompt) && (
          <div
            className={`pointer-events-none absolute inset-x-3 z-30 flex flex-col items-end gap-1.5 transition-all duration-300 ${
              showBottomBar
                ? 'bottom-[72px] [@media(max-height:240px)]:bottom-14'
                : 'bottom-2.5'
            }`}
          >
            {(nextQueueError ||
              nextEpisodeError ||
              visibleStateError ||
              activePlayerFallback ||
              authPrompt ||
              undoSkipToast ||
              noticeToast) && (
              <div
                data-hud-control="true"
                onPointerEnter={() => setHoveringControls(true)}
                onPointerLeave={() => setHoveringControls(false)}
                className="flex max-w-full flex-col items-end gap-1.5"
              >
                {noticeToast && (
                  <div className="pointer-events-auto flex max-w-xs items-center gap-2 rounded-full border border-cyan-400/30 bg-zinc-950/92 px-3 py-1 text-[11px] text-zinc-100 shadow-2xl backdrop-blur-xl">
                    <span className="truncate">{noticeToast}</span>
                    <button
                      type="button"
                      aria-label="Dismiss notification"
                      onClick={() => setNoticeToast(null)}
                      className="rounded-full p-0.5 text-zinc-400 hover:bg-white/10 hover:text-white"
                    >
                      <X className="h-3 w-3" />
                    </button>
                  </div>
                )}

                {(nextQueueError || nextEpisodeError || visibleStateError) && (
                  <div className="pointer-events-auto flex max-w-sm items-start gap-2 rounded-2xl border border-rose-400/35 bg-zinc-950/92 px-3 py-2 text-xs text-rose-100 shadow-2xl backdrop-blur-xl">
                    <ShieldAlert className="mt-0.5 h-4 w-4 shrink-0 text-rose-400" />
                    <div className="min-w-0 flex-1 break-words text-[11px] leading-snug">
                      {nextQueueError ?? nextEpisodeError ?? visibleStateError}
                    </div>
                    <button
                      type="button"
                      aria-label="Dismiss error"
                      onClick={() => {
                        if (nextQueueError) {
                          setNextQueueError(null);
                        } else if (nextEpisodeError) {
                          setNextEpisodeError(null);
                        } else if (state.error) {
                          setDismissedError(state.error);
                        }
                      }}
                      className="rounded-full p-0.5 text-rose-300 hover:bg-white/10 hover:text-white"
                    >
                      <X className="h-3 w-3" />
                    </button>
                  </div>
                )}

                {activePlayerFallback && (
                  <div className="pointer-events-auto flex max-w-sm items-start gap-2.5 rounded-2xl border border-amber-400/40 bg-zinc-950/92 px-3 py-2.5 text-xs shadow-2xl backdrop-blur-xl">
                    <ShieldAlert className="mt-0.5 h-4 w-4 shrink-0 text-amber-300" />
                    <div className="min-w-0 flex-1 space-y-1.5">
                      <div className="flex items-center justify-between gap-2">
                        <span className="font-semibold text-amber-200">
                          {activePlayerFallback.season === 0 &&
                          activePlayerFallback.episode === 0
                            ? 'Player unavailable'
                            : `Player unavailable · S${String(activePlayerFallback.season).padStart(2, '0')}E${String(activePlayerFallback.episode).padStart(2, '0')}`}
                        </span>
                        <button
                          type="button"
                          aria-label="Dismiss player fallback"
                          onClick={() => void bridge.dismissStremioPlayerFallback()}
                          className="rounded-full p-0.5 text-zinc-400 hover:bg-white/10 hover:text-white"
                        >
                          <X className="h-3 w-3" />
                        </button>
                      </div>
                      <p className="break-words text-[11px] leading-snug text-zinc-200">
                        {activePlayerFallback.message}
                      </p>
                      <div className="flex items-center gap-1.5 pt-0.5">
                        <button
                          type="button"
                          onClick={() => {
                            onOpenInspectorTab?.('players');
                            void bridge.toggleInspector(true, 'players');
                          }}
                          className="rounded-lg bg-cyan-500 px-2.5 py-1 text-[11px] font-semibold text-zinc-950 hover:bg-cyan-400"
                        >
                          Choose Player
                        </button>
                        <button
                          type="button"
                          onClick={() => void bridge.dismissStremioPlayerFallback()}
                          className="rounded-lg bg-white/10 px-2.5 py-1 text-[11px] font-medium text-zinc-300 hover:bg-white/20"
                        >
                          Dismiss
                        </button>
                      </div>
                    </div>
                  </div>
                )}

                {authPrompt && (
                  <div className="pointer-events-auto flex max-w-xs items-center gap-2.5 rounded-2xl border border-amber-400/30 bg-zinc-950/92 px-3 py-2 text-xs shadow-2xl backdrop-blur-xl">
                    <ShieldAlert className="h-4 w-4 shrink-0 text-amber-300" />
                    <div className="min-w-0 flex-1">
                      <div className="truncate font-semibold text-zinc-100">
                        Allow {authPrompt.origin}?
                      </div>
                      <div className="truncate text-[10px] text-zinc-400">
                        {authPrompt.message}
                      </div>
                    </div>
                    <div className="flex shrink-0 items-center gap-1">
                      <button
                        type="button"
                        onClick={() => void bridge.respondAuthPrompt(authPrompt.origin, true)}
                        className="rounded-lg bg-cyan-500 px-2 py-1 text-[11px] font-semibold text-zinc-950 hover:bg-cyan-400"
                      >
                        Allow
                      </button>
                      <button
                        type="button"
                        onClick={() => void bridge.respondAuthPrompt(authPrompt.origin, false)}
                        className="rounded-lg bg-white/10 px-2 py-1 text-[11px] font-medium text-zinc-300 hover:bg-white/20"
                      >
                        Deny
                      </button>
                    </div>
                  </div>
                )}

                {undoSkipToast && (
                  <div className="pointer-events-auto flex items-center gap-2 rounded-full border border-cyan-400/30 bg-zinc-950/90 px-3 py-1 text-xs shadow-2xl backdrop-blur-xl sm:py-1.5">
                    <span className="text-[11px] text-zinc-200">
                      Skipped{' '}
                      <strong className="font-semibold text-cyan-300">
                        {undoSkipToast.segment.label ?? undoSkipToast.segment.category}
                      </strong>
                    </span>
                    <button
                      type="button"
                      onClick={() => void bridge.undoLastSkip()}
                      className="flex items-center gap-1 rounded-full bg-cyan-400/20 px-2 py-0.5 text-[11px] font-semibold text-cyan-200 hover:bg-cyan-400/30"
                    >
                      <RotateCcw className="h-3 w-3" />
                      Undo Skip
                    </button>
                    <button
                      type="button"
                      aria-label="Dismiss undo skip"
                      onClick={() => bridge.dismissUndoToast()}
                      className="rounded-full p-0.5 text-zinc-400 hover:bg-white/10 hover:text-white"
                    >
                      <X className="h-3 w-3" />
                    </button>
                  </div>
                )}
              </div>
            )}

            {(showManualSkipPill || showNextQueuePrompt || showNextEpisodePrompt) && (
              <div
                data-hud-control="true"
                onPointerEnter={() => setHoveringPrompts(true)}
                onPointerLeave={() => setHoveringPrompts(false)}
                className="flex max-w-full cursor-pointer flex-col items-end gap-1.5"
              >
                {showManualSkipPill &&
                  manualSkipSegment &&
                  manualSkipLabel &&
                  (() => {
                    const visual = getSkipCategoryVisual(manualSkipSegment.category);
                    return (
                      <div className="pointer-events-auto flex cursor-pointer items-center gap-1 rounded-full border border-white/20 bg-zinc-950/92 p-1 pl-2 shadow-2xl backdrop-blur-xl">
                        <button
                          type="button"
                          onClick={(e) => {
                            e.currentTarget.blur();
                            handleTriggerSkipSegment(manualSkipSegment);
                          }}
                          className="flex cursor-pointer items-center gap-2 rounded-full py-1 pr-2 text-xs font-semibold text-zinc-100 transition-colors hover:text-white"
                        >
                          <span
                            className="h-2 w-2 shrink-0 rounded-full"
                            style={{ backgroundColor: visual.hexColor }}
                          />
                          <SkipForward className="h-3.5 w-3.5 fill-current text-cyan-300" />
                          <span>{manualSkipLabel}</span>
                          <span className="hidden rounded bg-white/10 px-1.5 py-0.5 font-mono text-[9px] font-medium text-zinc-300 sm:inline-block">
                            Enter
                          </span>
                        </button>
                        <button
                          type="button"
                          aria-label="Dismiss skip prompt"
                          onClick={(e) => {
                            e.currentTarget.blur();
                            setDismissedSkipIds((prev) =>
                              prev.includes(manualSkipSegment.id)
                                ? prev
                                : [...prev, manualSkipSegment.id],
                            );
                          }}
                          className="cursor-pointer rounded-full p-1 text-zinc-400 transition-colors hover:bg-white/10 hover:text-white"
                        >
                          <X className="h-3 w-3" />
                        </button>
                      </div>
                    );
                  })()}

                {showNextQueuePrompt &&
                  nextQueueItem &&
                  (() => {
                    const thumbUrl = deriveFallbackQueueThumbnailUrl(nextQueueItem);
                    const thumbFailKey = thumbUrl
                      ? `${queuePromptKey}|${thumbUrl}`
                      : queuePromptKey;
                    const showThumb =
                      Boolean(thumbUrl) && failedNextQueueThumbKey !== thumbFailKey;
                    const progressPct =
                      autoPlayNextQueueEnabled && nextQueueCountdownSec !== null
                        ? Math.max(
                            0,
                            Math.min(
                              100,
                              Math.round(
                                (nextQueueCountdownSec / NEXT_EPISODE_COUNTDOWN_SEC) * 100,
                              ),
                            ),
                          )
                        : 0;
                    return (
                      <div className="pointer-events-auto w-[296px] max-w-[calc(100vw-1.5rem)] cursor-pointer overflow-hidden rounded-2xl border border-white/15 bg-zinc-950/92 p-2.5 shadow-2xl backdrop-blur-xl sm:w-[352px] sm:p-3">
                        <div className="flex items-start gap-2.5 sm:gap-3">
                          {showThumb && thumbUrl && (
                            <div className="h-9 w-16 shrink-0 overflow-hidden rounded-lg border border-white/10 bg-zinc-900 sm:h-11 sm:w-20">
                              <img
                                src={thumbUrl}
                                alt={formatQueueItemTitle(nextQueueItem)}
                                referrerPolicy="no-referrer"
                                onError={() => setFailedNextQueueThumbKey(thumbFailKey)}
                                className="h-full w-full object-cover"
                              />
                            </div>
                          )}
                          <div className="min-w-0 flex-1">
                            <div className="flex items-center justify-between gap-2 text-[10px] font-semibold uppercase tracking-wider">
                              <span className="text-cyan-300">UP NEXT IN QUEUE</span>
                              {autoPlayNextQueueEnabled && nextQueueCountdownSec !== null && (
                                <span className="font-mono text-zinc-300">
                                  {countdownPaused
                                    ? `Paused (${nextQueueCountdownSec}s)`
                                    : `in ${nextQueueCountdownSec}s`}
                                </span>
                              )}
                            </div>
                            <div className="mt-0.5 truncate text-xs font-semibold text-zinc-100">
                              {formatQueueItemTitle(nextQueueItem)}
                            </div>
                          </div>
                        </div>

                        {autoPlayNextQueueEnabled && nextQueueCountdownSec !== null && (
                          <div className="mt-2 h-1 w-full overflow-hidden rounded-full bg-white/10 sm:mt-2.5">
                            <div
                              className="h-full rounded-full bg-cyan-400 transition-all duration-500"
                              style={{ width: `${progressPct}%` }}
                            />
                          </div>
                        )}

                        <div className="mt-2 flex items-center gap-2 sm:mt-2.5">
                          <button
                            type="button"
                            disabled={nextQueueLoading}
                            onClick={(e) => {
                              e.currentTarget.blur();
                              void handleNextQueueItem();
                            }}
                            className="flex flex-1 cursor-pointer items-center justify-center gap-1.5 rounded-xl bg-white px-3 py-1.5 text-xs font-bold text-zinc-950 shadow transition-colors hover:bg-cyan-200 disabled:opacity-60"
                          >
                            {nextQueueLoading ? (
                              <Loader2 className="h-3.5 w-3.5 animate-spin" />
                            ) : (
                              <SkipForward className="h-3.5 w-3.5 fill-current" />
                            )}
                            <span>Skip to Next</span>
                            <span className="hidden rounded bg-zinc-900/15 px-1.5 py-0.5 font-mono text-[9px] font-semibold text-zinc-800 sm:inline-block">
                              Enter
                            </span>
                          </button>
                          <button
                            type="button"
                            onClick={(e) => {
                              e.currentTarget.blur();
                              handleDismissNextQueue();
                            }}
                            className="cursor-pointer rounded-xl border border-white/15 bg-white/8 px-3 py-1.5 text-[11px] font-medium text-zinc-200 transition-colors hover:bg-white/15 hover:text-white"
                          >
                            Dismiss
                          </button>
                        </div>
                      </div>
                    );
                  })()}

                {showNextEpisodePrompt &&
                  nextStremioEpisode &&
                  (() => {
                    const sPad = String(nextStremioEpisode.season).padStart(2, '0');
                    const ePad = String(nextStremioEpisode.episode).padStart(2, '0');
                    const showThumb =
                      Boolean(nextEpisodeThumbUrl) && failedNextThumbKey !== episodeKey;
                    const progressPct =
                      autoPlayNextEnabled && nextEpisodeCountdownSec !== null
                        ? Math.max(
                            0,
                            Math.min(
                              100,
                              Math.round(
                                (nextEpisodeCountdownSec / NEXT_EPISODE_COUNTDOWN_SEC) * 100,
                              ),
                            ),
                          )
                        : 0;
                    return (
                      <div className="pointer-events-auto w-[296px] max-w-[calc(100vw-1.5rem)] cursor-pointer overflow-hidden rounded-2xl border border-white/15 bg-zinc-950/92 p-2.5 shadow-2xl backdrop-blur-xl sm:w-[352px] sm:p-3">
                        <div className="flex items-start gap-2.5 sm:gap-3">
                          {showThumb && nextEpisodeThumbUrl && (
                            <div className="hidden h-14 w-24 shrink-0 overflow-hidden rounded-lg border border-white/10 bg-zinc-900 sm:block">
                              <img
                                src={nextEpisodeThumbUrl}
                                alt={nextStremioEpisode.title}
                                onError={() => setFailedNextThumbKey(episodeKey)}
                                className="h-full w-full object-cover"
                              />
                            </div>
                          )}
                          <div className="min-w-0 flex-1">
                            <div className="flex items-center justify-between gap-2 text-[10px] font-semibold uppercase tracking-wider">
                              <span className="text-cyan-300">
                                Up Next · S{sPad}E{ePad}
                              </span>
                              {autoPlayNextEnabled && nextEpisodeCountdownSec !== null && (
                                <span className="font-mono text-zinc-300">
                                  {countdownPaused
                                    ? `Paused (${nextEpisodeCountdownSec}s)`
                                    : `in ${nextEpisodeCountdownSec}s`}
                                </span>
                              )}
                            </div>
                            <div className="mt-0.5 truncate text-xs font-semibold text-zinc-100">
                              {nextStremioEpisode.title}
                            </div>
                            {stremioContext?.seriesTitle && (
                              <div className="truncate text-[10px] text-zinc-400">
                                {stremioContext.seriesTitle}
                              </div>
                            )}
                          </div>
                        </div>

                        {autoPlayNextEnabled && nextEpisodeCountdownSec !== null && (
                          <div className="mt-2 h-1 w-full overflow-hidden rounded-full bg-white/10 sm:mt-2.5">
                            <div
                              className="h-full rounded-full bg-cyan-400 transition-all duration-500"
                              style={{ width: `${progressPct}%` }}
                            />
                          </div>
                        )}

                        <div className="mt-2 flex items-center gap-2 sm:mt-2.5">
                          <button
                            type="button"
                            disabled={nextEpisodeLoading}
                            onClick={(e) => {
                              e.currentTarget.blur();
                              void handleNextEpisode();
                            }}
                            className="flex flex-1 cursor-pointer items-center justify-center gap-1.5 rounded-xl bg-white px-3 py-1.5 text-xs font-bold text-zinc-950 shadow transition-colors hover:bg-cyan-200 disabled:opacity-60"
                          >
                            {nextEpisodeLoading ? (
                              <Loader2 className="h-3.5 w-3.5 animate-spin" />
                            ) : (
                              <SkipForward className="h-3.5 w-3.5 fill-current" />
                            )}
                            <span>Next Episode</span>
                            <span className="hidden rounded bg-zinc-900/15 px-1.5 py-0.5 font-mono text-[9px] font-semibold text-zinc-800 sm:inline-block">
                              Enter
                            </span>
                          </button>
                          <button
                            type="button"
                            onClick={(e) => {
                              e.currentTarget.blur();
                              handleDismissNextEpisode();
                            }}
                            className="cursor-pointer rounded-xl border border-white/15 bg-white/8 px-3 py-1.5 text-[11px] font-medium text-zinc-200 transition-colors hover:bg-white/15 hover:text-white"
                          >
                            Watch Credits
                          </button>
                        </div>
                      </div>
                    );
                  })()}
              </div>
            )}
          </div>
        )}

        {/* Frosted-Glass Two-Row Bottom Control Pill */}
        <div
          className={`absolute inset-x-0 bottom-0 z-30 px-2 pb-1.5 pt-0 transition-opacity duration-300 sm:px-2.5 sm:pb-2 [@media(max-height:240px)]:px-1.5 [@media(max-height:240px)]:pb-1 ${
            showBottomBar
              ? 'opacity-100'
              : 'pointer-events-none opacity-0'
          }`}
        >
          <div
            data-hud-control="true"
            onPointerEnter={() => setHoveringControls(true)}
            onPointerLeave={() => setHoveringControls(false)}
            className="mx-auto flex w-full flex-col rounded-2xl border border-white/12 bg-zinc-950/80 px-2.5 pt-0.5 pb-1.5 shadow-[0_12px_40px_rgba(0,0,0,0.65)] backdrop-blur-xl sm:px-3 [@media(max-height:240px)]:rounded-xl [@media(max-height:240px)]:px-2 [@media(max-height:240px)]:py-0.5"
          >
            {/* Row 1: Full-width Timeline Scrubber */}
            <div className="w-full [@media(max-height:240px)]:-mt-0.5 [@media(max-height:240px)]:-mb-1">
              <TimelineScrubber
                timePosSec={state.timePosSec}
                durationSec={state.durationSec}
                bufferedSec={state.bufferedSec}
                isLive={state.isLive}
                isRemoteStream={isRemoteStream}
                chapters={state.chapters}
                skipSegments={state.skipSegments}
                onSeek={(sec) => void bridge.seek(sec, false)}
                onSkipSegmentClick={(seg: SkipSegment) =>
                  void bridge.triggerSkipSegment(seg)
                }
              />
            </div>

            {/* Row 2: Transport & Time (left) | Badges, Volume, Opacity, Inspector (right) */}
            <div className="flex items-center justify-between gap-2 [@media(max-height:240px)]:gap-1.5">
              {/* Left cluster */}
              <div className="flex min-w-0 items-center gap-1.5 [@media(max-height:240px)]:gap-1">
                {/* Play / Pause */}
                <button
                  type="button"
                  aria-label={state.paused ? 'Play' : 'Pause'}
                  onClick={(e) => {
                    e.currentTarget.blur();
                    void bridge.togglePause();
                  }}
                  className="flex h-7 w-7 shrink-0 items-center justify-center rounded-full bg-cyan-400 text-zinc-950 shadow hover:bg-cyan-300 [@media(max-height:240px)]:h-6 [@media(max-height:240px)]:w-6"
                >
                  {state.paused ? (
                    <Play className="h-3.5 w-3.5 translate-x-[0.5px] fill-current [@media(max-height:240px)]:h-3 [@media(max-height:240px)]:w-3" />
                  ) : (
                    <Pause className="h-3.5 w-3.5 fill-current [@media(max-height:240px)]:h-3 [@media(max-height:240px)]:w-3" />
                  )}
                </button>

                {/* Skip to Next Video (Queue priority > Stremio Series) */}
                {nextQueueItem ? (
                  <button
                    type="button"
                    disabled={nextQueueLoading}
                    aria-label="Skip to Next Video"
                    title={`Next in Queue: ${formatQueueItemTitle(nextQueueItem)}`}
                    onClick={(e) => {
                      e.currentTarget.blur();
                      void handleNextQueueItem();
                    }}
                    className="flex h-7 w-7 shrink-0 items-center justify-center rounded-full border border-white/15 bg-white/8 text-zinc-100 transition-colors hover:border-cyan-400/50 hover:bg-cyan-500/25 hover:text-cyan-100 disabled:opacity-50 [@media(max-height:240px)]:h-6 [@media(max-height:240px)]:w-6"
                  >
                    <SkipForward className="h-3.5 w-3.5 fill-current [@media(max-height:240px)]:h-3 [@media(max-height:240px)]:w-3" />
                  </button>
                ) : isStremioSeries && nextStremioEpisode ? (
                  <button
                    type="button"
                    disabled={nextEpisodeLoading}
                    aria-label="Next Episode"
                    title={`Next Episode: S${String(nextStremioEpisode.season).padStart(2, '0')}E${String(nextStremioEpisode.episode).padStart(2, '0')} — ${nextStremioEpisode.title}`}
                    onClick={(e) => {
                      e.currentTarget.blur();
                      void handleNextEpisode();
                    }}
                    className="flex h-7 w-7 shrink-0 items-center justify-center rounded-full border border-white/15 bg-white/8 text-zinc-100 transition-colors hover:border-cyan-400/50 hover:bg-cyan-500/25 hover:text-cyan-100 disabled:opacity-50 [@media(max-height:240px)]:h-6 [@media(max-height:240px)]:w-6"
                  >
                    <SkipForward className="h-3.5 w-3.5 fill-current [@media(max-height:240px)]:h-3 [@media(max-height:240px)]:w-3" />
                  </button>
                ) : null}

                {/* Time / Duration or LIVE */}
                {state.isLive ? (
                  <div className="flex min-w-0 items-center gap-1.5">
                    <span className="truncate font-mono text-[10px] tabular-nums text-zinc-300">
                      {formatTimestamp(state.timePosSec)}
                    </span>
                    <button
                      type="button"
                      title={
                        state.durationSec > 0 ? 'Jump to live edge' : 'Live stream'
                      }
                      onClick={() => {
                        if (state.durationSec > 0) {
                          void bridge.seek(state.durationSec, false);
                        }
                      }}
                      className="flex shrink-0 items-center gap-1 rounded-full border border-rose-500/45 bg-rose-500/20 px-2 py-0.5 text-[10px] font-bold uppercase tracking-wider text-rose-200 [@media(max-height:240px)]:px-1.5 [@media(max-height:240px)]:text-[9px]"
                    >
                      <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-rose-400" />
                      LIVE
                    </button>
                  </div>
                ) : (
                  <div className="flex min-w-0 items-baseline gap-1 font-mono text-[10px] tabular-nums [@media(max-height:240px)]:text-[9.5px]">
                    <span className="shrink-0 text-zinc-200">
                      {formatTimestamp(state.timePosSec)}
                    </span>
                    <span className="truncate text-zinc-500">
                      / {formatTimestamp(state.durationSec)}
                    </span>
                  </div>
                )}
              </div>

              {/* Right cluster */}
              <div className="flex shrink-0 items-center gap-1.5 [@media(max-height:240px)]:gap-1">
                {/* Silence-Skip Active Pulse Badge */}
                {mods.silenceSkip.enabled && (
                  <button
                    type="button"
                    title="Smart Silence Skipper active"
                    onClick={() =>
                      void bridge.setModifiers({
                        silenceSkip: { enabled: false },
                      })
                    }
                    className={`flex shrink-0 items-center gap-1 rounded-full border px-1.5 py-0.5 text-[10px] font-semibold sm:px-2 ${
                      state.silenceActive
                        ? 'border-emerald-400/60 bg-emerald-400/20 text-emerald-200'
                        : 'border-emerald-500/25 bg-emerald-500/10 text-emerald-300'
                    }`}
                  >
                    <span
                      className={`h-1.5 w-1.5 rounded-full bg-emerald-400 ${
                        state.silenceActive ? 'animate-ping' : ''
                      }`}
                    />
                    <span className="hidden sm:inline">Silence</span>
                  </button>
                )}

                {/* Hold-to-Boost Badge */}
                {state.holdBoostActive && (
                  <span
                    title="Hold-to-Boost active"
                    className="flex shrink-0 items-center gap-1 rounded-full border border-amber-400/50 bg-amber-400/20 px-1.5 py-0.5 text-[10px] font-semibold text-amber-200 sm:px-2"
                  >
                    <Zap className="h-3 w-3 fill-current" />
                    <span className="hidden sm:inline">Boost</span>
                  </span>
                )}

                {/* Volume Mute + Dynamic Piecewise Volume Slider */}
                <div className="flex shrink-0 items-center gap-0.5">
                  <button
                    type="button"
                    title={
                      mods.audio.volume === 0
                        ? 'Unmute'
                        : `Mute (Volume: ${Math.round(mods.audio.volume)}%)`
                    }
                    aria-label="Toggle Mute"
                    onClick={() => void bridge.toggleMute()}
                    className="rounded-full p-1 text-zinc-300 hover:bg-white/10 hover:text-white [@media(max-height:240px)]:p-0.5"
                  >
                    {mods.audio.volume === 0 ? (
                      <VolumeX className="h-3.5 w-3.5 text-rose-300" />
                    ) : (
                      <Volume2 className="h-3.5 w-3.5" />
                    )}
                  </button>
                  <VolumeSlider
                    volume={mods.audio.volume}
                    min={VOLUME_MIN}
                    max={VOLUME_MAX}
                    onChange={(volume) =>
                      void bridge.setModifiers({
                        audio: { volume },
                      })
                    }
                  />
                </div>

                {/* Opacity Control: inline slider at md+, compact popover below md */}
                <div
                  title={`Overlay Opacity: ${Math.round(state.opacity * 100)}%`}
                  className="hidden shrink-0 items-center gap-1.5 md:flex"
                >
                  <span className="font-mono text-[10px] text-zinc-400">
                    {Math.round(state.opacity * 100)}%
                  </span>
                  <input
                    type="range"
                    aria-label="Overlay Opacity"
                    min={OPACITY_MIN}
                    max={OPACITY_MAX}
                    step={0.01}
                    value={state.opacity}
                    onChange={(e) => void bridge.setOpacity(Number(e.target.value))}
                    className="fp-slider w-14"
                  />
                </div>
                <div ref={opacityPopoverRef} className="relative shrink-0 md:hidden">
                  <button
                    type="button"
                    aria-label="Adjust Overlay Opacity"
                    aria-expanded={opacityPopoverOpen}
                    title={`Opacity: ${Math.round(state.opacity * 100)}%`}
                    onClick={() => setOpacityPopoverOpen((prev) => !prev)}
                    className={`flex items-center gap-0.5 rounded-full border px-1.5 py-1 text-[9.5px] font-mono transition-colors [@media(max-height:240px)]:py-0.5 ${
                      opacityPopoverOpen || state.opacity < 0.99
                        ? 'border-cyan-400/50 bg-cyan-400/20 text-cyan-200'
                        : 'border-white/10 bg-white/5 text-zinc-300 hover:bg-white/12 hover:text-white'
                    }`}
                  >
                    <SunMedium className="h-3 w-3" />
                    <span className="hidden [@media(min-width:420px)]:inline">
                      {Math.round(state.opacity * 100)}%
                    </span>
                  </button>
                  {opacityPopoverOpen && (
                    <div
                      data-hud-control="true"
                      className="absolute right-0 bottom-9 z-40 w-44 space-y-2 rounded-xl border border-white/15 bg-zinc-950/95 p-2.5 shadow-2xl backdrop-blur-xl"
                    >
                      <div className="flex items-center justify-between text-[10.5px]">
                        <span className="font-medium text-zinc-200">Opacity</span>
                        <span className="font-mono text-cyan-300">
                          {Math.round(state.opacity * 100)}%
                        </span>
                      </div>
                      <input
                        type="range"
                        aria-label="Overlay Opacity Popover"
                        min={OPACITY_MIN}
                        max={OPACITY_MAX}
                        step={0.01}
                        value={state.opacity}
                        onChange={(e) => void bridge.setOpacity(Number(e.target.value))}
                        className="fp-slider w-full"
                      />
                      <div className="grid grid-cols-5 gap-1">
                        {([1, 0.75, 0.5, 0.3, 0.15] as const).map((level) => {
                          const pct = Math.round(level * 100);
                          const active = Math.abs(state.opacity - level) < 0.015;
                          return (
                            <button
                              key={pct}
                              type="button"
                              onClick={() => void bridge.setOpacity(level)}
                              className={`rounded border py-0.5 font-mono text-[9px] ${
                                active
                                  ? 'border-cyan-400/50 bg-cyan-400/20 text-cyan-100'
                                  : 'border-white/10 bg-white/5 text-zinc-300 hover:bg-white/10'
                              }`}
                            >
                              {pct}
                            </button>
                          );
                        })}
                      </div>
                      {state.screenShareMode && (
                        <p className="text-[9px] leading-tight text-amber-300">
                          Bypassed while Screen Share Mode is active.
                        </p>
                      )}
                    </div>
                  )}
                </div>

                {/* Inspector Popover Toggle */}
                <button
                  type="button"
                  title="Toggle Inspector Popover"
                  aria-label="Toggle Inspector Popover"
                  onClick={() => void bridge.toggleInspector()}
                  className={`shrink-0 rounded-full border p-1.5 transition-colors [@media(max-height:240px)]:p-1 ${
                    inspectorOpen
                      ? 'border-cyan-400/50 bg-cyan-400/20 text-cyan-200'
                      : 'border-white/10 bg-white/5 text-zinc-300 hover:bg-white/12 hover:text-white'
                  }`}
                >
                  <Sliders className="h-3.5 w-3.5 [@media(max-height:240px)]:h-3 [@media(max-height:240px)]:w-3" />
                </button>
              </div>
            </div>
          </div>
        </div>
      </EdgeGestureZone>

      {/* Short Right-Click Context Menu */}
      {contextMenu && (
        <div
          data-hud-control="true"
          className="fixed z-40 min-w-[185px] rounded-xl border border-white/15 bg-zinc-950/95 p-1 text-xs shadow-2xl backdrop-blur-xl"
          style={{
            left: Math.min(contextMenu.x, Math.max(8, window.innerWidth - 200)),
            top: Math.min(contextMenu.y, Math.max(8, window.innerHeight - 230)),
          }}
        >
          <button
            type="button"
            onClick={() => {
              setContextMenu(null);
              void bridge.togglePause();
            }}
            className="flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left text-zinc-200 hover:bg-white/10"
          >
            <span>{state.paused ? 'Play' : 'Pause'}</span>
            <kbd className="text-[10px] text-zinc-500">Space</kbd>
          </button>
          <button
            type="button"
            onClick={() => {
              setContextMenu(null);
              void bridge.autoBlackBarCrop();
            }}
            className="flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left text-zinc-200 hover:bg-white/10"
          >
            <span>Auto Black-Bar Crop</span>
          </button>
          <button
            type="button"
            onClick={() => {
              setContextMenu(null);
              void bridge.setModifiers({
                silenceSkip: { enabled: !mods.silenceSkip.enabled },
              });
            }}
            className="flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left text-zinc-200 hover:bg-white/10"
          >
            <span>
              {mods.silenceSkip.enabled ? 'Disable Silence Skip' : 'Enable Silence Skip'}
            </span>
          </button>
          <button
            type="button"
            onClick={() => {
              setContextMenu(null);
              openCommandPalette(true);
            }}
            className="flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left text-zinc-200 hover:bg-white/10"
          >
            <span>Command Palette…</span>
            <kbd className="text-[10px] text-zinc-500">{primaryMod}+K</kbd>
          </button>
          <button
            type="button"
            onClick={() => {
              setContextMenu(null);
              void bridge.toggleInspector(true);
            }}
            className="flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left text-zinc-200 hover:bg-white/10"
          >
            <span>Open Inspector</span>
            <kbd className="text-[10px] text-zinc-500">I</kbd>
          </button>
          <div className="my-1 h-px bg-white/10" />
          <button
            type="button"
            onClick={() => {
              setContextMenu(null);
              void bridge.closeOverlayWindow();
            }}
            className="flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left text-rose-300 hover:bg-rose-500/15"
          >
            <span>Close Player</span>
          </button>
        </div>
      )}

      {/* Ctrl+K Fuzzy Command Palette (lazy chunk, stays mounted after first open) */}
      {paletteMounted && (
        <Suspense fallback={null}>
          <CommandPalette
            open={paletteOpen}
            commands={commands}
            onClose={() => openCommandPalette(false)}
            onSubmitOpenUrl={(url) =>
              bridge
                .openMedia({ url, sourceOrigin: 'command-palette' }, true)
                .catch(() => undefined)
            }
            onSubmitJoinRoom={(inviteOrCode) => {
              onOpenInspectorTab?.('sync');
              void bridge.toggleInspector(true, 'sync');
              return bridge
                .joinWatchTogetherRoom({ inviteOrCode })
                .then(() => undefined)
                .catch((err) => {
                  showNoticeToast(
                    `Room error: ${err instanceof Error ? err.message : String(err)}`,
                  );
                });
            }}
          />
        </Suspense>
      )}

      <DropZoneOverlay
        visible={dropOverlay.visible}
        subtitleCount={dropOverlay.subtitleCount}
        mediaCount={dropOverlay.mediaCount}
        mediaIdle={state.idle}
        activeZone={dropOverlay.activeZone}
      />
    </div>
  );
}
