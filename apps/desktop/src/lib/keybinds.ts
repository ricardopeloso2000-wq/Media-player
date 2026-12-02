export type KeybindActionId =
  | 'commandPalette'
  | 'playPause'
  | 'seekBack'
  | 'seekForward'
  | 'seekBackLarge'
  | 'seekForwardLarge'
  | 'volumeUp'
  | 'volumeDown'
  | 'frameBack'
  | 'frameForward'
  | 'speedDown'
  | 'speedUp'
  | 'mute'
  | 'inspector'
  | 'fullscreen'
  | 'globalGameCursor'
  | 'globalShowHide';

export interface KeybindDefinition {
  id: KeybindActionId;
  label: string;
  category: 'player' | 'global';
  defaultCombo: string;
}

export const KEYBIND_DEFINITIONS: readonly KeybindDefinition[] = [
  { id: 'commandPalette', label: 'Command Palette', category: 'player', defaultCombo: 'Ctrl+K' },
  { id: 'playPause', label: 'Play / Pause', category: 'player', defaultCombo: 'Space' },
  { id: 'seekBack', label: 'Seek Back 5s', category: 'player', defaultCombo: 'ArrowLeft' },
  { id: 'seekForward', label: 'Seek Forward 5s', category: 'player', defaultCombo: 'ArrowRight' },
  { id: 'seekBackLarge', label: 'Seek Back 30s', category: 'player', defaultCombo: 'Shift+ArrowLeft' },
  { id: 'seekForwardLarge', label: 'Seek Forward 30s', category: 'player', defaultCombo: 'Shift+ArrowRight' },
  { id: 'volumeUp', label: 'Volume Up', category: 'player', defaultCombo: 'ArrowUp' },
  { id: 'volumeDown', label: 'Volume Down', category: 'player', defaultCombo: 'ArrowDown' },
  { id: 'frameBack', label: 'Frame Step Back', category: 'player', defaultCombo: ',' },
  { id: 'frameForward', label: 'Frame Step Forward', category: 'player', defaultCombo: '.' },
  { id: 'speedDown', label: 'Speed -0.1x', category: 'player', defaultCombo: '[' },
  { id: 'speedUp', label: 'Speed +0.1x', category: 'player', defaultCombo: ']' },
  { id: 'mute', label: 'Toggle Mute', category: 'player', defaultCombo: 'M' },
  { id: 'inspector', label: 'Toggle Inspector', category: 'player', defaultCombo: 'I' },
  { id: 'fullscreen', label: 'Toggle Fullscreen', category: 'player', defaultCombo: 'F' },
  {
    id: 'globalGameCursor',
    label: 'Game-Mode Cursor Unlock',
    category: 'global',
    defaultCombo: 'Ctrl+Shift+Space',
  },
  {
    id: 'globalShowHide',
    label: 'Show / Hide Overlay',
    category: 'global',
    defaultCombo: 'Ctrl+Shift+H',
  },
] as const;

export const DEFAULT_KEYBINDS: Record<KeybindActionId, string> = KEYBIND_DEFINITIONS.reduce(
  (acc, def) => {
    acc[def.id] = def.defaultCombo;
    return acc;
  },
  {} as Record<KeybindActionId, string>,
);

const MODIFIER_KEYS = new Set(['Control', 'Shift', 'Alt', 'Meta']);

function normalizeKeyName(rawKey: string): string {
  if (rawKey === ' ') return 'Space';
  if (rawKey.length === 1) return rawKey.toUpperCase();
  if (rawKey === 'Esc') return 'Escape';
  return rawKey;
}

export interface KeyEventLike {
  key: string;
  ctrlKey?: boolean;
  metaKey?: boolean;
  shiftKey?: boolean;
  altKey?: boolean;
}

/** Converts a KeyboardEvent into a canonical combo string (e.g. `Ctrl+Shift+Space` or `Cmd+K`), or `null` for bare modifiers. */
export function formatKeyCombo(event: KeyEventLike): string | null {
  if (MODIFIER_KEYS.has(event.key)) {
    return null;
  }
  const parts: string[] = [];
  if (event.ctrlKey) parts.push('Ctrl');
  if (event.metaKey) parts.push('Cmd');
  if (event.altKey) parts.push('Alt');
  if (event.shiftKey) parts.push('Shift');
  parts.push(normalizeKeyName(event.key));
  return parts.join('+');
}

/** Formats a combo string for display on the active OS (e.g. `Ctrl+K` -> `Cmd+K` on macOS). */
export function formatComboForPlatform(
  combo: string,
  primaryModifierLabel: 'Ctrl' | 'Cmd' = 'Ctrl',
): string {
  if (primaryModifierLabel === 'Cmd') {
    return combo.replace(/\bCtrl\+/gi, 'Cmd+');
  }
  return combo;
}

/** Returns `true` if `event` matches the configured combo string (case-insensitive). */
export function matchesKeyCombo(
  event: KeyEventLike,
  combo: string | undefined,
  primaryModifierLabel: 'Ctrl' | 'Cmd' = 'Ctrl',
): boolean {
  if (!combo) return false;
  const formatted = formatKeyCombo(event);
  if (!formatted) return false;
  const target = combo.trim().toLowerCase().replace(/\bmeta\+/g, 'cmd+');
  if (formatted.toLowerCase() === target) {
    return true;
  }
  if (primaryModifierLabel === 'Cmd') {
    const macTarget = target.replace(/\bctrl\+/g, 'cmd+');
    if (formatted.toLowerCase() === macTarget) {
      return true;
    }
  }
  return false;
}

/**
 * Returns `true` when `PlayerOverlay`'s `keydown` handler should trigger `playPause`.
 * Bare `Space` without Ctrl/Meta/Alt is delegated to `EdgeGestureZone` (short-tap toggle vs hold-to-boost)
 * so pressing Space does not toggle pause twice on `keydown` + `keyup`.
 */
export function shouldHandlePlayPauseInGlobalKeydown(
  event: KeyEventLike & { code?: string; repeat?: boolean },
  combo: string | undefined,
  primaryModifierLabel: 'Ctrl' | 'Cmd' = 'Ctrl',
  gestureZoneHandlesBareSpace = true,
): boolean {
  if (!matchesKeyCombo(event, combo, primaryModifierLabel)) {
    return false;
  }
  if (event.repeat) {
    return false;
  }
  const isBareSpace =
    (event.code === 'Space' || event.key === ' ') &&
    !event.ctrlKey &&
    !event.metaKey &&
    !event.altKey;
  if (gestureZoneHandlesBareSpace && isBareSpace) {
    return false;
  }
  return true;
}

/** Merges persisted keybind overrides onto `DEFAULT_KEYBINDS`, ignoring empty/unknown keys. */
export function mergeKeybinds(
  overrides?: Partial<Record<string, string>> | null,
): Record<KeybindActionId, string> {
  const merged = { ...DEFAULT_KEYBINDS };
  if (!overrides) return merged;
  for (const def of KEYBIND_DEFINITIONS) {
    const candidate = overrides[def.id];
    if (typeof candidate === 'string' && candidate.trim().length > 0) {
      merged[def.id] = candidate.trim();
    }
  }
  return merged;
}
