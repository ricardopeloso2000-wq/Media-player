import { useEffect, useRef, useState, type ReactNode } from 'react';
import {
  HOLD_BOOST_THRESHOLD_MS,
  advanceHoldToBoost,
  beginHoldGesture,
  cancelHoldGesture,
  computeWheelGestureAction,
  createInitialHoldBoostState,
  detectEdgeZone,
  endHoldGesture,
  type GestureZone,
  type HoldBoostState,
  type WheelGestureAction,
} from '../lib/gestures.ts';

export interface EdgeGestureZoneProps {
  opacity: number;
  brightness: number;
  volume: number;
  speed: number;
  zoom: number;
  panX: number;
  panY: number;
  holdBoostMultiplier: number;
  holdBoostActive: boolean;
  showZoneGuides?: boolean;
  disableKeyboardGestures?: boolean;
  onAction: (action: WheelGestureAction) => void;
  onTogglePause: () => void;
  onHoldBoostChange: (active: boolean) => void;
  onOpenContextMenu: (x: number, y: number) => void;
  onActivity?: () => void;
  children: ReactNode;
}

function isEditableElement(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) {
    return false;
  }
  const tag = target.tagName;
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') {
    return true;
  }
  return target.isContentEditable;
}

function isInsideHudControl(target: EventTarget | null): boolean {
  return target instanceof Element && target.closest('[data-hud-control="true"]') !== null;
}

export function EdgeGestureZone({
  opacity,
  brightness,
  volume,
  speed,
  zoom,
  panX,
  panY,
  holdBoostMultiplier,
  holdBoostActive,
  showZoneGuides = false,
  disableKeyboardGestures = false,
  onAction,
  onTogglePause,
  onHoldBoostChange,
  onOpenContextMenu,
  onActivity,
  children,
}: EdgeGestureZoneProps) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [hoveredZone, setHoveredZone] = useState<GestureZone | null>(null);
  const [osdText, setOsdText] = useState<string | null>(null);
  const osdTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const holdTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const suppressNextContextMenuRef = useRef(false);

  const snapshotRef = useRef({
    opacity,
    brightness,
    volume,
    speed,
    zoom,
    panX,
    panY,
    holdBoostMultiplier,
    disableKeyboardGestures,
  });
  snapshotRef.current = {
    opacity,
    brightness,
    volume,
    speed,
    zoom,
    panX,
    panY,
    holdBoostMultiplier,
    disableKeyboardGestures,
  };

  const callbacksRef = useRef({
    onAction,
    onTogglePause,
    onHoldBoostChange,
    onOpenContextMenu,
    onActivity,
  });
  callbacksRef.current = {
    onAction,
    onTogglePause,
    onHoldBoostChange,
    onOpenContextMenu,
    onActivity,
  };

  const holdStateRef = useRef<HoldBoostState>(
    createInitialHoldBoostState(speed, holdBoostMultiplier),
  );

  const flashOsd = (label: string) => {
    setOsdText(label);
    if (osdTimerRef.current) {
      clearTimeout(osdTimerRef.current);
    }
    osdTimerRef.current = setTimeout(() => {
      setOsdText(null);
    }, 950);
  };

  const clearHoldTimer = () => {
    if (holdTimerRef.current) {
      clearTimeout(holdTimerRef.current);
      holdTimerRef.current = null;
    }
  };

  const startHold = (source: 'space' | 'right-click', x = 0, y = 0) => {
    if (holdStateRef.current.source !== null) {
      return;
    }
    const now = Date.now();
    holdStateRef.current = beginHoldGesture(
      holdStateRef.current,
      source,
      now,
      snapshotRef.current.speed,
      x,
      y,
    );
    clearHoldTimer();
    holdTimerRef.current = setTimeout(() => {
      const advanced = advanceHoldToBoost(
        holdStateRef.current,
        Date.now(),
        snapshotRef.current.holdBoostMultiplier,
      );
      holdStateRef.current = advanced.nextState;
      if (advanced.activated) {
        if (source === 'right-click') {
          suppressNextContextMenuRef.current = true;
        }
        callbacksRef.current.onHoldBoostChange(true);
        flashOsd(`Boost ${advanced.boostedSpeed.toFixed(2)}×`);
      }
    }, HOLD_BOOST_THRESHOLD_MS);
  };

  const finishHold = (source: 'space' | 'right-click') => {
    clearHoldTimer();
    const outcome = endHoldGesture(holdStateRef.current, source, Date.now());
    holdStateRef.current = outcome.nextState;

    switch (outcome.action) {
      case 'releaseBoost':
        callbacksRef.current.onHoldBoostChange(false);
        flashOsd(`Speed ${outcome.restoreSpeed.toFixed(2)}×`);
        break;
      case 'togglePause':
        callbacksRef.current.onTogglePause();
        break;
      case 'openContextMenu':
        suppressNextContextMenuRef.current = true;
        callbacksRef.current.onOpenContextMenu(outcome.x, outcome.y);
        break;
      case 'none':
      default:
        break;
    }
  };

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;

    const handleWheel = (event: WheelEvent) => {
      const allowZoomAnywhere = event.ctrlKey || event.metaKey;
      if (!allowZoomAnywhere && isInsideHudControl(event.target)) {
        return;
      }

      const rect = el.getBoundingClientRect();
      const snap = snapshotRef.current;
      const action = computeWheelGestureAction({
        clientX: event.clientX,
        clientY: event.clientY,
        rect: {
          left: rect.left,
          top: rect.top,
          width: rect.width,
          height: rect.height,
        },
        deltaY: event.deltaY,
        deltaX: event.deltaX,
        ctrlKey: event.ctrlKey,
        metaKey: event.metaKey,
        shiftKey: event.shiftKey,
        current: {
          opacity: snap.opacity,
          brightness: snap.brightness,
          volume: snap.volume,
          speed: snap.speed,
          zoom: snap.zoom,
          panX: snap.panX,
          panY: snap.panY,
        },
      });

      if (action) {
        event.preventDefault();
        callbacksRef.current.onActivity?.();
        callbacksRef.current.onAction(action);
        flashOsd(action.label);
      }
    };

    el.addEventListener('wheel', handleWheel, { passive: false });
    return () => {
      el.removeEventListener('wheel', handleWheel);
    };
  }, []);

  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (snapshotRef.current.disableKeyboardGestures) return;
      if (event.code !== 'Space' || event.ctrlKey || event.metaKey || event.altKey) {
        return;
      }
      if (isEditableElement(event.target)) {
        return;
      }
      event.preventDefault();
      if (event.repeat) {
        return;
      }
      callbacksRef.current.onActivity?.();
      startHold('space');
    };

    const handleKeyUp = (event: KeyboardEvent) => {
      if (event.code !== 'Space') {
        return;
      }
      if (holdStateRef.current.source === 'space') {
        event.preventDefault();
        finishHold('space');
      }
    };

    const handleBlur = () => {
      clearHoldTimer();
      const outcome = cancelHoldGesture(holdStateRef.current);
      holdStateRef.current = outcome.nextState;
      if (outcome.action === 'releaseBoost') {
        callbacksRef.current.onHoldBoostChange(false);
      }
    };

    window.addEventListener('keydown', handleKeyDown);
    window.addEventListener('keyup', handleKeyUp);
    window.addEventListener('blur', handleBlur);
    return () => {
      window.removeEventListener('keydown', handleKeyDown);
      window.removeEventListener('keyup', handleKeyUp);
      window.removeEventListener('blur', handleBlur);
      clearHoldTimer();
      if (osdTimerRef.current) {
        clearTimeout(osdTimerRef.current);
      }
    };
  }, []);

  return (
    <div
      ref={containerRef}
      className="relative h-full w-full overflow-hidden bg-transparent"
      onPointerMove={(event) => {
        const rect = event.currentTarget.getBoundingClientRect();
        const hit = detectEdgeZone(event.clientX, event.clientY, {
          left: rect.left,
          top: rect.top,
          width: rect.width,
          height: rect.height,
        });
        setHoveredZone(hit.zone);
      }}
      onPointerLeave={() => setHoveredZone(null)}
      onPointerDown={(event) => {
        if (event.button !== 2) return;
        if (isInsideHudControl(event.target)) return;
        event.preventDefault();
        callbacksRef.current.onActivity?.();
        startHold('right-click', event.clientX, event.clientY);
      }}
      onPointerUp={(event) => {
        if (event.button !== 2) return;
        if (holdStateRef.current.source === 'right-click') {
          event.preventDefault();
          finishHold('right-click');
        }
      }}
      onContextMenu={(event) => {
        if (isInsideHudControl(event.target)) return;
        event.preventDefault();
        if (suppressNextContextMenuRef.current) {
          suppressNextContextMenuRef.current = false;
        }
      }}
    >
      {children}

      {/* Subtle edge-zone hover indicators */}
      {showZoneGuides && hoveredZone === 'left' && (
        <div className="pointer-events-none absolute inset-y-4 left-1.5 w-1 rounded-full bg-cyan-400/50 shadow-[0_0_12px_rgba(34,211,238,0.5)] transition-opacity" />
      )}
      {showZoneGuides && hoveredZone === 'right' && (
        <div className="pointer-events-none absolute inset-y-4 right-1.5 w-1 rounded-full bg-emerald-400/50 shadow-[0_0_12px_rgba(52,211,153,0.5)] transition-opacity" />
      )}
      {showZoneGuides && hoveredZone === 'top' && (
        <div className="pointer-events-none absolute inset-x-16 top-1.5 h-1 rounded-full bg-amber-400/50 shadow-[0_0_12px_rgba(251,191,36,0.5)] transition-opacity" />
      )}

      {/* Floating gesture OSD readout */}
      {(osdText || holdBoostActive) && (
        <div className="pointer-events-none absolute left-1/2 top-1/2 -translate-x-1/2 -translate-y-1/2 z-40">
          <div className="rounded-full border border-white/15 bg-zinc-950/80 px-4 py-1.5 text-xs font-semibold tracking-wide text-zinc-100 shadow-2xl backdrop-blur-xl">
            {holdBoostActive && !osdText
              ? `⚡ Boost ${(speed * holdBoostMultiplier).toFixed(2)}×`
              : osdText}
          </div>
        </div>
      )}
    </div>
  );
}
