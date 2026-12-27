import type {
  AspectRatioPreset,
  ContextProfile,
  EqBandsDb,
  GameProcessInfo,
  PlaybackState,
  ShaderPreset,
  SleepTimerMode,
  WindowMode,
} from '@floatplay/protocol';
import { EQ_PRESETS, type EqPresetId } from './inspector.ts';
import { formatTimestamp } from './timeline.ts';

export type CommandCategory =
  | 'playback'
  | 'modifiers'
  | 'transform'
  | 'shaders'
  | 'audio'
  | 'subtitles'
  | 'chapters'
  | 'queue'
  | 'room'
  | 'window';

export interface PaletteCommand {
  id: string;
  title: string;
  subtitle?: string;
  category: CommandCategory;
  shortcut?: string;
  keywords: string[];
  active?: boolean;
  disabled?: boolean;
  promptKind?: 'openUrl' | 'joinRoom';
  run: () => void | Promise<void>;
}

export interface CommandHandlers {
  togglePause: () => void | Promise<void>;
  seekRelative: (deltaSec: number) => void | Promise<void>;
  seekAbsolute: (timeSec: number) => void | Promise<void>;
  frameStep: (direction: 'forward' | 'backward') => void | Promise<void>;
  closeMedia: () => void | Promise<void>;
  setSpeed: (speed: number) => void | Promise<void>;
  toggleSilenceSkip: () => void | Promise<void>;
  autoCrop: () => void | Promise<void>;
  clearCrop: () => void | Promise<void>;
  setAspectRatio: (preset: AspectRatioPreset) => void | Promise<void>;
  rotate90: () => void | Promise<void>;
  toggleFlipH: () => void | Promise<void>;
  toggleFlipV: () => void | Promise<void>;
  resetZoomPan: () => void | Promise<void>;
  setShaderPreset: (preset: ShaderPreset) => void | Promise<void>;
  resetModifiers: () => void | Promise<void>;
  toggleMute: () => void | Promise<void>;
  setWindowMode: (mode: WindowMode) => void | Promise<void>;
  toggleInspector: () => void | Promise<void>;
  toggleAlwaysOnTop: () => void | Promise<void>;
  openGamePicker: () => void | Promise<void>;
  attachToGame: (pid: number) => void | Promise<void>;
  detachFromGame: () => void | Promise<void>;
  // v0.8 optional hooks
  toggleNightMode?: () => void | Promise<void>;
  setEqPreset?: (presetId: EqPresetId, bands: EqBandsDb) => void | Promise<void>;
  adjustAudioDelay?: (deltaMs: number) => void | Promise<void>;
  togglePipSubAutoScale?: () => void | Promise<void>;
  clearSecondarySubtitle?: () => void | Promise<void>;
  openInspectorTab?: (tab: 'audio' | 'tracks' | 'queue' | 'sync' | 'speed') => void | Promise<void>;
  playNextInQueue?: () => void | Promise<void>;
  clearQueue?: () => void | Promise<void>;
  startSleepTimer?: (mode: SleepTimerMode, durationSec?: number) => void | Promise<void>;
  cancelSleepTimer?: () => void | Promise<void>;
  applyProfile?: (profileId: string | null) => void | Promise<void>;
  createWatchTogetherRoom?: () => void | Promise<void>;
  leaveWatchTogetherRoom?: () => void | Promise<void>;
}

export interface CommandExtraContext {
  queueCount?: number;
  sleepTimerActive?: boolean;
  watchTogetherConnected?: boolean;
  profiles?: readonly ContextProfile[];
  activeProfileId?: string | null;
}

/**
 * Computes a deterministic fuzzy match score for `query` inside `target`.
 * Returns `-1` when characters do not match in order.
 */
export function fuzzyMatchScore(query: string, target: string): number {
  const q = query.trim().toLowerCase();
  if (q.length === 0) {
    return 1;
  }

  const t = target.toLowerCase();
  const exactIdx = t.indexOf(q);
  if (exactIdx !== -1) {
    const startBonus = exactIdx === 0 ? 120 : t[exactIdx - 1] === ' ' ? 90 : 50;
    return 200 + startBonus - exactIdx * 2 - (t.length - q.length) * 0.1;
  }

  let qi = 0;
  let score = 0;
  let consecutive = 0;
  let prevMatchIdx = -2;

  for (let ti = 0; ti < t.length && qi < q.length; ti += 1) {
    if (t[ti] === q[qi]) {
      if (ti === prevMatchIdx + 1) {
        consecutive += 1;
        score += 18 + consecutive * 6;
      } else {
        consecutive = 0;
        score += 8;
      }
      if (ti === 0 || t[ti - 1] === ' ' || t[ti - 1] === ':' || t[ti - 1] === '-') {
        score += 20;
      }
      prevMatchIdx = ti;
      qi += 1;
    }
  }

  if (qi < q.length) {
    return -1;
  }

  return score - (t.length - q.length) * 0.05;
}

/**
 * Filters and ranks palette commands against a search string using title, subtitle,
 * category, and keyword aliases.
 */
export function filterAndRankCommands<T extends PaletteCommand>(
  commands: readonly T[],
  query: string,
): T[] {
  const q = query.trim();
  if (q.length === 0) {
    return [...commands];
  }

  const scored: Array<{ cmd: T; score: number; index: number }> = [];
  commands.forEach((cmd, index) => {
    const titleScore = fuzzyMatchScore(q, cmd.title) * 1.4;
    const subScore = cmd.subtitle ? fuzzyMatchScore(q, cmd.subtitle) : -1;
    const catScore = fuzzyMatchScore(q, cmd.category) * 0.8;
    let kwBest = -1;
    for (const kw of cmd.keywords) {
      const s = fuzzyMatchScore(q, kw);
      if (s > kwBest) kwBest = s;
    }

    const best = Math.max(titleScore, subScore, catScore, kwBest);
    if (best > 0) {
      scored.push({ cmd, score: best, index });
    }
  });

  scored.sort((a, b) => {
    if (b.score !== a.score) {
      return b.score - a.score;
    }
    return a.index - b.index;
  });

  return scored.map((entry) => entry.cmd);
}

export function buildDefaultCommandList(
  handlers: CommandHandlers,
  state: PlaybackState,
  games: readonly GameProcessInfo[],
  extra?: CommandExtraContext,
): PaletteCommand[] {
  const mods = state.modifiers;

  const baseCommands: PaletteCommand[] = [
    // Playback
    {
      id: 'playback.toggle-pause',
      title: state.paused ? 'Resume Playback' : 'Pause Playback',
      category: 'playback',
      shortcut: 'Space',
      keywords: ['play', 'pause', 'resume', 'toggle'],
      run: () => handlers.togglePause(),
    },
    {
      id: 'playback.open-url',
      title: 'Open Media URL…',
      subtitle: 'Stream HTTP, HLS, DASH, Stremio, or YouTube URL',
      category: 'playback',
      keywords: ['open', 'load', 'url', 'stream', 'youtube', 'stremio'],
      promptKind: 'openUrl',
      run: () => undefined,
    },
    {
      id: 'playback.seek-back-10',
      title: 'Seek Backward 10s',
      category: 'playback',
      shortcut: '←',
      keywords: ['rewind', 'back', 'seek'],
      run: () => handlers.seekRelative(-10),
    },
    {
      id: 'playback.seek-fwd-10',
      title: 'Seek Forward 10s',
      category: 'playback',
      shortcut: '→',
      keywords: ['forward', 'skip', 'seek'],
      run: () => handlers.seekRelative(10),
    },
    {
      id: 'playback.frame-prev',
      title: 'Frame Step Backward',
      category: 'playback',
      shortcut: ',',
      keywords: ['frame', 'step', 'previous', 'back'],
      run: () => handlers.frameStep('backward'),
    },
    {
      id: 'playback.frame-next',
      title: 'Frame Step Forward',
      category: 'playback',
      shortcut: '.',
      keywords: ['frame', 'step', 'next', 'forward'],
      run: () => handlers.frameStep('forward'),
    },
    {
      id: 'playback.close-media',
      title: 'Close Active Media',
      category: 'playback',
      keywords: ['stop', 'close', 'unload', 'clear'],
      run: () => handlers.closeMedia(),
    },

    // Modifiers: Speed, Silence Skip, A-B Loop
    ...[1.0, 1.25, 1.5, 2.0, 3.0].map((spd) => ({
      id: `modifiers.speed.${spd}`,
      title: `Set Speed ${spd.toFixed(2).replace(/\.00$/, '.0')}×`,
      category: 'modifiers' as const,
      active: Math.abs(mods.speed - spd) < 0.01,
      keywords: ['speed', 'rate', 'tempo', `${spd}x`],
      run: () => handlers.setSpeed(spd),
    })),
    {
      id: 'modifiers.silence-skip',
      title: mods.silenceSkip.enabled
        ? 'Disable Smart Silence Skipper'
        : 'Enable Smart Silence Skipper',
      subtitle: `${mods.silenceSkip.thresholdDb} dB · ${mods.silenceSkip.skipSpeed}×`,
      category: 'modifiers',
      active: mods.silenceSkip.enabled,
      keywords: ['silence', 'skipper', 'silencedetect', 'lecture', 'podcast'],
      run: () => handlers.toggleSilenceSkip(),
    },

    // Transform & Crop
    {
      id: 'transform.auto-crop',
      title: 'Auto Black-Bar Crop',
      subtitle: 'Detect letterbox/pillarbox bars automatically',
      category: 'transform',
      active: mods.crop === 'auto',
      keywords: ['crop', 'black bar', 'letterbox', 'aspect', 'cropdetect'],
      run: () => handlers.autoCrop(),
    },
    {
      id: 'transform.clear-crop',
      title: 'Clear Crop',
      category: 'transform',
      keywords: ['crop', 'reset', 'uncrop'],
      run: () => handlers.clearCrop(),
    },
    ...(['auto', '16:9', '21:9', '4:3'] as const).map((ratio) => ({
      id: `transform.aspect.${ratio}`,
      title: `Aspect Ratio: ${ratio}`,
      category: 'transform' as const,
      active: (mods.aspectOverride ?? 'auto') === ratio,
      keywords: ['aspect', 'ratio', ratio],
      run: () => handlers.setAspectRatio(ratio),
    })),
    {
      id: 'transform.rotate-90',
      title: 'Rotate 90° Clockwise',
      subtitle: `Current: ${mods.rotateDeg}°`,
      category: 'transform',
      keywords: ['rotate', 'orientation', '90'],
      run: () => handlers.rotate90(),
    },
    {
      id: 'transform.flip-h',
      title: 'Flip Video Horizontally',
      category: 'transform',
      active: mods.flipH,
      keywords: ['flip', 'mirror', 'horizontal'],
      run: () => handlers.toggleFlipH(),
    },
    {
      id: 'transform.flip-v',
      title: 'Flip Video Vertically',
      category: 'transform',
      active: mods.flipV,
      keywords: ['flip', 'vertical', 'invert'],
      run: () => handlers.toggleFlipV(),
    },
    {
      id: 'transform.reset-zoom',
      title: 'Reset Zoom & Pan',
      category: 'transform',
      keywords: ['zoom', 'pan', 'reset', '100%'],
      run: () => handlers.resetZoomPan(),
    },

    // Shaders
    ...(
      [
        ['none', 'None (Bypass)'],
        ['anime4k-fast', 'Anime4K Fast'],
        ['anime4k-hq', 'Anime4K HQ'],
        ['fsr', 'AMD FidelityFX FSR'],
        ['fsrcnnx', 'FSRCNNX Upscaler'],
      ] as const
    ).map(([preset, label]) => ({
      id: `shaders.preset.${preset}`,
      title: `Shader: ${label}`,
      category: 'shaders' as const,
      active: mods.shaderPreset === preset,
      keywords: ['shader', 'glsl', 'upscale', preset, label.toLowerCase()],
      run: () => handlers.setShaderPreset(preset),
    })),
    {
      id: 'modifiers.reset-all',
      title: 'Reset All Video & Audio Modifiers',
      category: 'modifiers',
      keywords: ['reset', 'defaults', 'clear', 'modifiers'],
      run: () => handlers.resetModifiers(),
    },

    // Audio
    {
      id: 'audio.mute',
      title: mods.audio.volume === 0 ? 'Restore Volume (100%)' : 'Mute Audio',
      category: 'audio',
      shortcut: 'M',
      keywords: ['mute', 'volume', 'audio', 'sound'],
      run: () => handlers.toggleMute(),
    },
    ...(handlers.toggleNightMode
      ? [
          {
            id: 'audio.night-mode',
            title: mods.audio.nightMode
              ? 'Disable Night Mode (Loudness)'
              : 'Enable Night Mode (Loudness)',
            category: 'audio' as const,
            active: mods.audio.nightMode,
            keywords: ['night', 'mode', 'dynaudnorm', 'loudness', 'dialogue', 'audio'],
            run: () => handlers.toggleNightMode?.(),
          },
        ]
      : []),
    ...(handlers.setEqPreset
      ? EQ_PRESETS.map((preset) => ({
          id: `audio.eq.${preset.id}`,
          title: `Audio EQ: ${preset.label}`,
          category: 'audio' as const,
          keywords: ['eq', 'equalizer', 'audio', preset.id, preset.label.toLowerCase()],
          run: () => handlers.setEqPreset?.(preset.id, [...preset.bands] as EqBandsDb),
        }))
      : []),
    ...(handlers.adjustAudioDelay
      ? [
          {
            id: 'audio.delay.minus',
            title: 'Audio Delay -50 ms',
            subtitle: `Current: ${Math.round(mods.audio.delayMs)} ms`,
            category: 'audio' as const,
            keywords: ['audio', 'delay', 'sync', 'offset', 'earlier'],
            run: () => handlers.adjustAudioDelay?.(-50),
          },
          {
            id: 'audio.delay.plus',
            title: 'Audio Delay +50 ms',
            subtitle: `Current: ${Math.round(mods.audio.delayMs)} ms`,
            category: 'audio' as const,
            keywords: ['audio', 'delay', 'sync', 'offset', 'later'],
            run: () => handlers.adjustAudioDelay?.(50),
          },
        ]
      : []),

    // Subtitles
    ...(handlers.openInspectorTab
      ? [
          {
            id: 'subtitles.search-dialogue',
            title: 'Search Subtitle Dialogue…',
            subtitle: 'Find and jump straight to a spoken line',
            category: 'subtitles' as const,
            keywords: ['subtitle', 'dialogue', 'search', 'quote', 'find', 'line'],
            run: () => handlers.openInspectorTab?.('tracks'),
          },
        ]
      : []),
    ...(handlers.togglePipSubAutoScale
      ? [
          {
            id: 'subtitles.pip-auto-scale',
            title: (mods.subtitle?.autoScalePip ?? true)
              ? 'Disable PiP Subtitle Auto-Scale'
              : 'Enable PiP Subtitle Auto-Scale',
            category: 'subtitles' as const,
            active: mods.subtitle?.autoScalePip ?? true,
            keywords: ['subtitle', 'scale', 'pip', 'small', 'size'],
            run: () => handlers.togglePipSubAutoScale?.(),
          },
        ]
      : []),
    ...(handlers.clearSecondarySubtitle && state.secondarySubId != null
      ? [
          {
            id: 'subtitles.secondary-off',
            title: 'Turn Off Secondary Subtitle',
            category: 'subtitles' as const,
            keywords: ['dual', 'secondary', 'subtitle', 'off'],
            run: () => handlers.clearSecondarySubtitle?.(),
          },
        ]
      : []),

    // Chapters (dynamic jump list — also works at 320x180)
    ...state.chapters.map((ch) => ({
      id: `chapters.jump.${ch.index}`,
      title: `Chapter: ${ch.title || `Chapter ${ch.index + 1}`}`,
      subtitle: formatTimestamp(ch.startSec),
      category: 'chapters' as const,
      active:
        state.timePosSec >= ch.startSec &&
        (ch.endSec === undefined || state.timePosSec < ch.endSec),
      keywords: [
        'chapter',
        'jump',
        formatTimestamp(ch.startSec),
        (ch.title || '').toLowerCase(),
      ],
      run: () => handlers.seekAbsolute(ch.startSec),
    })),

    // Queue & Sleep Timer
    ...(handlers.openInspectorTab
      ? [
          {
            id: 'queue.open',
            title: 'Open Up-Next Queue & Sleep Timer',
            subtitle:
              extra?.queueCount && extra.queueCount > 0
                ? `${extra.queueCount} queued`
                : 'Manage queue, chapters, and sleep timer',
            category: 'queue' as const,
            keywords: ['queue', 'up next', 'playlist', 'sleep', 'timer', 'chapters'],
            run: () => handlers.openInspectorTab?.('queue'),
          },
        ]
      : []),
    ...(handlers.playNextInQueue
      ? [
          {
            id: 'queue.play-next',
            title: 'Play Next Item in Queue',
            category: 'queue' as const,
            keywords: ['queue', 'next', 'skip', 'playlist'],
            run: () => handlers.playNextInQueue?.(),
          },
        ]
      : []),
    ...(handlers.clearQueue && (extra?.queueCount ?? 0) > 0
      ? [
          {
            id: 'queue.clear',
            title: 'Clear Up-Next Queue',
            category: 'queue' as const,
            keywords: ['queue', 'clear', 'empty'],
            run: () => handlers.clearQueue?.(),
          },
        ]
      : []),
    ...(handlers.startSleepTimer
      ? [
          ...[15, 30, 45, 60].map((min) => ({
            id: `queue.sleep.${min}m`,
            title: `Sleep Timer: ${min} min`,
            subtitle: '15s smooth fade-out before pausing',
            category: 'queue' as const,
            keywords: ['sleep', 'timer', `${min}m`, `${min} min`, 'bedtime', 'fade'],
            run: () => handlers.startSleepTimer?.('countdown', min * 60),
          })),
          {
            id: 'queue.sleep.end-of-episode',
            title: 'Sleep Timer: Stop After Current Episode',
            category: 'queue' as const,
            keywords: ['sleep', 'stop', 'after', 'episode', 'end'],
            run: () => handlers.startSleepTimer?.('end_of_episode'),
          },
        ]
      : []),
    ...(handlers.cancelSleepTimer && extra?.sleepTimerActive
      ? [
          {
            id: 'queue.sleep.cancel',
            title: 'Cancel Sleep Timer',
            category: 'queue' as const,
            active: true,
            keywords: ['sleep', 'timer', 'cancel', 'stop', 'off'],
            run: () => handlers.cancelSleepTimer?.(),
          },
        ]
      : []),

    // Saved Context Profiles
    ...(handlers.applyProfile && extra?.profiles && extra.profiles.length > 0
      ? extra.profiles.map((prof) => ({
          id: `modifiers.profile.${prof.id}`,
          title: `Apply Profile: ${prof.name}`,
          subtitle: `${prof.keyType}: ${prof.key}`,
          category: 'modifiers' as const,
          active: extra.activeProfileId === prof.id,
          keywords: ['profile', 'preset', prof.name.toLowerCase(), prof.key.toLowerCase()],
          run: () => handlers.applyProfile?.(prof.id),
        }))
      : []),

    // Watch Together
    ...(handlers.createWatchTogetherRoom
      ? [
          {
            id: 'room.create',
            title: 'Create Watch-Together Room',
            subtitle: 'Sync playback with friends over LAN or custom relay',
            category: 'room' as const,
            keywords: ['watch', 'together', 'room', 'sync', 'party', 'friends', 'create', 'host'],
            run: () => handlers.createWatchTogetherRoom?.(),
          },
          {
            id: 'room.join',
            title: 'Join Watch-Together Room…',
            subtitle: 'Enter room code or floatplay://room?... invite link',
            category: 'room' as const,
            keywords: ['watch', 'together', 'room', 'join', 'invite', 'code'],
            promptKind: 'joinRoom' as const,
            run: () => undefined,
          },
        ]
      : []),
    ...(handlers.leaveWatchTogetherRoom && extra?.watchTogetherConnected
      ? [
          {
            id: 'room.leave',
            title: 'Leave Watch-Together Room',
            category: 'room' as const,
            active: true,
            keywords: ['watch', 'together', 'room', 'leave', 'disconnect'],
            run: () => handlers.leaveWatchTogetherRoom?.(),
          },
        ]
      : []),

    // Window & Game Attach
    {
      id: 'window.mode.overlay',
      title: 'Window Mode: Floating Overlay',
      category: 'window',
      active: state.windowMode === 'overlay',
      keywords: ['overlay', 'floating', 'pip', 'topmost', 'window'],
      run: () => handlers.setWindowMode('overlay'),
    },
    {
      id: 'window.mode.standard',
      title: 'Window Mode: Standard Window',
      category: 'window',
      active: state.windowMode === 'standard',
      keywords: ['standard', 'window', 'normal'],
      run: () => handlers.setWindowMode('standard'),
    },
    {
      id: 'window.mode.fullscreen',
      title: 'Window Mode: Fullscreen',
      category: 'window',
      shortcut: 'F',
      active: state.windowMode === 'fullscreen',
      keywords: ['fullscreen', 'window', 'maximize'],
      run: () => handlers.setWindowMode('fullscreen'),
    },
    {
      id: 'window.toggle-inspector',
      title: 'Toggle Inspector Popover',
      category: 'window',
      shortcut: 'I',
      keywords: ['inspector', 'popover', 'settings', 'eq', 'shaders'],
      run: () => handlers.toggleInspector(),
    },
    {
      id: 'window.toggle-pin',
      title: 'Toggle Always-on-Top Pin',
      category: 'window',
      keywords: ['pin', 'topmost', 'always on top'],
      run: () => handlers.toggleAlwaysOnTop(),
    },
    {
      id: 'window.game-picker',
      title: 'Attach to Fullscreen Game…',
      subtitle: 'Opt-in DX9/11/12/Vulkan hook (Ctrl+Shift+Space cursor toggle)',
      category: 'window',
      keywords: ['game', 'attach', 'hook', 'fullscreen', 'directx', 'vulkan'],
      run: () => handlers.openGamePicker(),
    },
  ];

  if (state.attachedGame) {
    baseCommands.push({
      id: 'window.game-detach',
      title: `Detach from Game (${state.attachedGame.exeName})`,
      category: 'window',
      active: true,
      keywords: ['detach', 'game', 'hook', 'unhook'],
      run: () => handlers.detachFromGame(),
    });
  }

  for (const game of games) {
    baseCommands.push({
      id: `window.attach.${game.pid}`,
      title: game.blockedByAntiCheat
        ? `Game Locked: ${game.exeName}`
        : `Attach to Game: ${game.exeName}`,
      subtitle: game.blockedByAntiCheat
        ? game.antiCheatReason ?? 'Blocked by anti-cheat guard'
        : `${game.windowTitle} · ${game.graphicsApi ?? 'unknown'}`,
      category: 'window',
      disabled: game.blockedByAntiCheat,
      keywords: ['attach', 'game', game.exeName.toLowerCase(), game.windowTitle.toLowerCase()],
      run: () => handlers.attachToGame(game.pid),
    });
  }

  return baseCommands;
}
