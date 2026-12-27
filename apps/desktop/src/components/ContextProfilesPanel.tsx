import { useState, type FormEvent } from 'react';
import {
  BookmarkPlus,
  Check,
  Globe,
  RotateCcw,
  Save,
  SlidersHorizontal,
  Sparkles,
  Trash2,
  Tv,
} from 'lucide-react';
import type {
  ContextProfile,
  ContextProfilesStateDto,
  SaveContextProfileInput,
} from '@floatplay/protocol';
import { CollapsibleSection } from './CollapsibleSection.tsx';
import {
  formatProfileKeyTypeLabel,
  sortContextProfiles,
  summarizeProfileModifiers,
} from '../lib/queueProfiles.ts';

export interface ContextProfilesPanelProps {
  profilesState: ContextProfilesStateDto;
  onSave: (input: SaveContextProfileInput) => void | Promise<unknown>;
  onDelete: (id: string) => void | Promise<unknown>;
  onApply: (id: string | null) => void | Promise<unknown>;
  defaultOpen?: boolean;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
}

export function ContextProfilesPanel({
  profilesState,
  onSave,
  onDelete,
  onApply,
  defaultOpen = false,
  open,
  onOpenChange,
}: ContextProfilesPanelProps) {
  const [presetName, setPresetName] = useState('');
  const [includeCrop, setIncludeCrop] = useState(false);

  const sortedProfiles = sortContextProfiles(profilesState.profiles);
  const activeProfile: ContextProfile | null =
    profilesState.activeProfileId
      ? profilesState.profiles.find((p) => p.id === profilesState.activeProfileId) ?? null
      : null;

  const canSaveDomain = Boolean(profilesState.currentDomain?.trim());
  const canSaveImdb = Boolean(profilesState.currentImdbId?.trim());

  const handleSaveCurrentDomain = () => {
    const domain = profilesState.currentDomain?.trim();
    if (!domain) return;
    void onSave({
      keyType: 'domain',
      key: domain,
      name: domain,
      includeCrop,
    });
  };

  const handleSaveCurrentTitle = () => {
    const imdbId = profilesState.currentImdbId?.trim();
    if (!imdbId) return;
    void onSave({
      keyType: 'imdb',
      key: imdbId,
      name: profilesState.currentTitle?.trim() || imdbId.toUpperCase(),
      includeCrop,
    });
  };

  const handleUpdateActive = () => {
    if (!activeProfile) return;
    void onSave({
      id: activeProfile.id,
      keyType: activeProfile.keyType,
      key: activeProfile.key,
      name: activeProfile.name,
      includeCrop: includeCrop || activeProfile.modifiers.crop !== undefined,
      autoSkipCategories: activeProfile.autoSkipCategories ?? null,
      preferredAudioLang: activeProfile.preferredAudioLang ?? null,
      preferredSubLang: activeProfile.preferredSubLang ?? null,
    });
  };

  const handleSavePreset = (e: FormEvent) => {
    e.preventDefault();
    const clean = presetName.trim();
    if (!clean) return;
    void onSave({
      keyType: 'preset',
      key: clean.toLowerCase().replace(/\s+/g, '-'),
      name: clean,
      includeCrop,
    });
    setPresetName('');
  };

  return (
    <CollapsibleSection
      title="Auto-Profiles"
      icon={<SlidersHorizontal className="h-3.5 w-3.5 text-violet-300" />}
      count={profilesState.profiles.length > 0 ? profilesState.profiles.length : undefined}
      summary={
        activeProfile
          ? `Active: ${activeProfile.name}${profilesState.activeProfileDirty ? ' (edited)' : ''}`
          : 'Auto-apply modifiers per site or title'
      }
      badge={
        activeProfile ? (
          <span
            className={`rounded px-1 py-0.5 text-[9px] font-semibold ${
              profilesState.activeProfileDirty
                ? 'bg-amber-400/20 text-amber-200'
                : 'bg-emerald-400/20 text-emerald-200'
            }`}
          >
            {profilesState.activeProfileDirty ? 'Modified' : 'Active'}
          </span>
        ) : undefined
      }
      defaultOpen={defaultOpen}
      open={open}
      onOpenChange={onOpenChange}
    >
      <div className="space-y-2">
        {/* Active profile actions */}
        {activeProfile && (
          <div className="flex items-center justify-between gap-1.5 rounded-lg border border-violet-400/25 bg-violet-500/10 px-2 py-1.5">
            <div className="min-w-0 flex-1">
              <div className="truncate text-[11px] font-medium text-violet-100">
                {activeProfile.name}
              </div>
              <div className="text-[9.5px] text-violet-200/70">
                {formatProfileKeyTypeLabel(activeProfile.keyType)} · {activeProfile.key}
              </div>
            </div>
            <div className="flex shrink-0 items-center gap-1">
              {profilesState.activeProfileDirty && (
                <button
                  type="button"
                  onClick={handleUpdateActive}
                  title="Update active profile with current modifiers"
                  className="flex items-center gap-0.5 rounded-md bg-amber-400/20 px-1.5 py-0.5 text-[10px] font-medium text-amber-200 hover:bg-amber-400/30"
                >
                  <Save className="h-3 w-3" />
                  Update
                </button>
              )}
              <button
                type="button"
                onClick={() => void onApply(null)}
                title="Revert to global default modifiers"
                className="flex items-center gap-0.5 rounded-md border border-white/10 bg-white/[0.06] px-1.5 py-0.5 text-[10px] font-medium text-zinc-200 hover:bg-white/12"
              >
                <RotateCcw className="h-3 w-3" />
                Global
              </button>
            </div>
          </div>
        )}

        {/* Quick save buttons for current site / title */}
        <div className="flex flex-wrap items-center gap-1">
          {canSaveDomain && (
            <button
              type="button"
              onClick={handleSaveCurrentDomain}
              className="flex min-w-0 flex-1 items-center justify-center gap-1 rounded-lg border border-cyan-400/30 bg-cyan-500/12 px-2 py-1 text-[10px] font-medium text-cyan-200 transition-colors hover:bg-cyan-500/22"
            >
              <Globe className="h-3 w-3 shrink-0" />
              <span className="truncate">Save for {profilesState.currentDomain}</span>
            </button>
          )}
          {canSaveImdb && (
            <button
              type="button"
              onClick={handleSaveCurrentTitle}
              className="flex min-w-0 flex-1 items-center justify-center gap-1 rounded-lg border border-violet-400/30 bg-violet-500/12 px-2 py-1 text-[10px] font-medium text-violet-200 transition-colors hover:bg-violet-500/22"
            >
              <Tv className="h-3 w-3 shrink-0" />
              <span className="truncate">Save for Title</span>
            </button>
          )}
        </div>

        {/* Save named preset */}
        <form onSubmit={handleSavePreset} className="flex items-center gap-1">
          <input
            type="text"
            value={presetName}
            onChange={(e) => setPresetName(e.target.value)}
            placeholder="Save current as preset…"
            aria-label="New profile preset name"
            className="h-7 min-w-0 flex-1 rounded-lg border border-white/10 bg-black/40 px-2 text-[11px] text-zinc-100 placeholder:text-zinc-500 focus:border-violet-400/50 focus:outline-none"
          />
          <button
            type="submit"
            disabled={!presetName.trim()}
            aria-label="Save named preset"
            className="flex h-7 shrink-0 items-center gap-1 rounded-lg border border-white/12 bg-white/[0.06] px-2 text-[10px] font-medium text-zinc-100 hover:bg-white/12 disabled:opacity-40"
          >
            <BookmarkPlus className="h-3 w-3" />
            Save
          </button>
        </form>

        <label className="flex cursor-pointer items-center gap-1.5 text-[10px] text-zinc-400">
          <input
            type="checkbox"
            checked={includeCrop}
            onChange={(e) => setIncludeCrop(e.target.checked)}
            className="h-3 w-3 rounded border-white/20 bg-black/40 accent-cyan-400"
          />
          <span>Include crop setting (volume &amp; sync delays stay independent)</span>
        </label>

        {/* Saved profiles list */}
        {sortedProfiles.length === 0 ? (
          <div className="rounded-lg border border-dashed border-white/10 bg-black/20 px-2.5 py-2.5 text-center text-[10.5px] text-zinc-400">
            No saved profiles yet. Adjust speed, shaders, EQ, or subtitle style and save them above.
          </div>
        ) : (
          <div className="fp-scroll max-h-40 space-y-1 overflow-y-auto pr-0.5">
            {sortedProfiles.map((profile) => {
              const isActive = profile.id === profilesState.activeProfileId;
              const chips = summarizeProfileModifiers(profile.modifiers);
              const Icon =
                profile.keyType === 'imdb'
                  ? Tv
                  : profile.keyType === 'domain'
                    ? Globe
                    : Sparkles;

              return (
                <div
                  key={profile.id}
                  className={`flex items-start gap-1.5 rounded-lg border px-2 py-1.5 transition-colors ${
                    isActive
                      ? 'border-violet-400/45 bg-violet-500/12'
                      : 'border-white/8 bg-white/[0.03] hover:bg-white/[0.06]'
                  }`}
                >
                  <Icon className="mt-0.5 h-3 w-3 shrink-0 text-zinc-400" />
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-1">
                      <span className="truncate text-[11px] font-medium text-zinc-100">
                        {profile.name}
                      </span>
                      <span className="shrink-0 rounded bg-white/10 px-1 text-[8.5px] uppercase text-zinc-300">
                        {formatProfileKeyTypeLabel(profile.keyType)}
                      </span>
                    </div>
                    {chips.length > 0 ? (
                      <div className="mt-0.5 flex flex-wrap gap-1">
                        {chips.map((chip) => (
                          <span
                            key={chip}
                            className="rounded border border-white/8 bg-black/30 px-1 py-px text-[9px] text-zinc-300"
                          >
                            {chip}
                          </span>
                        ))}
                      </div>
                    ) : (
                      <div className="mt-0.5 text-[9px] text-zinc-500">Default modifiers</div>
                    )}
                  </div>
                  <div className="flex shrink-0 items-center gap-0.5">
                    <button
                      type="button"
                      aria-label={isActive ? `${profile.name} active` : `Apply ${profile.name}`}
                      title={isActive ? 'Currently applied' : 'Apply profile'}
                      onClick={() => void onApply(isActive ? null : profile.id)}
                      className={`rounded px-1.5 py-0.5 text-[10px] font-medium transition-colors ${
                        isActive
                          ? 'bg-emerald-500/20 text-emerald-200'
                          : 'bg-white/[0.06] text-zinc-200 hover:bg-cyan-500/20 hover:text-cyan-100'
                      }`}
                    >
                      {isActive ? <Check className="h-3 w-3" /> : 'Apply'}
                    </button>
                    <button
                      type="button"
                      aria-label={`Delete ${profile.name}`}
                      title="Delete profile"
                      onClick={() => void onDelete(profile.id)}
                      className="rounded p-0.5 text-zinc-400 hover:bg-rose-500/20 hover:text-rose-300"
                    >
                      <Trash2 className="h-3 w-3" />
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>
    </CollapsibleSection>
  );
}

export default ContextProfilesPanel;
