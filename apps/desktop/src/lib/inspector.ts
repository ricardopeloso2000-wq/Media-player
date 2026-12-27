import {
  DEFAULT_EQ_BANDS_DB,
  type CropRect,
  type EqBandsDb,
  type ShaderPreset,
} from '@floatplay/protocol';
import type { StremioAddonStream, StremioEpisodeItem } from './ipc.ts';

export type InspectorTabId =
  | 'speed'
  | 'transform'
  | 'color'
  | 'audio'
  | 'tracks'
  | 'queue'
  | 'sync'
  | 'overlay'
  | 'keys'
  | 'episodes'
  | 'players';

export type EqPresetId = 'flat' | 'vocal' | 'bass' | 'late_night' | 'cinema';

export interface EqPresetOption {
  id: EqPresetId;
  label: string;
  bands: EqBandsDb;
}

export const EQ_PRESETS: readonly EqPresetOption[] = [
  {
    id: 'flat',
    label: 'Flat',
    bands: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
  },
  {
    id: 'vocal',
    label: 'Voice Boost',
    bands: [-4, -3, -1, 2, 4, 5, 4, 2, 0, -1],
  },
  {
    id: 'bass',
    label: 'Bass Boost',
    bands: [7, 6, 4, 2, 0, 0, 0, 1, 2, 2],
  },
  {
    id: 'late_night',
    label: 'Late Night',
    bands: [-6, -4, -1, 2, 4, 4, 3, 1, -2, -4],
  },
  {
    id: 'cinema',
    label: 'Cinema',
    bands: [4, 3, 1, 0, -1, 1, 2, 3, 3, 2],
  },
];

export interface ShaderCardOption {
  id: ShaderPreset;
  name: string;
  subtitle: string;
  badge: string;
}

export const SHADER_CARDS: readonly ShaderCardOption[] = [
  {
    id: 'none',
    name: 'None',
    subtitle: 'Native mpv gpu-next output',
    badge: 'Bypass',
  },
  {
    id: 'anime4k-fast',
    name: 'Anime4K Fast',
    subtitle: 'Lightweight line-art restore',
    badge: 'Low GPU',
  },
  {
    id: 'anime4k-hq',
    name: 'Anime4K HQ',
    subtitle: 'CNN restore + perceptual upscale',
    badge: 'High',
  },
  {
    id: 'fsr',
    name: 'AMD FSR',
    subtitle: 'Edge-adaptive spatial scaling',
    badge: 'Sharp',
  },
  {
    id: 'fsrcnnx',
    name: 'FSRCNNX',
    subtitle: 'Neural 2× live-action detail',
    badge: 'Film',
  },
];

export function formatEqFrequencyLabel(hz: number): string {
  return hz >= 1000 ? `${hz / 1000}k` : `${hz}`;
}

export function getEqPresetBands(presetId: EqPresetId): EqBandsDb {
  const found = EQ_PRESETS.find((preset) => preset.id === presetId);
  const bands = found ? found.bands : DEFAULT_EQ_BANDS_DB;
  return [...bands] as EqBandsDb;
}

export function parseCropInputs(
  wRaw: string,
  hRaw: string,
  xRaw: string,
  yRaw: string,
): CropRect | null {
  const w = Number(wRaw);
  const h = Number(hRaw);
  const x = Number(xRaw);
  const y = Number(yRaw);
  if (
    !Number.isFinite(w) ||
    !Number.isFinite(h) ||
    !Number.isFinite(x) ||
    !Number.isFinite(y) ||
    w <= 0 ||
    h <= 0 ||
    x < 0 ||
    y < 0
  ) {
    return null;
  }
  return {
    w: Math.round(w),
    h: Math.round(h),
    x: Math.round(x),
    y: Math.round(y),
  };
}

export function stepDelayMs(
  currentMs: number,
  deltaMs: number,
  minMs: number,
  maxMs: number,
): number {
  const next = Math.round(currentMs + deltaMs);
  return Math.min(maxMs, Math.max(minMs, next));
}

export function formatDelayMs(ms: number): string {
  const rounded = Math.round(ms);
  if (rounded > 0) return `+${rounded} ms`;
  return `${rounded} ms`;
}

export function formatZoomMultiplier(log2Zoom: number): string {
  const scale = 2 ** (Number.isFinite(log2Zoom) ? log2Zoom : 0);
  return `${scale.toFixed(2)}×`;
}

export interface AddonStreamGroup {
  key: string;
  addonId: string;
  addonName: string;
  streams: StremioAddonStream[];
  directCount: number;
  p2pCount: number;
}

export function groupStreamsByAddon(
  streams: readonly StremioAddonStream[],
): AddonStreamGroup[] {
  const groups: AddonStreamGroup[] = [];
  const byKey = new Map<string, AddonStreamGroup>();

  for (const stream of streams) {
    const addonId = stream.addonId ?? '';
    const addonName = stream.addonName ?? '';
    const key = addonId || addonName;
    let group = byKey.get(key);
    if (!group) {
      group = {
        key,
        addonId,
        addonName: addonName || addonId || 'Unknown Addon',
        streams: [],
        directCount: 0,
        p2pCount: 0,
      };
      byKey.set(key, group);
      groups.push(group);
    }
    group.streams.push(stream);
    if (Boolean(stream.url?.trim())) {
      group.directCount += 1;
    } else {
      group.p2pCount += 1;
    }
  }

  return groups;
}

export function resolveTargetPlayerEpisode(
  episodes: readonly StremioEpisodeItem[],
  selectedEpisodeId: string | null,
  activeSeason?: number | null,
  activeEpisode?: number | null,
): StremioEpisodeItem | null {
  if (selectedEpisodeId) {
    const selected = episodes.find((ep) => ep.id === selectedEpisodeId);
    if (selected) return selected;
  }
  const current = episodes.find((ep) => ep.isCurrent);
  if (current) return current;
  if (activeSeason != null && activeEpisode != null) {
    const matchingActive = episodes.find(
      (ep) => ep.season === activeSeason && ep.episode === activeEpisode,
    );
    if (matchingActive) return matchingActive;
  }
  return episodes[0] ?? null;
}

export function resolveVisibleStremioTabs(
  stremioConnected: boolean,
  stremioContext: {
    mediaType?: 'series' | 'movie';
    episodes: readonly unknown[];
  } | null,
): { showEpisodesTab: boolean; showPlayersTab: boolean } {
  if (!stremioConnected || !stremioContext) {
    return { showEpisodesTab: false, showPlayersTab: false };
  }
  if (stremioContext.mediaType === 'movie') {
    return { showEpisodesTab: false, showPlayersTab: true };
  }
  return {
    showEpisodesTab: stremioContext.episodes.length > 0,
    showPlayersTab: true,
  };
}
