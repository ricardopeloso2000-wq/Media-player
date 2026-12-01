import {
  OPACITY_MAX,
  OPACITY_MIN,
  SPEED_MAX,
  SPEED_MIN,
  VOLUME_MAX,
  VOLUME_MIN,
} from '@floatplay/protocol';

export const LEFT_EDGE_RATIO = 0.12;
export const RIGHT_EDGE_RATIO = 0.12;
export const TOP_EDGE_RATIO = 0.15;
export const HOLD_BOOST_THRESHOLD_MS = 180;
export const DEFAULT_HOLD_BOOST_MULTIPLIER = 2.5;

export const SPEED_STEP = 0.05;
export const OPACITY_STEP = 0.05;
export const BRIGHTNESS_STEP = 5;
export const VOLUME_STEP = 5;
export const ZOOM_STEP = 0.12;

export type GestureZone = 'left' | 'right' | 'top' | 'center';
export type HoldSource = 'space' | 'right-click';

export interface ViewportRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface EdgeHitResult {
  zone: GestureZone;
  nx: number;
  ny: number;
}

export interface WheelGestureSnapshot {
  opacity: number;
  brightness: number;
  volume: number;
  speed: number;
  zoom: number;
  panX: number;
  panY: number;
}

export interface WheelGestureInput {
  clientX: number;
  clientY: number;
  rect: ViewportRect;
  deltaY: number;
  deltaX?: number;
  ctrlKey?: boolean;
  metaKey?: boolean;
  shiftKey?: boolean;
  current: WheelGestureSnapshot;
}

export type WheelGestureAction =
  | {
      type: 'zoom';
      zoom: number;
      panX: number;
      panY: number;
      nx: number;
      ny: number;
      label: string;
    }
  | {
      type: 'opacity';
      opacity: number;
      label: string;
    }
  | {
      type: 'brightness';
      brightness: number;
      label: string;
    }
  | {
      type: 'volume';
      volume: number;
      label: string;
    }
  | {
      type: 'speed';
      speed: number;
      label: string;
    };

export interface HoldBoostState {
  source: HoldSource | null;
  pressedAtMs: number | null;
  boostActive: boolean;
  baseSpeed: number;
  multiplier: number;
  x: number;
  y: number;
}

export type HoldReleaseOutcome =
  | { action: 'none'; nextState: HoldBoostState }
  | { action: 'togglePause'; nextState: HoldBoostState }
  | { action: 'openContextMenu'; x: number; y: number; nextState: HoldBoostState }
  | { action: 'releaseBoost'; restoreSpeed: number; nextState: HoldBoostState };

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function roundTo(value: number, decimals: number): number {
  const factor = 10 ** decimals;
  return Math.round(value * factor) / factor;
}

/**
 * Classifies a pointer coordinate against the overlay viewport into:
 * - Left 12% vertical edge (`left`)
 * - Right 12% vertical edge (`right`)
 * - Top 15% horizontal edge (`top`)
 * - Center (`center`)
 */
export function detectEdgeZone(
  clientX: number,
  clientY: number,
  rect: ViewportRect,
): EdgeHitResult {
  if (rect.width <= 0 || rect.height <= 0) {
    return { zone: 'center', nx: 0.5, ny: 0.5 };
  }

  const nx = clamp((clientX - rect.left) / rect.width, 0, 1);
  const ny = clamp((clientY - rect.top) / rect.height, 0, 1);

  if (nx <= LEFT_EDGE_RATIO) {
    return { zone: 'left', nx, ny };
  }
  if (nx >= 1 - RIGHT_EDGE_RATIO) {
    return { zone: 'right', nx, ny };
  }
  if (ny <= TOP_EDGE_RATIO) {
    return { zone: 'top', nx, ny };
  }
  return { zone: 'center', nx, ny };
}

/**
 * Computes cursor-focal `libmpv` log2 zoom and normalized pan `(panX, panY)`
 * so the video pixel directly under `(normX, normY)` stays pinned during zoom.
 */
export function computeCursorFocalZoomPan(
  currentZoom: number,
  currentPanX: number,
  currentPanY: number,
  newZoom: number,
  normX: number,
  normY: number,
): { zoom: number; panX: number; panY: number } {
  const clampedCurrentZoom = clamp(currentZoom, -5, 5);
  const clampedNewZoom = roundTo(clamp(newZoom, -5, 5), 3);

  if (Math.abs(clampedNewZoom) < 0.001) {
    return { zoom: 0, panX: 0, panY: 0 };
  }

  const scale1 = 2 ** clampedCurrentZoom;
  const scale2 = 2 ** clampedNewZoom;
  const ox = clamp(normX, 0, 1) - 0.5;
  const oy = clamp(normY, 0, 1) - 0.5;
  const invDelta = 1 / scale2 - 1 / scale1;

  const panX = clamp(roundTo(currentPanX + ox * invDelta, 4), -5, 5);
  const panY = clamp(roundTo(currentPanY + oy * invDelta, 4), -5, 5);

  return {
    zoom: clampedNewZoom,
    panX,
    panY,
  };
}

/**
 * Converts a wheel event delta into a unit step (`+1` up/increase, `-1` down/decrease).
 * Falls back to `deltaX` when `Shift+Wheel` is remapped to horizontal scroll by Windows/Chromium.
 */
export function normalizeWheelDirection(
  deltaY: number,
  deltaX = 0,
  shiftKey = false,
): -1 | 0 | 1 {
  const primary = shiftKey && deltaY === 0 ? deltaX : deltaY;
  if (!Number.isFinite(primary) || primary === 0) {
    return 0;
  }
  return primary < 0 ? 1 : -1;
}

/**
 * Maps a wheel event inside the overlay viewport to the corresponding edge gesture
 * or Ctrl+Wheel cursor-focal zoom action.
 */
export function computeWheelGestureAction(
  input: WheelGestureInput,
): WheelGestureAction | null {
  const dir = normalizeWheelDirection(
    input.deltaY,
    input.deltaX ?? 0,
    Boolean(input.shiftKey),
  );
  if (dir === 0) {
    return null;
  }

  const hit = detectEdgeZone(input.clientX, input.clientY, input.rect);

  if (input.ctrlKey || input.metaKey) {
    const next = computeCursorFocalZoomPan(
      input.current.zoom,
      input.current.panX,
      input.current.panY,
      input.current.zoom + dir * ZOOM_STEP,
      hit.nx,
      hit.ny,
    );
    const scalePct = Math.round(2 ** next.zoom * 100);
    return {
      type: 'zoom',
      zoom: next.zoom,
      panX: next.panX,
      panY: next.panY,
      nx: hit.nx,
      ny: hit.ny,
      label: `Zoom ${scalePct}%`,
    };
  }

  switch (hit.zone) {
    case 'left': {
      if (input.shiftKey) {
        const brightness = clamp(
          Math.round(input.current.brightness + dir * BRIGHTNESS_STEP),
          -100,
          100,
        );
        const sign = brightness > 0 ? '+' : '';
        return {
          type: 'brightness',
          brightness,
          label: `Brightness ${sign}${brightness}`,
        };
      }
      const opacity = clamp(
        roundTo(input.current.opacity + dir * OPACITY_STEP, 2),
        OPACITY_MIN,
        OPACITY_MAX,
      );
      return {
        type: 'opacity',
        opacity,
        label: `Opacity ${Math.round(opacity * 100)}%`,
      };
    }

    case 'right': {
      const volume = clamp(
        Math.round(input.current.volume + dir * VOLUME_STEP),
        VOLUME_MIN,
        VOLUME_MAX,
      );
      return {
        type: 'volume',
        volume,
        label: `Volume ${volume}%`,
      };
    }

    case 'top': {
      const speed = clamp(
        roundTo(input.current.speed + dir * SPEED_STEP, 2),
        SPEED_MIN,
        SPEED_MAX,
      );
      return {
        type: 'speed',
        speed,
        label: `Speed ${speed.toFixed(2)}×`,
      };
    }

    case 'center':
    default:
      return null;
  }
}

export function createInitialHoldBoostState(
  baseSpeed = 1.0,
  multiplier = DEFAULT_HOLD_BOOST_MULTIPLIER,
): HoldBoostState {
  return {
    source: null,
    pressedAtMs: null,
    boostActive: false,
    baseSpeed,
    multiplier,
    x: 0,
    y: 0,
  };
}

export function beginHoldGesture(
  state: HoldBoostState,
  source: HoldSource,
  nowMs: number,
  baseSpeed: number,
  x = 0,
  y = 0,
): HoldBoostState {
  if (state.source !== null) {
    return state;
  }
  return {
    ...state,
    source,
    pressedAtMs: nowMs,
    boostActive: false,
    baseSpeed: clamp(roundTo(baseSpeed, 2), SPEED_MIN, SPEED_MAX),
    x,
    y,
  };
}

export function advanceHoldToBoost(
  state: HoldBoostState,
  nowMs: number,
  multiplier = state.multiplier,
): { nextState: HoldBoostState; activated: boolean; boostedSpeed: number } {
  if (state.source === null || state.pressedAtMs === null) {
    return {
      nextState: state,
      activated: false,
      boostedSpeed: state.baseSpeed,
    };
  }

  const elapsed = nowMs - state.pressedAtMs;
  if (state.boostActive || elapsed < HOLD_BOOST_THRESHOLD_MS) {
    const activeSpeed = state.boostActive
      ? clamp(roundTo(state.baseSpeed * state.multiplier, 2), SPEED_MIN, SPEED_MAX)
      : state.baseSpeed;
    return {
      nextState: state,
      activated: false,
      boostedSpeed: activeSpeed,
    };
  }

  const safeMult = clamp(multiplier, 1.1, 8.0);
  const boostedSpeed = clamp(roundTo(state.baseSpeed * safeMult, 2), SPEED_MIN, SPEED_MAX);
  return {
    nextState: {
      ...state,
      boostActive: true,
      multiplier: safeMult,
    },
    activated: true,
    boostedSpeed,
  };
}

export function endHoldGesture(
  state: HoldBoostState,
  source: HoldSource,
  nowMs: number,
): HoldReleaseOutcome {
  if (state.source !== source || state.pressedAtMs === null) {
    return { action: 'none', nextState: state };
  }

  const elapsed = nowMs - state.pressedAtMs;
  const resetState: HoldBoostState = {
    ...state,
    source: null,
    pressedAtMs: null,
    boostActive: false,
  };

  if (state.boostActive || elapsed >= HOLD_BOOST_THRESHOLD_MS) {
    return {
      action: 'releaseBoost',
      restoreSpeed: state.baseSpeed,
      nextState: resetState,
    };
  }

  if (source === 'space') {
    return {
      action: 'togglePause',
      nextState: resetState,
    };
  }

  return {
    action: 'openContextMenu',
    x: state.x,
    y: state.y,
    nextState: resetState,
  };
}

export function cancelHoldGesture(state: HoldBoostState): HoldReleaseOutcome {
  if (state.source === null) {
    return { action: 'none', nextState: state };
  }
  const wasBoosted = state.boostActive;
  const restoreSpeed = state.baseSpeed;
  const nextState: HoldBoostState = {
    ...state,
    source: null,
    pressedAtMs: null,
    boostActive: false,
  };
  if (wasBoosted) {
    return {
      action: 'releaseBoost',
      restoreSpeed,
      nextState,
    };
  }
  return { action: 'none', nextState };
}
