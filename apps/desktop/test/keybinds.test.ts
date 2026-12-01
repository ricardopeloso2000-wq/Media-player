import { describe, it } from 'node:test';
import assert from 'node:assert/strict';

import {
  DEFAULT_KEYBINDS,
  formatKeyCombo,
  matchesKeyCombo,
  mergeKeybinds,
} from '../src/lib/keybinds.ts';

describe('keybinds configuration helpers', () => {
  it('formats modifier + key combinations canonically and ignores bare modifiers', () => {
    assert.equal(formatKeyCombo({ key: 'Control', ctrlKey: true }), null);
    assert.equal(formatKeyCombo({ key: 'Shift', shiftKey: true }), null);
    assert.equal(formatKeyCombo({ key: 'k', ctrlKey: true }), 'Ctrl+K');
    assert.equal(formatKeyCombo({ key: ' ', ctrlKey: true, shiftKey: true }), 'Ctrl+Shift+Space');
    assert.equal(formatKeyCombo({ key: 'ArrowLeft', shiftKey: true }), 'Shift+ArrowLeft');
  });

  it('matches events against configured combos case-insensitively', () => {
    assert.equal(matchesKeyCombo({ key: 'm' }, 'M'), true);
    assert.equal(matchesKeyCombo({ key: 'M' }, 'm'), true);
    assert.equal(matchesKeyCombo({ key: ' ', ctrlKey: false }, 'Space'), true);
    assert.equal(matchesKeyCombo({ key: 'k', ctrlKey: true }, 'Ctrl+K'), true);
    assert.equal(matchesKeyCombo({ key: 'k', ctrlKey: false }, 'Ctrl+K'), false);
  });

  it('merges partial overrides onto defaults cleanly', () => {
    const merged = mergeKeybinds({ mute: 'Ctrl+M', unknownAction: 'X', inspector: '   ' });
    assert.equal(merged.mute, 'Ctrl+M');
    assert.equal(merged.inspector, DEFAULT_KEYBINDS.inspector);
    assert.equal(merged.fullscreen, DEFAULT_KEYBINDS.fullscreen);
  });
});
