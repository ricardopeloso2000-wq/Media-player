import { useEffect, useMemo, useRef, useState } from 'react';
import { Check, Command, CornerDownLeft, Search, X } from 'lucide-react';
import {
  filterAndRankCommands,
  type CommandCategory,
  type PaletteCommand,
} from '../lib/commands.ts';

export interface CommandPaletteProps {
  open: boolean;
  commands: readonly PaletteCommand[];
  onClose: () => void;
  onSubmitOpenUrl: (url: string) => void | Promise<void>;
  onSubmitJoinRoom?: (codeOrUri: string) => void | Promise<void>;
}

const CATEGORY_LABELS: Record<CommandCategory | 'all', string> = {
  all: 'All',
  playback: 'Playback',
  modifiers: 'Speed & Skip',
  transform: 'Crop & Transform',
  shaders: 'Shaders',
  audio: 'Audio',
  subtitles: 'Subtitles',
  chapters: 'Chapters',
  queue: 'Queue & Timer',
  room: 'Watch Together',
  window: 'Window & Game',
};

const CATEGORY_BADGE_STYLES: Record<CommandCategory, string> = {
  playback: 'bg-sky-500/15 text-sky-300 border-sky-400/20',
  modifiers: 'bg-cyan-500/15 text-cyan-300 border-cyan-400/20',
  transform: 'bg-violet-500/15 text-violet-300 border-violet-400/20',
  shaders: 'bg-fuchsia-500/15 text-fuchsia-300 border-fuchsia-400/20',
  audio: 'bg-emerald-500/15 text-emerald-300 border-emerald-400/20',
  subtitles: 'bg-amber-500/15 text-amber-300 border-amber-400/20',
  chapters: 'bg-indigo-500/15 text-indigo-300 border-indigo-400/20',
  queue: 'bg-teal-500/15 text-teal-300 border-teal-400/20',
  room: 'bg-pink-500/15 text-pink-300 border-pink-400/20',
  window: 'bg-rose-500/15 text-rose-300 border-rose-400/20',
};

export function CommandPalette({
  open,
  commands,
  onClose,
  onSubmitOpenUrl,
  onSubmitJoinRoom,
}: CommandPaletteProps) {
  const [query, setQuery] = useState('');
  const [categoryFilter, setCategoryFilter] = useState<CommandCategory | 'all'>('all');
  const [selectedIndex, setSelectedIndex] = useState(0);
  const [promptMode, setPromptMode] = useState<'openUrl' | 'joinRoom' | null>(null);
  const [promptValue, setPromptValue] = useState('');
  const inputRef = useRef<HTMLInputElement | null>(null);
  const itemRefs = useRef<Array<HTMLButtonElement | null>>([]);

  useEffect(() => {
    if (open) {
      setQuery('');
      setCategoryFilter('all');
      setSelectedIndex(0);
      setPromptMode(null);
      setPromptValue('');
      requestAnimationFrame(() => inputRef.current?.focus());
    }
  }, [open]);

  const filtered = useMemo(() => {
    const byCat =
      categoryFilter === 'all'
        ? commands
        : commands.filter((cmd) => cmd.category === categoryFilter);
    return filterAndRankCommands(byCat, query);
  }, [commands, categoryFilter, query]);

  useEffect(() => {
    setSelectedIndex(0);
  }, [query, categoryFilter]);

  useEffect(() => {
    const activeEl = itemRefs.current[selectedIndex];
    if (activeEl) {
      activeEl.scrollIntoView({ block: 'nearest' });
    }
  }, [selectedIndex]);

  if (!open) {
    return null;
  }

  const executeCommand = async (cmd: PaletteCommand) => {
    if (cmd.disabled) return;
    if (cmd.promptKind) {
      setPromptMode(cmd.promptKind);
      setPromptValue('');
      requestAnimationFrame(() => inputRef.current?.focus());
      return;
    }
    onClose();
    await cmd.run();
  };

  const submitPrompt = async () => {
    const trimmed = promptValue.trim();
    if (!trimmed) return;
    const mode = promptMode;
    onClose();
    if (mode === 'openUrl') {
      await onSubmitOpenUrl(trimmed);
    } else if (mode === 'joinRoom') {
      await onSubmitJoinRoom?.(trimmed);
    }
  };

  return (
    <div
      data-hud-control="true"
      className="fixed inset-0 z-50 flex items-start justify-center bg-black/45 px-3 pt-8 backdrop-blur-sm"
      onPointerDown={(e) => {
        if (e.target === e.currentTarget) {
          onClose();
        }
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label="FloatPlay Command Palette"
        className="flex w-full max-w-[440px] flex-col overflow-hidden rounded-2xl border border-white/15 bg-zinc-950/95 shadow-[0_24px_64px_rgba(0,0,0,0.75)] backdrop-blur-2xl"
        onKeyDown={(event) => {
          if (event.key === 'Escape') {
            event.preventDefault();
            event.stopPropagation();
            if (promptMode) {
              setPromptMode(null);
              setPromptValue('');
            } else {
              onClose();
            }
            return;
          }

          if (promptMode) {
            if (event.key === 'Enter') {
              event.preventDefault();
              void submitPrompt();
            }
            return;
          }

          if (event.key === 'ArrowDown') {
            event.preventDefault();
            setSelectedIndex((prev) =>
              filtered.length === 0 ? 0 : (prev + 1) % filtered.length,
            );
          } else if (event.key === 'ArrowUp') {
            event.preventDefault();
            setSelectedIndex((prev) =>
              filtered.length === 0
                ? 0
                : (prev - 1 + filtered.length) % filtered.length,
            );
          } else if (event.key === 'Enter') {
            event.preventDefault();
            const target = filtered[selectedIndex];
            if (target) {
              void executeCommand(target);
            }
          }
        }}
      >
        {/* Search / Inline Prompt Input */}
        <div className="flex items-center gap-2.5 border-b border-white/10 px-3.5 py-2.5">
          {promptMode ? (
            <Command className="h-4 w-4 shrink-0 text-cyan-400" />
          ) : (
            <Search className="h-4 w-4 shrink-0 text-zinc-400" />
          )}
          <input
            ref={inputRef}
            type="text"
            value={promptMode ? promptValue : query}
            onChange={(e) =>
              promptMode ? setPromptValue(e.target.value) : setQuery(e.target.value)
            }
            placeholder={
              promptMode === 'openUrl'
                ? 'Paste media URL (https://, http://127.0.0.1:11470/..., file://)…'
                : promptMode === 'joinRoom'
                  ? 'Paste room code or floatplay://room?... invite link…'
                  : 'Search playback, chapters, audio, queue, rooms…'
            }
            className="w-full bg-transparent text-xs text-zinc-100 placeholder:text-zinc-500 focus:outline-none"
          />
          {promptMode ? (
            <button
              type="button"
              onClick={() => void submitPrompt()}
              className="flex items-center gap-1 rounded-md bg-cyan-500/20 px-2 py-1 text-[11px] font-medium text-cyan-300 hover:bg-cyan-500/30"
            >
              <CornerDownLeft className="h-3 w-3" />
              Go
            </button>
          ) : (
            <kbd className="rounded border border-white/15 bg-white/5 px-1.5 py-0.5 text-[10px] font-mono text-zinc-400">
              ESC
            </kbd>
          )}
          <button
            type="button"
            aria-label="Close palette"
            onClick={onClose}
            className="rounded-md p-1 text-zinc-400 hover:bg-white/10 hover:text-zinc-100"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>

        {/* Category filter pills */}
        {!promptMode && (
          <div className="fp-scroll flex gap-1 overflow-x-auto border-b border-white/10 px-3 py-1.5">
            {(Object.keys(CATEGORY_LABELS) as Array<CommandCategory | 'all'>).map(
              (cat) => (
                <button
                  key={cat}
                  type="button"
                  onClick={() => setCategoryFilter(cat)}
                  className={`shrink-0 rounded-full px-2 py-0.5 text-[10px] font-medium transition-colors ${
                    categoryFilter === cat
                      ? 'bg-cyan-400/20 text-cyan-200 border border-cyan-400/40'
                      : 'text-zinc-400 hover:bg-white/10 hover:text-zinc-200 border border-transparent'
                  }`}
                >
                  {CATEGORY_LABELS[cat]}
                </button>
              ),
            )}
          </div>
        )}

        {/* Command List */}
        {!promptMode && (
          <div className="fp-scroll max-h-[260px] overflow-y-auto p-1.5">
            {filtered.length === 0 ? (
              <div className="px-3 py-6 text-center text-xs text-zinc-500">
                No matching actions for “{query}”.
              </div>
            ) : (
              filtered.map((cmd, idx) => {
                const isSelected = idx === selectedIndex;
                return (
                  <button
                    key={cmd.id}
                    ref={(el) => {
                      itemRefs.current[idx] = el;
                    }}
                    type="button"
                    disabled={cmd.disabled}
                    onMouseEnter={() => setSelectedIndex(idx)}
                    onClick={() => void executeCommand(cmd)}
                    className={`flex w-full items-center justify-between gap-2 rounded-xl px-2.5 py-2 text-left transition-colors ${
                      cmd.disabled
                        ? 'cursor-not-allowed opacity-45'
                        : isSelected
                          ? 'bg-white/12 text-white'
                          : 'text-zinc-200 hover:bg-white/8'
                    }`}
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5">
                        <span className="truncate text-xs font-medium">
                          {cmd.title}
                        </span>
                        {cmd.active && (
                          <Check className="h-3.5 w-3.5 shrink-0 text-cyan-400" />
                        )}
                      </div>
                      {cmd.subtitle && (
                        <div className="truncate text-[10px] text-zinc-400">
                          {cmd.subtitle}
                        </div>
                      )}
                    </div>

                    <div className="flex shrink-0 items-center gap-1.5">
                      <span
                        className={`rounded-md border px-1.5 py-0.5 text-[9px] font-semibold uppercase tracking-wider ${
                          CATEGORY_BADGE_STYLES[cmd.category]
                        }`}
                      >
                        {cmd.category}
                      </span>
                      {cmd.shortcut && (
                        <kbd className="rounded border border-white/15 bg-white/5 px-1.5 py-0.5 text-[10px] font-mono text-zinc-300">
                          {cmd.shortcut}
                        </kbd>
                      )}
                    </div>
                  </button>
                );
              })
            )}
          </div>
        )}
      </div>
    </div>
  );
}
