import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  HOLD_BOOST_THRESHOLD_MS,
  advanceHoldToBoost,
  beginHoldGesture,
  cancelHoldGesture,
  computeCursorFocalZoomPan,
  computeWheelGestureAction,
  createInitialHoldBoostState,
  detectEdgeZone,
  endHoldGesture,
  normalizeWheelDirection,
  type ViewportRect,
} from '../src/lib/gestures.ts';

const RECT: ViewportRect = { left: 100, top: 50, width: 1000, height: 500 };

describe('EdgeGestureZone hit detection', () => {
  it('classifies left 12%, right 12%, top 15%, and center regions accurately', () => {
    // Left 12% edge: x in [100, 220]
    assert.equal(detectEdgeZone(100, 300, RECT).zone, 'left');
    assert.equal(detectEdgeZone(220, 300, RECT).zone, 'left');

    // Right 12% edge: x in [980, 1100]
    assert.equal(detectEdgeZone(980, 300, RECT).zone, 'right');
    assert.equal(detectEdgeZone(1100, 300, RECT).zone, 'right');

    // Top 15% edge (inside middle 76% width): y in [50, 125]
    assert.equal(detectEdgeZone(600, 50, RECT).zone, 'top');
    assert.equal(detectEdgeZone(600, 125, RECT).zone, 'top');

    // Center region
    assert.equal(detectEdgeZone(600, 300, RECT).zone, 'center');
    assert.equal(detectEdgeZone(221, 126, RECT).zone, 'center');
  });

  it('guards against zero-sized viewports', () => {
    const hit = detectEdgeZone(10, 10, { left: 0, top: 0, width: 0, height: 0 });
    assert.equal(hit.zone, 'center');
    assert.equal(hit.nx, 0.5);
    assert.equal(hit.ny, 0.5);
  });
});

describe('EdgeGestureZone wheel & cursor-focal zoom deltas', () => {
  const baseSnapshot = {
    opacity: 0.9,
    brightness: 0,
    volume: 100,
    speed: 1.0,
    zoom: 0,
    panX: 0,
    panY: 0,
  };

  it('adjusts opacity on left edge wheel and brightness on left edge Shift+Wheel', () => {
    const opacityDown = computeWheelGestureAction({
      clientX: 140,
      clientY: 300,
      rect: RECT,
      deltaY: 120,
      current: baseSnapshot,
    });
    assert.deepEqual(opacityDown, {
      type: 'opacity',
      opacity: 0.85,
      label: 'Opacity 85%',
    });

    const opacityClamped = computeWheelGestureAction({
      clientX: 140,
      clientY: 300,
      rect: RECT,
      deltaY: 120,
      current: { ...baseSnapshot, opacity: 0.15 },
    });
    assert.equal(opacityClamped?.type, 'opacity');
    if (opacityClamped?.type === 'opacity') {
      assert.equal(opacityClamped.opacity, 0.15);
    }

    // Standard Shift+Wheel with deltaY
    const brightUp = computeWheelGestureAction({
      clientX: 140,
      clientY: 300,
      rect: RECT,
      deltaY: -120,
      shiftKey: true,
      current: baseSnapshot,
    });
    assert.deepEqual(brightUp, {
      type: 'brightness',
      brightness: 5,
      label: 'Brightness +5',
    });

    // Windows/Chromium remapped Shift+Wheel where deltaY === 0 and deltaX !== 0
    assert.equal(normalizeWheelDirection(0, -120, true), 1);
    const brightRemapped = computeWheelGestureAction({
      clientX: 140,
      clientY: 300,
      rect: RECT,
      deltaY: 0,
      deltaX: 120,
      shiftKey: true,
      current: baseSnapshot,
    });
    assert.deepEqual(brightRemapped, {
      type: 'brightness',
      brightness: -5,
      label: 'Brightness -5',
    });
  });

  it('adjusts volume on right edge between 0% and 300%', () => {
    const up = computeWheelGestureAction({
      clientX: 1050,
      clientY: 300,
      rect: RECT,
      deltaY: -100,
      current: { ...baseSnapshot, volume: 295 },
    });
    assert.deepEqual(up, {
      type: 'volume',
      volume: 300,
      label: 'Volume 300%',
    });

    const capped = computeWheelGestureAction({
      clientX: 1050,
      clientY: 300,
      rect: RECT,
      deltaY: -100,
      current: { ...baseSnapshot, volume: 300 },
    });
    assert.equal(capped?.type === 'volume' ? capped.volume : null, 300);
  });

  it('adjusts speed in ±0.05x steps on top 15% edge', () => {
    const faster = computeWheelGestureAction({
      clientX: 600,
      clientY: 80,
      rect: RECT,
      deltaY: -120,
      current: { ...baseSnapshot, speed: 1.0 },
    });
    assert.deepEqual(faster, {
      type: 'speed',
      speed: 1.05,
      label: 'Speed 1.05×',
    });

    const slower = computeWheelGestureAction({
      clientX: 600,
      clientY: 80,
      rect: RECT,
      deltaY: 120,
      current: { ...baseSnapshot, speed: 0.1 },
    });
    assert.equal(slower?.type === 'speed' ? slower.speed : null, 0.1);
  });

  it('applies cursor-focal zoom on Ctrl+Wheel anywhere and preserves focal point', () => {
    const zoomedIn = computeWheelGestureAction({
      clientX: 900, // nx = 0.8 (right of center)
      clientY: 150, // ny = 0.2 (above center)
      rect: RECT,
      deltaY: -120,
      ctrlKey: true,
      current: baseSnapshot,
    });
    assert.equal(zoomedIn?.type, 'zoom');
    if (zoomedIn?.type === 'zoom') {
      assert.equal(zoomedIn.zoom, 0.12);
      assert.equal(zoomedIn.nx, 0.8);
      assert.equal(zoomedIn.ny, 0.2);
      // Pan shifts negative on X (right focal point stays pinned) and positive on Y
      assert.ok(zoomedIn.panX < 0);
      assert.ok(zoomedIn.panY > 0);

      // Stepping back down to 0 snaps zoom and pan cleanly to origin
      const reset = computeCursorFocalZoomPan(
        zoomedIn.zoom,
        zoomedIn.panX,
        zoomedIn.panY,
        0,
        zoomedIn.nx,
        zoomedIn.ny,
      );
      assert.deepEqual(reset, { zoom: 0, panX: 0, panY: 0 });
    }
  });

  it('ignores plain wheel in the center region', () => {
    const center = computeWheelGestureAction({
      clientX: 600,
      clientY: 300,
      rect: RECT,
      deltaY: -120,
      current: baseSnapshot,
    });
    assert.equal(center, null);
  });
});

describe('Hold-to-Boost (>180ms) vs short tap (<180ms)', () => {
  it('toggles pause on short Space tap and restores baseSpeed after Space hold', () => {
    let state = createInitialHoldBoostState(1.5, 2.5);

    // Short Space tap (<180ms)
    state = beginHoldGesture(state, 'space', 1000, 1.5);
    const shortRelease = endHoldGesture(state, 'space', 1120);
    assert.equal(shortRelease.action, 'togglePause');
    state = shortRelease.nextState;

    // Long Space hold (>=180ms)
    state = beginHoldGesture(state, 'space', 2000, 1.5);
    const beforeThreshold = advanceHoldToBoost(state, 2000 + HOLD_BOOST_THRESHOLD_MS - 1);
    assert.equal(beforeThreshold.activated, false);

    const atThreshold = advanceHoldToBoost(state, 2000 + HOLD_BOOST_THRESHOLD_MS, 2.5);
    assert.equal(atThreshold.activated, true);
    assert.equal(atThreshold.boostedSpeed, 3.75);
    state = atThreshold.nextState;

    const longRelease = endHoldGesture(state, 'space', 2800);
    assert.equal(longRelease.action, 'releaseBoost');
    if (longRelease.action === 'releaseBoost') {
      assert.equal(longRelease.restoreSpeed, 1.5);
    }
  });

  it('opens context menu on short right-click and cleans up on blur during hold', () => {
    let state = createInitialHoldBoostState(1.25, 2.0);
    state = beginHoldGesture(state, 'right-click', 500, 1.25, 320, 180);
    const tap = endHoldGesture(state, 'right-click', 610);
    assert.equal(tap.action, 'openContextMenu');
    if (tap.action === 'openContextMenu') {
      assert.equal(tap.x, 320);
      assert.equal(tap.y, 180);
    }

    // Hold right-click then window loses focus
    state = beginHoldGesture(tap.nextState, 'right-click', 1000, 1.25, 320, 180);
    const adv = advanceHoldToBoost(state, 1300, 2.0);
    assert.equal(adv.activated, true);
    const blurred = cancelHoldGesture(adv.nextState);
    assert.equal(blurred.action, 'releaseBoost');
    if (blurred.action === 'releaseBoost') {
      assert.equal(blurred.restoreSpeed, 1.25);
    }
  });
});
