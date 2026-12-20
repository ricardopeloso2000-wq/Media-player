import { useEffect, useRef, useState } from 'react';
import { VOLUME_MAX, VOLUME_MIN } from '@floatplay/protocol';
import {
  VOLUME_SLIDER_NORMAL_MAX,
  VOLUME_SLIDER_SPLIT_RATIO,
  sliderRatioToVolume,
  volumeToSliderRatio,
} from '../lib/resume.ts';

export {
  VOLUME_SLIDER_NORMAL_MAX,
  VOLUME_SLIDER_SPLIT_RATIO,
  sliderRatioToVolume,
  volumeToSliderRatio,
};

export interface VolumeSliderProps {
  volume: number;
  min?: number;
  max?: number;
  onChange: (volume: number) => void;
}

const WHEEL_AND_KEY_STEP = 5;

export function VolumeSlider({
  volume,
  min = VOLUME_MIN,
  max = VOLUME_MAX,
  onChange,
}: VolumeSliderProps) {
  const trackRef = useRef<HTMLDivElement | null>(null);
  const volumeRef = useRef(volume);
  const onChangeRef = useRef(onChange);
  const [dragging, setDragging] = useState(false);
  const [hovered, setHovered] = useState(false);
  const [focused, setFocused] = useState(false);

  const clampedVolume = Number.isFinite(volume)
    ? Math.min(max, Math.max(min, volume))
    : min;
  const roundedVolume = Math.round(clampedVolume);
  const ratio = volumeToSliderRatio(clampedVolume, min, max);
  const expanded = hovered || focused || dragging;
  const isMuted = roundedVolume === 0;
  const isBoosted = roundedVolume > VOLUME_SLIDER_NORMAL_MAX;

  volumeRef.current = clampedVolume;
  onChangeRef.current = onChange;

  useEffect(() => {
    const el = trackRef.current;
    if (!el) return;
    const handleWheel = (event: WheelEvent) => {
      if (event.deltaY === 0) return;
      event.preventDefault();
      event.stopPropagation();
      const delta = event.deltaY < 0 ? WHEEL_AND_KEY_STEP : -WHEEL_AND_KEY_STEP;
      const next = Math.min(max, Math.max(min, Math.round(volumeRef.current) + delta));
      if (next !== Math.round(volumeRef.current)) {
        onChangeRef.current(next);
      }
    };
    el.addEventListener('wheel', handleWheel, { passive: false });
    return () => el.removeEventListener('wheel', handleWheel);
  }, [min, max]);

  const setFromClientX = (clientX: number) => {
    const el = trackRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    if (rect.width <= 0) return;
    const nextRatio = Math.min(1, Math.max(0, (clientX - rect.left) / rect.width));
    onChange(
      sliderRatioToVolume(
        nextRatio,
        min,
        max,
        VOLUME_SLIDER_NORMAL_MAX,
        VOLUME_SLIDER_SPLIT_RATIO,
        1,
      ),
    );
  };

  const normalFillPct = Math.min(ratio, VOLUME_SLIDER_SPLIT_RATIO) * 100;
  const boostFillPct = Math.max(0, ratio - VOLUME_SLIDER_SPLIT_RATIO) * 100;
  const thumbPct = ratio * 100;
  const badgePct = Math.min(82, Math.max(18, thumbPct));

  return (
    <div
      data-hud-control="true"
      className={`relative flex shrink-0 items-center transition-[width] duration-200 ease-out ${
        expanded ? 'w-24 sm:w-28' : 'w-12 sm:w-16'
      }`}
      onPointerEnter={() => setHovered(true)}
      onPointerLeave={() => {
        if (!dragging) setHovered(false);
      }}
      onFocus={() => setFocused(true)}
      onBlur={() => setFocused(false)}
    >
      {/* Floating compact % badge above track on hover / drag / focus */}
      {expanded && (
        <div
          className="pointer-events-none absolute -top-7 z-40 -translate-x-1/2 whitespace-nowrap"
          style={{ left: `${badgePct}%` }}
        >
          <div
            className={`rounded-md border bg-zinc-950/95 px-1.5 py-0.5 font-mono text-[10px] font-semibold leading-none tabular-nums shadow-xl backdrop-blur-md ${
              isBoosted
                ? 'border-amber-400/40 text-amber-300'
                : isMuted
                  ? 'border-rose-400/40 text-rose-300'
                  : 'border-white/15 text-cyan-200'
            }`}
          >
            {roundedVolume}%
          </div>
        </div>
      )}

      {/* Interactive Volume Track */}
      <div
        ref={trackRef}
        role="slider"
        tabIndex={0}
        aria-label="Volume"
        aria-valuemin={min}
        aria-valuemax={max}
        aria-valuenow={roundedVolume}
        aria-valuetext={`${roundedVolume}%`}
        className="group relative flex h-6 w-full cursor-pointer items-center rounded-full touch-none focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-cyan-400/60"
        onPointerDown={(event) => {
          if (event.button !== 0) return;
          event.stopPropagation();
          event.currentTarget.setPointerCapture(event.pointerId);
          setDragging(true);
          setFromClientX(event.clientX);
        }}
        onPointerMove={(event) => {
          if (!dragging) return;
          event.stopPropagation();
          setFromClientX(event.clientX);
        }}
        onPointerUp={(event) => {
          if (!dragging) return;
          setDragging(false);
          if (event.currentTarget.hasPointerCapture(event.pointerId)) {
            event.currentTarget.releasePointerCapture(event.pointerId);
          }
          const rect = event.currentTarget.getBoundingClientRect();
          const inside =
            event.clientX >= rect.left &&
            event.clientX <= rect.right &&
            event.clientY >= rect.top &&
            event.clientY <= rect.bottom;
          if (!inside) {
            setHovered(false);
          }
        }}
        onPointerCancel={(event) => {
          if (!dragging) return;
          setDragging(false);
          if (event.currentTarget.hasPointerCapture(event.pointerId)) {
            event.currentTarget.releasePointerCapture(event.pointerId);
          }
          setHovered(false);
        }}
        onKeyDown={(event) => {
          if (event.key === 'ArrowRight' || event.key === 'ArrowUp') {
            event.preventDefault();
            event.stopPropagation();
            onChange(Math.min(max, roundedVolume + WHEEL_AND_KEY_STEP));
          } else if (event.key === 'ArrowLeft' || event.key === 'ArrowDown') {
            event.preventDefault();
            event.stopPropagation();
            onChange(Math.max(min, roundedVolume - WHEEL_AND_KEY_STEP));
          } else if (event.key === 'PageUp') {
            event.preventDefault();
            event.stopPropagation();
            onChange(Math.min(max, roundedVolume + WHEEL_AND_KEY_STEP * 2));
          } else if (event.key === 'PageDown') {
            event.preventDefault();
            event.stopPropagation();
            onChange(Math.max(min, roundedVolume - WHEEL_AND_KEY_STEP * 2));
          } else if (event.key === 'Home') {
            event.preventDefault();
            event.stopPropagation();
            onChange(min);
          } else if (event.key === 'End') {
            event.preventDefault();
            event.stopPropagation();
            onChange(max);
          }
        }}
      >
        {/* Dynamic Track */}
        <div
          className={`relative w-full overflow-visible rounded-full bg-white/15 transition-all duration-150 ${
            expanded ? 'h-2.5' : 'h-1.5'
          }`}
        >
          {/* Normal 0–100% fill (cyan) */}
          {normalFillPct > 0 && (
            <div
              className="pointer-events-none absolute inset-y-0 left-0 bg-gradient-to-r from-cyan-400 to-sky-300"
              style={{
                width: `${normalFillPct}%`,
                borderTopLeftRadius: '9999px',
                borderBottomLeftRadius: '9999px',
                borderTopRightRadius: boostFillPct > 0 ? '0px' : '9999px',
                borderBottomRightRadius: boostFillPct > 0 ? '0px' : '9999px',
              }}
            />
          )}

          {/* Boost 100–300% fill (amber) */}
          {boostFillPct > 0 && (
            <div
              className="pointer-events-none absolute inset-y-0 rounded-r-full bg-gradient-to-r from-amber-400 to-orange-400"
              style={{
                left: `${VOLUME_SLIDER_SPLIT_RATIO * 100}%`,
                width: `${boostFillPct}%`,
              }}
            />
          )}

          {/* Subtle 100% notch */}
          {max > VOLUME_SLIDER_NORMAL_MAX && min < VOLUME_SLIDER_NORMAL_MAX && (
            <div
              aria-hidden="true"
              className="pointer-events-none absolute -top-[2px] -bottom-[2px] z-10 w-[1.5px] -translate-x-1/2 rounded-full bg-white/45"
              style={{ left: `${VOLUME_SLIDER_SPLIT_RATIO * 100}%` }}
            />
          )}

          {/* Thumb */}
          <div
            className={`pointer-events-none absolute top-1/2 z-20 h-3 w-3 -translate-x-1/2 -translate-y-1/2 rounded-full border-2 border-zinc-950 transition-transform duration-150 ${
              expanded ? 'scale-125' : 'scale-100'
            } ${
              isBoosted
                ? 'bg-amber-300 shadow-[0_0_10px_rgba(251,191,36,0.8)]'
                : isMuted
                  ? 'bg-rose-400 shadow-[0_0_10px_rgba(244,63,94,0.7)]'
                  : 'bg-cyan-300 shadow-[0_0_10px_rgba(34,211,238,0.75)]'
            }`}
            style={{ left: `${thumbPct}%` }}
          />
        </div>
      </div>
    </div>
  );
}
