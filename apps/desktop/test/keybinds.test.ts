import { describe, it } from 'node:test';
import assert from 'node:assert/strict';

import {
  DEFAULT_KEYBINDS,
  formatComboForPlatform,
  formatKeyCombo,
  matchesKeyCombo,
  mergeKeybinds,
  shouldHandlePlayPauseInGlobalKeydown,
} from '../src/lib/keybinds.ts';

describe('keybinds configuration helpers', () => {
  it('formats modifier + key combinations canonically and ignores bare modifiers', () => {
    assert.equal(formatKeyCombo({ key: 'Control', ctrlKey: true }), null);
    assert.equal(formatKeyCombo({ key: 'Meta', metaKey: true }), null);
    assert.equal(formatKeyCombo({ key: 'Shift', shiftKey: true }), null);
    assert.equal(formatKeyCombo({ key: 'k', ctrlKey: true }), 'Ctrl+K');
    assert.equal(formatKeyCombo({ key: 'k', metaKey: true }), 'Cmd+K');
    assert.equal(formatKeyCombo({ key: ' ', ctrlKey: true, shiftKey: true }), 'Ctrl+Shift+Space');
    assert.equal(formatKeyCombo({ key: ' ', metaKey: true, shiftKey: true }), 'Cmd+Shift+Space');
    assert.equal(formatKeyCombo({ key: 'ArrowLeft', shiftKey: true }), 'Shift+ArrowLeft');
    assert.equal(formatComboForPlatform('Ctrl+K', 'Cmd'), 'Cmd+K');
    assert.equal(formatComboForPlatform('Ctrl+Shift+Space', 'Ctrl'), 'Ctrl+Shift+Space');
  });

  it('matches events against configured combos case-insensitively', () => {
    assert.equal(matchesKeyCombo({ key: 'm' }, 'M'), true);
    assert.equal(matchesKeyCombo({ key: 'M' }, 'm'), true);
    assert.equal(matchesKeyCombo({ key: ' ', ctrlKey: false }, 'Space'), true);
    assert.equal(matchesKeyCombo({ key: 'k', ctrlKey: true }, 'Ctrl+K'), true);
    assert.equal(matchesKeyCombo({ key: 'k', metaKey: true }, 'Cmd+K'), true);
    assert.equal(matchesKeyCombo({ key: 'k', metaKey: true }, 'Ctrl+K', 'Cmd'), true);
    assert.equal(matchesKeyCombo({ key: 'k', metaKey: true }, 'Ctrl+K', 'Ctrl'), false);
    assert.equal(matchesKeyCombo({ key: 'k', ctrlKey: false }, 'Ctrl+K'), false);
  });

  it('merges partial overrides onto defaults cleanly', () => {
    const merged = mergeKeybinds({ mute: 'Ctrl+M', unknownAction: 'X', inspector: '   ' });
    assert.equal(merged.mute, 'Ctrl+M');
    assert.equal(merged.inspector, DEFAULT_KEYBINDS.inspector);
    assert.equal(merged.fullscreen, DEFAULT_KEYBINDS.fullscreen);
  });

  it('skips bare Space in global keydown when EdgeGestureZone owns Space tap-vs-hold', () => {
    assert.equal(
      shouldHandlePlayPauseInGlobalKeydown(
        { key: ' ', code: 'Space', ctrlKey: false, metaKey: false, altKey: false },
        'Space',
        'Ctrl',
        true,
      ),
      false,
    );
    assert.equal(
      shouldHandlePlayPauseInGlobalKeydown(
        { key: 'k', code: 'KeyK' },
        'K',
        'Ctrl',
        true,
      ),
      true,
    );
    assert.equal(
      shouldHandlePlayPauseInGlobalKeydown(
        { key: 'k', code: 'KeyK', repeat: true },
        'K',
        'Ctrl',
        true,
      ),
      false,
    );
    assert.equal(
      shouldHandlePlayPauseInGlobalKeydown(
        { key: ' ', code: 'Space', ctrlKey: true },
        'Ctrl+Space',
        'Ctrl',
        true,
      ),
      true,
    );
  });
});
