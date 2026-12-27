export const IDLE_HIDE_TIMEOUT_MS = 1800;
export const UNDO_TOAST_DURATION_MS = 5000;

export interface HudVisibilityInputs {
  idleMedia: boolean;
  pointerActive: boolean;
  hoveringControls: boolean;
  paused: boolean;
  menuOpen: boolean;
  paletteOpen: boolean;
  inspectorOpen: boolean;
  hasApprovalToast: boolean;
  hasUndoToast: boolean;
  hasPlayerFallbackToast?: boolean;
  hasSleepFadeToast?: boolean;
}

/**
 * Determines whether the floating overlay HUD must remain visible.
 * When media is active and none of these conditions hold after 1.8s of
 * pointer inactivity, the HUD transitions to zero-chrome (`opacity-0 cursor-none`).
 */
export function shouldKeepHudVisible(inputs: HudVisibilityInputs): boolean {
  if (inputs.idleMedia) {
    return true;
  }
  if (inputs.pointerActive || inputs.hoveringControls) {
    return true;
  }
  if (inputs.paletteOpen || inputs.menuOpen) {
    return true;
  }
  if (inputs.paused && (inputs.menuOpen || inputs.inspectorOpen)) {
    return true;
  }
  if (
    inputs.hasApprovalToast ||
    inputs.hasUndoToast ||
    inputs.hasPlayerFallbackToast ||
    inputs.hasSleepFadeToast
  ) {
    return true;
  }
  return false;
}
