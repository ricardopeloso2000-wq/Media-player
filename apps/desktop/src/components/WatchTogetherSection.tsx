import { useEffect, useState } from 'react';
import {
  AlertTriangle,
  Check,
  Copy,
  Crown,
  Globe,
  Link2,
  Loader2,
  LogOut,
  RefreshCw,
  Shield,
  Users,
  Wifi,
  WifiOff,
} from 'lucide-react';
import { CollapsibleSection } from './CollapsibleSection.tsx';

export type WatchTogetherStatus =
  | 'disconnected'
  | 'connecting'
  | 'connected'
  | 'reconnecting'
  | 'error';

export type WatchTogetherControlMode = 'anyone' | 'host_only';

export type WatchTogetherSyncCorrection =
  | 'none'
  | 'nudge_up'
  | 'nudge_down'
  | 'hard_seek';

export interface WatchTogetherParticipant {
  peerId: string;
  displayName: string;
  isHost: boolean;
  buffering: boolean;
  mediaReady: boolean;
  rttMs?: number | null;
}

export interface WatchTogetherMedia {
  kind: 'stremio' | 'youtube' | 'streamUrl' | 'localFile';
  imdbId?: string;
  season?: number | null;
  episode?: number | null;
  videoId?: string;
  url?: string;
  title?: string | null;
  fileName?: string;
  durationSec?: number | null;
  fileSizeBytes?: number | null;
  isLive?: boolean;
}

export interface WatchTogetherMediaMismatch {
  media: WatchTogetherMedia;
  expectedLabel: string;
  message: string;
  suggestedFileName?: string | null;
}

export interface WatchTogetherToast {
  id: string;
  kind: string;
  actorName: string;
  message: string;
  positionSec?: number | null;
  timestampMs: number;
}

export interface WatchTogetherState {
  status: WatchTogetherStatus;
  roomCode?: string | null;
  displayRoomCode?: string | null;
  inviteUri?: string | null;
  relayUrl?: string | null;
  peerId?: string | null;
  isHost: boolean;
  usingBuiltinRelay: boolean;
  lanExposed: boolean;
  detectedLanIp?: string | null;
  displayName: string;
  customRelayUrl?: string | null;
  controlMode: WatchTogetherControlMode;
  requireToken: boolean;
  joinToken?: string | null;
  participants: WatchTogetherParticipant[];
  bufferingPeers: string[];
  roomPaused: boolean;
  userPaused: boolean;
  roomSpeed: number;
  roomPositionSec: number;
  driftMs: number;
  syncCorrection: WatchTogetherSyncCorrection;
  media?: WatchTogetherMedia | null;
  mediaMismatch?: WatchTogetherMediaMismatch | null;
  lastToast?: WatchTogetherToast | null;
  reconnectAttempt: number;
  rttMs?: number | null;
  error?: string | null;
}

export interface CreateWatchTogetherRoomInput {
  displayName?: string;
  controlMode: WatchTogetherControlMode;
  requireToken: boolean;
  exposeLan: boolean;
  advertiseHost?: string;
  customRelayUrl?: string;
}

export interface JoinWatchTogetherRoomInput {
  inviteOrCode: string;
  relayUrl?: string;
  token?: string;
  displayName?: string;
}

export interface WatchTogetherSectionProps {
  state: WatchTogetherState;
  defaultOpen?: boolean;
  onCreateRoom: (input: CreateWatchTogetherRoomInput) => void | Promise<unknown>;
  onJoinRoom: (input: JoinWatchTogetherRoomInput) => void | Promise<unknown>;
  onLeaveRoom: () => void | Promise<unknown>;
  onSetControlMode: (mode: WatchTogetherControlMode) => void | Promise<unknown>;
  onUpdateSettings: (input: {
    displayName?: string;
    customRelayUrl?: string;
  }) => void | Promise<unknown>;
  onForceResync: () => void | Promise<unknown>;
}

async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

function formatDriftLabel(driftMs: number, correction: WatchTogetherSyncCorrection): string {
  const absSec = (Math.abs(driftMs) / 1000).toFixed(2);
  if (correction === 'nudge_up') return `Catching up +5% (${absSec}s behind)`;
  if (correction === 'nudge_down') return `Slowing −5% (${absSec}s ahead)`;
  if (correction === 'hard_seek') return `Resyncing (${absSec}s)`;
  return `${Math.abs(driftMs)} ms drift`;
}

function statusBadge(status: WatchTogetherStatus): { label: string; className: string } {
  switch (status) {
    case 'connected':
      return {
        label: 'Live',
        className: 'bg-emerald-500/20 text-emerald-300 border-emerald-400/30',
      };
    case 'connecting':
      return {
        label: 'Joining…',
        className: 'bg-cyan-500/20 text-cyan-200 border-cyan-400/30',
      };
    case 'reconnecting':
      return {
        label: 'Reconnecting',
        className: 'bg-amber-500/20 text-amber-200 border-amber-400/30',
      };
    case 'error':
      return {
        label: 'Error',
        className: 'bg-rose-500/20 text-rose-200 border-rose-400/30',
      };
    default:
      return {
        label: 'Idle',
        className: 'bg-white/8 text-zinc-400 border-white/10',
      };
  }
}

export function WatchTogetherSection({
  state,
  defaultOpen = true,
  onCreateRoom,
  onJoinRoom,
  onLeaveRoom,
  onSetControlMode,
  onUpdateSettings,
  onForceResync,
}: WatchTogetherSectionProps) {
  const [nameDraft, setNameDraft] = useState(state.displayName || 'Guest');
  const [customRelayDraft, setCustomRelayDraft] = useState(state.customRelayUrl ?? '');
  const [advertiseHostDraft, setAdvertiseHostDraft] = useState('');
  const [exposeLan, setExposeLan] = useState(true);
  const [requireToken, setRequireToken] = useState(true);
  const [createControlMode, setCreateControlMode] =
    useState<WatchTogetherControlMode>('anyone');
  const [inviteDraft, setInviteDraft] = useState('');
  const [joinTokenDraft, setJoinTokenDraft] = useState('');
  const [mode, setMode] = useState<'create' | 'join'>('create');
  const [busy, setBusy] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);
  const [copiedTarget, setCopiedTarget] = useState<'code' | 'link' | null>(null);
  const [relayAdvancedOpen, setRelayAdvancedOpen] = useState(
    Boolean(state.customRelayUrl),
  );

  useEffect(() => {
    setNameDraft(state.displayName || 'Guest');
  }, [state.displayName]);

  useEffect(() => {
    setCustomRelayDraft(state.customRelayUrl ?? '');
  }, [state.customRelayUrl]);

  useEffect(() => {
    if (!copiedTarget) return;
    const t = setTimeout(() => setCopiedTarget(null), 1800);
    return () => clearTimeout(t);
  }, [copiedTarget]);

  const inRoom =
    state.status === 'connected' ||
    state.status === 'connecting' ||
    state.status === 'reconnecting';
  const badge = statusBadge(state.status);
  const displayError = localError ?? state.error ?? null;

  const runAction = async (fn: () => void | Promise<unknown>) => {
    setLocalError(null);
    setBusy(true);
    try {
      await fn();
    } catch (err) {
      setLocalError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleSaveRelay = () => {
    void runAction(() =>
      onUpdateSettings({
        displayName: nameDraft.trim() || 'Guest',
        customRelayUrl: customRelayDraft.trim(),
      }),
    );
  };

  const handleCreate = () => {
    void runAction(() =>
      onCreateRoom({
        displayName: nameDraft.trim() || 'Guest',
        controlMode: createControlMode,
        requireToken,
        exposeLan: customRelayDraft.trim() ? false : exposeLan,
        advertiseHost: advertiseHostDraft.trim() || undefined,
        customRelayUrl: customRelayDraft.trim() || undefined,
      }),
    );
  };

  const handleJoin = () => {
    const trimmed = inviteDraft.trim();
    if (!trimmed) {
      setLocalError('Paste a room invite link or room code.');
      return;
    }
    void runAction(() =>
      onJoinRoom({
        inviteOrCode: trimmed,
        relayUrl: customRelayDraft.trim() || undefined,
        token: joinTokenDraft.trim() || undefined,
        displayName: nameDraft.trim() || 'Guest',
      }),
    );
  };

  const handleCopy = async (kind: 'code' | 'link', value: string) => {
    if (await copyText(value)) {
      setCopiedTarget(kind);
    }
  };

  const roomCodeText = state.displayRoomCode ?? state.roomCode ?? '';

  return (
    <CollapsibleSection
      title="Watch Together"
      icon={<Users className="h-3.5 w-3.5 text-cyan-300" />}
      count={inRoom ? state.participants.length : undefined}
      summary={
        inRoom
          ? `${roomCodeText || 'Room'} · ${state.isHost ? 'Host' : 'Guest'}`
          : 'Sync playback with friends'
      }
      badge={
        <span
          className={`rounded border px-1.5 py-0.5 text-[9px] font-semibold uppercase tracking-wide ${badge.className}`}
        >
          {badge.label}
        </span>
      }
      defaultOpen={defaultOpen}
      bodyClassName="space-y-2.5 px-2.5 py-2.5"
    >
      {displayError && (
        <div className="flex items-start gap-1.5 rounded-lg border border-rose-400/30 bg-rose-500/10 px-2 py-1.5 text-[10px] text-rose-200">
          <AlertTriangle className="mt-0.5 h-3 w-3 shrink-0 text-rose-300" />
          <span className="min-w-0 flex-1 break-words">{displayError}</span>
        </div>
      )}

      {!inRoom ? (
        <div className="space-y-2">
          {/* Display Name */}
          <label className="block space-y-1">
            <span className="text-[10px] font-medium text-zinc-400">Display Name</span>
            <input
              type="text"
              value={nameDraft}
              maxLength={32}
              placeholder="Your name"
              onChange={(e) => setNameDraft(e.target.value)}
              onBlur={() => {
                if (nameDraft.trim() && nameDraft.trim() !== state.displayName) {
                  void onUpdateSettings({
                    displayName: nameDraft.trim(),
                    customRelayUrl: customRelayDraft.trim(),
                  });
                }
              }}
              className="w-full rounded-lg border border-white/12 bg-black/35 px-2 py-1 text-[11px] text-zinc-100 placeholder:text-zinc-500 focus:border-cyan-400/50 focus:outline-none"
            />
          </label>

          {/* Create / Join Switcher */}
          <div className="grid grid-cols-2 gap-1 rounded-lg border border-white/10 bg-black/30 p-0.5">
            <button
              type="button"
              onClick={() => {
                setMode('create');
                setLocalError(null);
              }}
              className={`rounded-md py-1 text-[10px] font-semibold transition-colors ${
                mode === 'create'
                  ? 'bg-cyan-500/25 text-cyan-100'
                  : 'text-zinc-400 hover:text-zinc-200'
              }`}
            >
              Create Room
            </button>
            <button
              type="button"
              onClick={() => {
                setMode('join');
                setLocalError(null);
              }}
              className={`rounded-md py-1 text-[10px] font-semibold transition-colors ${
                mode === 'join'
                  ? 'bg-cyan-500/25 text-cyan-100'
                  : 'text-zinc-400 hover:text-zinc-200'
              }`}
            >
              Join Room
            </button>
          </div>

          {mode === 'create' ? (
            <div className="space-y-2">
              <div className="flex items-center justify-between gap-2 text-[10px] text-zinc-300">
                <span>Controls</span>
                <div className="flex gap-1">
                  <button
                    type="button"
                    onClick={() => setCreateControlMode('anyone')}
                    className={`rounded px-1.5 py-0.5 text-[10px] font-medium ${
                      createControlMode === 'anyone'
                        ? 'bg-cyan-500/25 text-cyan-100'
                        : 'bg-white/8 text-zinc-400 hover:text-zinc-200'
                    }`}
                  >
                    Anyone
                  </button>
                  <button
                    type="button"
                    onClick={() => setCreateControlMode('host_only')}
                    className={`rounded px-1.5 py-0.5 text-[10px] font-medium ${
                      createControlMode === 'host_only'
                        ? 'bg-cyan-500/25 text-cyan-100'
                        : 'bg-white/8 text-zinc-400 hover:text-zinc-200'
                    }`}
                  >
                    Host only
                  </button>
                </div>
              </div>

              {!customRelayDraft.trim() && (
                <label className="flex items-center justify-between gap-2 text-[10px] text-zinc-300">
                  <span className="flex items-center gap-1">
                    <Globe className="h-3 w-3 text-cyan-300/80" />
                    Allow LAN / Tailscale
                  </span>
                  <input
                    type="checkbox"
                    checked={exposeLan}
                    onChange={(e) => setExposeLan(e.target.checked)}
                    className="h-3.5 w-3.5 accent-cyan-400"
                  />
                </label>
              )}

              <label className="flex items-center justify-between gap-2 text-[10px] text-zinc-300">
                <span className="flex items-center gap-1">
                  <Shield className="h-3 w-3 text-emerald-300/80" />
                  Require invite token
                </span>
                <input
                  type="checkbox"
                  checked={requireToken}
                  onChange={(e) => setRequireToken(e.target.checked)}
                  className="h-3.5 w-3.5 accent-cyan-400"
                />
              </label>

              {!customRelayDraft.trim() && exposeLan && (
                <input
                  type="text"
                  value={advertiseHostDraft}
                  placeholder={
                    state.detectedLanIp
                      ? `Host IP (${state.detectedLanIp})`
                      : 'Optional LAN / Tailscale IP'
                  }
                  onChange={(e) => setAdvertiseHostDraft(e.target.value)}
                  className="w-full rounded-lg border border-white/10 bg-black/30 px-2 py-1 text-[10px] text-zinc-200 placeholder:text-zinc-500 focus:border-cyan-400/50 focus:outline-none"
                />
              )}

              <button
                type="button"
                disabled={busy}
                onClick={handleCreate}
                className="flex w-full items-center justify-center gap-1.5 rounded-lg bg-cyan-500 px-2.5 py-1.5 text-[11px] font-semibold text-zinc-950 transition-colors hover:bg-cyan-400 disabled:opacity-60"
              >
                {busy && <Loader2 className="h-3 w-3 animate-spin" />}
                Create Room
              </button>
            </div>
          ) : (
            <div className="space-y-2">
              <input
                type="text"
                value={inviteDraft}
                placeholder="floatplay://room?code=... or K7M-9P2"
                onChange={(e) => setInviteDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') handleJoin();
                }}
                className="w-full rounded-lg border border-white/12 bg-black/35 px-2 py-1 text-[11px] text-zinc-100 placeholder:text-zinc-500 focus:border-cyan-400/50 focus:outline-none"
              />
              {!inviteDraft.trim().toLowerCase().startsWith('floatplay://') && (
                <input
                  type="text"
                  value={joinTokenDraft}
                  placeholder="Invite token (if required)"
                  onChange={(e) => setJoinTokenDraft(e.target.value)}
                  className="w-full rounded-lg border border-white/10 bg-black/30 px-2 py-1 text-[10px] text-zinc-200 placeholder:text-zinc-500 focus:border-cyan-400/50 focus:outline-none"
                />
              )}
              <button
                type="button"
                disabled={busy}
                onClick={handleJoin}
                className="flex w-full items-center justify-center gap-1.5 rounded-lg bg-cyan-500 px-2.5 py-1.5 text-[11px] font-semibold text-zinc-950 transition-colors hover:bg-cyan-400 disabled:opacity-60"
              >
                {busy && <Loader2 className="h-3 w-3 animate-spin" />}
                Join Room
              </button>
            </div>
          )}

          {/* Custom Relay Settings */}
          <CollapsibleSection
            variant="nested"
            title="Relay Server"
            summary={customRelayDraft.trim() ? 'Custom ws/wss relay' : 'Built-in LAN relay'}
            open={relayAdvancedOpen}
            onOpenChange={setRelayAdvancedOpen}
            bodyClassName="space-y-1.5 px-2 py-2"
          >
            <input
              type="text"
              value={customRelayDraft}
              placeholder="wss://relay.example.com/wt/ws (optional)"
              onChange={(e) => setCustomRelayDraft(e.target.value)}
              className="w-full rounded border border-white/12 bg-black/35 px-2 py-1 font-mono text-[10px] text-zinc-200 placeholder:text-zinc-500 focus:border-cyan-400/50 focus:outline-none"
            />
            <div className="flex items-center justify-between gap-2">
              <span className="text-[9px] text-zinc-400">
                Leave empty to host directly on port 21471.
              </span>
              <button
                type="button"
                onClick={handleSaveRelay}
                className="shrink-0 rounded bg-white/10 px-2 py-0.5 text-[10px] font-medium text-zinc-200 hover:bg-white/20"
              >
                Save
              </button>
            </div>
          </CollapsibleSection>
        </div>
      ) : (
        <div className="space-y-2.5">
          {/* Room Code & Invite Copy */}
          <div className="flex items-center justify-between gap-2 rounded-lg border border-cyan-400/20 bg-cyan-500/[0.07] px-2.5 py-2">
            <div className="min-w-0">
              <div className="text-[9px] uppercase tracking-wider text-cyan-300/80">
                Room Code
              </div>
              <div className="truncate font-mono text-sm font-bold tracking-widest text-white">
                {roomCodeText || '••••••'}
              </div>
            </div>
            <div className="flex shrink-0 items-center gap-1">
              {roomCodeText && (
                <button
                  type="button"
                  title="Copy room code"
                  aria-label="Copy room code"
                  onClick={() => void handleCopy('code', state.roomCode ?? roomCodeText)}
                  className="flex items-center gap-1 rounded bg-white/10 px-2 py-1 text-[10px] font-medium text-zinc-200 hover:bg-white/20"
                >
                  {copiedTarget === 'code' ? (
                    <Check className="h-3 w-3 text-emerald-300" />
                  ) : (
                    <Copy className="h-3 w-3" />
                  )}
                  {copiedTarget === 'code' ? 'Copied' : 'Code'}
                </button>
              )}
              {state.inviteUri && (
                <button
                  type="button"
                  title="Copy floatplay://room invite link"
                  aria-label="Copy invite link"
                  onClick={() => void handleCopy('link', state.inviteUri!)}
                  className="flex items-center gap-1 rounded bg-cyan-500/25 px-2 py-1 text-[10px] font-semibold text-cyan-100 hover:bg-cyan-500/35"
                >
                  {copiedTarget === 'link' ? (
                    <Check className="h-3 w-3 text-emerald-300" />
                  ) : (
                    <Link2 className="h-3 w-3" />
                  )}
                  {copiedTarget === 'link' ? 'Copied' : 'Invite'}
                </button>
              )}
            </div>
          </div>

          {/* Sync Diagnostics */}
          <div className="flex flex-wrap items-center justify-between gap-1.5 rounded-lg border border-white/8 bg-black/25 px-2 py-1.5 text-[10px]">
            <span className="flex items-center gap-1 text-zinc-300">
              {state.status === 'connected' ? (
                <Wifi className="h-3 w-3 text-emerald-300" />
              ) : (
                <WifiOff className="h-3 w-3 text-amber-300" />
              )}
              {state.status === 'reconnecting'
                ? `Reconnecting (${state.reconnectAttempt})…`
                : formatDriftLabel(state.driftMs, state.syncCorrection)}
            </span>
            <span className="font-mono text-[9px] text-zinc-400">
              {state.rttMs != null ? `${state.rttMs} ms` : '—'}
              {state.usingBuiltinRelay
                ? state.lanExposed
                  ? ' · LAN'
                  : ' · Local'
                : ' · Relay'}
            </span>
          </div>

          {/* Buffering Status */}
          {state.bufferingPeers.length > 0 && (
            <div className="flex items-center gap-1.5 rounded-lg border border-amber-400/30 bg-amber-500/10 px-2 py-1.5 text-[10px] text-amber-200">
              <Loader2 className="h-3 w-3 shrink-0 animate-spin" />
              <span className="truncate">
                Waiting for {state.bufferingPeers.join(', ')}…
              </span>
            </div>
          )}

          {/* Media Mismatch Prompt */}
          {state.mediaMismatch && (
            <div className="space-y-1 rounded-lg border border-amber-400/35 bg-amber-500/10 px-2 py-1.5 text-[10px] text-amber-100">
              <div className="flex items-center gap-1 font-semibold text-amber-200">
                <AlertTriangle className="h-3 w-3 shrink-0" />
                Media needed
              </div>
              <p className="break-words text-amber-100/90">{state.mediaMismatch.message}</p>
            </div>
          )}

          {/* Host-Only Control Mode */}
          <div className="flex items-center justify-between gap-2 text-[10px] text-zinc-300">
            <span className="flex items-center gap-1">
              <Shield className="h-3 w-3 text-zinc-400" />
              Playback Controls
            </span>
            {state.isHost ? (
              <div className="flex gap-1">
                <button
                  type="button"
                  onClick={() => void runAction(() => onSetControlMode('anyone'))}
                  className={`rounded px-1.5 py-0.5 text-[10px] font-medium ${
                    state.controlMode === 'anyone'
                      ? 'bg-cyan-500/25 text-cyan-100'
                      : 'bg-white/8 text-zinc-400 hover:text-zinc-200'
                  }`}
                >
                  Anyone
                </button>
                <button
                  type="button"
                  onClick={() => void runAction(() => onSetControlMode('host_only'))}
                  className={`rounded px-1.5 py-0.5 text-[10px] font-medium ${
                    state.controlMode === 'host_only'
                      ? 'bg-cyan-500/25 text-cyan-100'
                      : 'bg-white/8 text-zinc-400 hover:text-zinc-200'
                  }`}
                >
                  Host only
                </button>
              </div>
            ) : (
              <span className="rounded bg-white/8 px-1.5 py-0.5 text-[9px] font-medium text-zinc-300">
                {state.controlMode === 'host_only' ? 'Host only' : 'Anyone'}
              </span>
            )}
          </div>

          {/* Participant List */}
          <div className="space-y-1">
            <div className="text-[9px] font-semibold uppercase tracking-wider text-zinc-400">
              Participants ({state.participants.length})
            </div>
            <ul className="fp-scroll max-h-28 space-y-1 overflow-y-auto pr-0.5">
              {state.participants.map((peer) => {
                const isSelf = state.peerId === peer.peerId;
                return (
                  <li
                    key={peer.peerId}
                    className="flex items-center justify-between gap-2 rounded-md border border-white/8 bg-black/25 px-2 py-1 text-[10px]"
                  >
                    <span className="flex min-w-0 items-center gap-1.5">
                      {peer.isHost ? (
                        <Crown className="h-3 w-3 shrink-0 text-amber-300" />
                      ) : (
                        <span
                          className={`h-1.5 w-1.5 shrink-0 rounded-full ${
                            peer.buffering ? 'bg-amber-400' : 'bg-emerald-400'
                          }`}
                        />
                      )}
                      <span className="truncate font-medium text-zinc-100">
                        {peer.displayName}
                        {isSelf ? ' (you)' : ''}
                      </span>
                    </span>
                    <span className="shrink-0 font-mono text-[9px] text-zinc-400">
                      {peer.buffering
                        ? 'Buffering'
                        : peer.rttMs != null
                          ? `${peer.rttMs} ms`
                          : peer.mediaReady
                            ? 'Ready'
                            : 'Syncing'}
                    </span>
                  </li>
                );
              })}
            </ul>
          </div>

          {/* Actions */}
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              disabled={busy || state.status !== 'connected'}
              onClick={() => void runAction(onForceResync)}
              className="flex flex-1 items-center justify-center gap-1 rounded-lg border border-white/12 bg-white/8 px-2 py-1 text-[10px] font-medium text-zinc-200 hover:bg-white/15 disabled:opacity-50"
            >
              <RefreshCw className="h-3 w-3" />
              Resync
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() => void runAction(onLeaveRoom)}
              className="flex flex-1 items-center justify-center gap-1 rounded-lg border border-rose-400/25 bg-rose-500/15 px-2 py-1 text-[10px] font-semibold text-rose-200 hover:bg-rose-500/25 disabled:opacity-50"
            >
              <LogOut className="h-3 w-3" />
              Leave
            </button>
          </div>
        </div>
      )}
    </CollapsibleSection>
  );
}
