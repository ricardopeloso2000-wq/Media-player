import { useCallback, useEffect, useRef, useState } from 'react';
import {
  getBrowserApi,
  readStorageKeySafe,
  requestHostPermissionDetailed,
  sendRuntimeMessageSafe,
} from '../lib/browserApi.ts';
import type {
  AddToQueueResult,
  ControlAction,
  ExtensionRuntimeMessage,
  PopOutResult,
  TabInspectionResponse,
} from '../lib/messages.ts';

function getTabHostLabel(url?: string | null): string | null {
  if (!url || !/^https?:\/\//i.test(url)) {
    return null;
  }
  try {
    return new URL(url).hostname.replace(/^www\./i, '');
  } catch {
    return null;
  }
}

function makePermissionNonce(): string {
  return `${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

function formatTime(sec: number): string {
  if (!Number.isFinite(sec) || sec < 0) {
    return '0:00';
  }
  const whole = Math.floor(sec);
  const h = Math.floor(whole / 3600);
  const m = Math.floor((whole % 3600) / 60);
  const s = whole % 60;
  if (h > 0) {
    return `${h}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`;
  }
  return `${m}:${String(s).padStart(2, '0')}`;
}

async function sendRuntime<T>(msg: ExtensionRuntimeMessage): Promise<T> {
  const res = await sendRuntimeMessageSafe<T>(msg);
  if (res === undefined) {
    throw new Error('Unable to reach extension background');
  }
  return res;
}

export function Popup() {
  const [info, setInfo] = useState<TabInspectionResponse | null>(null);
  const [selectedStreamUrl, setSelectedStreamUrl] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [queueBusy, setQueueBusy] = useState(false);
  const [statusNote, setStatusNote] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [extensionEnabled, setExtensionEnabled] = useState(true);
  const [powerBusy, setPowerBusy] = useState(false);
  const [permBusy, setPermBusy] = useState(false);
  const refreshInFlightRef = useRef(false);

  useEffect(() => {
    const api = getBrowserApi();
    void readStorageKeySafe(api?.storage?.local, 'extensionEnabled').then((result) => {
      if (typeof result?.extensionEnabled === 'boolean') {
        setExtensionEnabled(result.extensionEnabled);
      }
    });
  }, []);

  const refresh = useCallback(async () => {
    refreshInFlightRef.current = true;
    try {
      const response = await sendRuntime<TabInspectionResponse>({
        type: 'floatplay:getTabInfo',
      });
      setInfo(response);
      if (typeof response.extensionEnabled === 'boolean') {
        setExtensionEnabled(response.extensionEnabled);
      }
      setErrorMsg(null);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Unable to query extension background');
    } finally {
      refreshInFlightRef.current = false;
      setLoading(false);
    }
  }, []);

  const handleTogglePower = async () => {
    const next = !extensionEnabled;
    setPowerBusy(true);
    setErrorMsg(null);
    setStatusNote(null);
    setExtensionEnabled(next);
    try {
      const res = await sendRuntime<{ ok: boolean; extensionEnabled?: boolean }>({
        type: 'floatplay:setExtensionEnabled',
        enabled: next,
      });
      const applied = typeof res?.extensionEnabled === 'boolean' ? res.extensionEnabled : next;
      setExtensionEnabled(applied);
      setStatusNote(
        applied
          ? 'FloatPlay extension powered ON — PiP blocking & stream sniffing active'
          : 'FloatPlay extension powered OFF — native browser PiP restored',
      );
      await refresh();
    } catch (err) {
      setExtensionEnabled(!next);
      setErrorMsg(err instanceof Error ? err.message : 'Failed to toggle extension power');
    } finally {
      setPowerBusy(false);
    }
  };

  const handleRequestAllSites = async () => {
    setPermBusy(true);
    setErrorMsg(null);
    setStatusNote(null);
    try {
      const res = await requestHostPermissionDetailed(getBrowserApi(), ['<all_urls>']);
      if (res.granted) {
        setStatusNote('Site access granted across all sites');
        await refresh();
      } else if (!res.error) {
        setErrorMsg('Site access denied — allow access in your browser add-on settings.');
      } else {
        setErrorMsg(`Could not request site access: ${res.error}`);
      }
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Failed to request site access');
    } finally {
      setPermBusy(false);
    }
  };

  useEffect(() => {
    void refresh();
    const timer = setInterval(() => {
      if (!refreshInFlightRef.current) {
        void refresh();
      }
    }, 1500);
    return () => clearInterval(timer);
  }, [refresh]);

  const executePopOut = async () => {
    const res = await sendRuntime<PopOutResult>({
      type: 'floatplay:popOut',
      ensureScripts: true,
      ...(selectedStreamUrl ? { preferredStreamUrl: selectedStreamUrl } : {}),
    });
    if (!res.ok) {
      setErrorMsg(res.error ?? 'Failed to open tab in FloatPlay');
    } else {
      setStatusNote(
        res.resolveWithYtdlp
          ? 'Sent page URL to FloatPlay (yt-dlp extraction)'
          : 'Opened stream in FloatPlay',
      );
      await refresh();
    }
  };

  const executeAddToQueue = async () => {
    const res = await sendRuntime<AddToQueueResult>({
      type: 'floatplay:addToQueue',
      ensureScripts: true,
      ...(selectedStreamUrl ? { preferredStreamUrl: selectedStreamUrl } : {}),
    });
    if (!res.ok) {
      setErrorMsg(res.error ?? 'Failed to add tab to FloatPlay Queue');
    } else {
      setStatusNote(
        res.queueLength !== undefined
          ? `Added to FloatPlay Queue (${res.queueLength} item${res.queueLength === 1 ? '' : 's'})`
          : 'Added to FloatPlay Queue',
      );
      await refresh();
    }
  };

  const runActionWithHostPermission = async (
    action: 'popOut' | 'addToQueue',
    exec: () => Promise<void>,
  ) => {
    const needsPerm = Boolean(info?.hostPermissionMissing);
    const originPattern = info?.tabOriginPattern;
    const hostLabel = getTabHostLabel(info?.tabUrl) ?? 'this site';

    if (!needsPerm) {
      await exec();
      return;
    }

    // CRITICAL (Firefox MV3): requestHostPermissionDetailed MUST be the first synchronous
    // call inside the click handler with NO await before it so the user gesture is preserved.
    const origins = originPattern ? [originPattern] : ['<all_urls>'];
    const nonce = makePermissionNonce();
    const permPromise = requestHostPermissionDetailed(getBrowserApi(), origins);

    // Same tick (before awaiting permPromise): arm background continuation in case Firefox's
    // permission doorhanger steals focus and closes the popup before this handler resumes.
    const armed = Boolean(typeof info?.tabId === 'number' && originPattern);
    if (armed && info && typeof info.tabId === 'number' && originPattern) {
      void sendRuntimeMessageSafe({
        type: 'floatplay:armPendingPermissionAction',
        pending: {
          nonce,
          action,
          tabId: info.tabId,
          originPattern,
          ...(selectedStreamUrl ? { preferredStreamUrl: selectedStreamUrl } : {}),
          expiresAt: Date.now() + 60_000,
        },
      } satisfies ExtensionRuntimeMessage);
    }

    const permRes = await permPromise;
    if (permRes.granted) {
      if (armed) {
        const clearRes = await sendRuntimeMessageSafe<{ ok?: boolean; cleared?: boolean }>({
          type: 'floatplay:clearPendingPermissionAction',
          nonce,
        } satisfies ExtensionRuntimeMessage);
        if (clearRes && clearRes.cleared === false) {
          setStatusNote(
            action === 'popOut'
              ? 'Site access granted — opening in FloatPlay'
              : 'Site access granted — added to FloatPlay Queue',
          );
          await refresh();
          return;
        }
      }
      await exec();
      return;
    }

    if (armed) {
      void sendRuntimeMessageSafe({
        type: 'floatplay:clearPendingPermissionAction',
        nonce,
      } satisfies ExtensionRuntimeMessage);
    }

    if (!permRes.error) {
      setErrorMsg(
        `Site access denied — allow access for ${hostLabel} to ${
          action === 'popOut' ? 'pop out' : 'queue'
        } videos.`,
      );
      return;
    }

    // Chrome MV3 rejects permissions.request for non-optional host_permissions; fall back to
    // activeTab seamlessly so the click still works immediately.
    await exec();
  };

  const handlePopOut = () => {
    setBusy(true);
    setErrorMsg(null);
    setStatusNote(null);
    void runActionWithHostPermission('popOut', executePopOut)
      .catch((err) => {
        setErrorMsg(err instanceof Error ? err.message : 'Pop-out failed');
      })
      .finally(() => {
        setBusy(false);
      });
  };

  const handleAddToQueue = () => {
    setQueueBusy(true);
    setErrorMsg(null);
    setStatusNote(null);
    void runActionWithHostPermission('addToQueue', executeAddToQueue)
      .catch((err) => {
        setErrorMsg(err instanceof Error ? err.message : 'Add to queue failed');
      })
      .finally(() => {
        setQueueBusy(false);
      });
  };

  const runControl = async (action: ControlAction) => {
    setErrorMsg(null);
    try {
      const res = await sendRuntime<{ ok: boolean; error?: string }>({
        type: 'floatplay:control',
        action,
      });
      if (!res.ok) {
        setErrorMsg(res.error ?? 'Command failed');
      } else {
        await refresh();
      }
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Command failed');
    }
  };

  const pb = info?.playbackState;
  const statusClass = info?.authRequiredOrigin
    ? 'warn'
    : info?.connected
      ? 'online'
      : info?.available
        ? 'warn'
        : 'offline';
  const statusLabel = info?.authRequiredOrigin
    ? 'Approval Pending'
    : info?.connected
      ? 'Connected'
      : info?.available
        ? 'Connecting...'
        : 'Desktop Standby';

  const currentSpeed = pb?.modifiers.speed ?? 1.0;
  const currentOpacity = pb?.opacity ?? 1.0;
  const currentMode = pb?.windowMode ?? 'overlay';
  const isFullscreen = currentMode === 'fullscreen';
  const silenceEnabled = pb?.modifiers.silenceSkip.enabled ?? false;
  const nightModeEnabled = pb?.modifiers.audio.nightMode ?? false;
  const hostLabel = getTabHostLabel(info?.tabUrl);
  const canActOnTab = Boolean(
    info && (info.hostPermissionMissing || (info.tabUrl && /^https?:\/\//i.test(info.tabUrl))),
  );

  return (
    <div className="popup-shell">
      <header className="header-row">
        <div className="brand">
          <span className={`brand-dot ${extensionEnabled ? '' : 'off'}`} />
          <span>FloatPlay</span>
        </div>
        <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
          <span className={`status-badge ${statusClass}`}>
            <span className="status-dot" />
            <span>{statusLabel}</span>
          </span>
          <button
            type="button"
            className="mini-btn"
            style={{ flex: 'none', minWidth: 'auto', padding: '3px 8px' }}
            onClick={() => void runControl({ kind: 'reconnect' })}
            title="Refresh / Reconnect"
          >
            ↻
          </button>
          <button
            type="button"
            className={`power-btn ${extensionEnabled ? 'on' : 'off'}`}
            disabled={powerBusy}
            onClick={() => void handleTogglePower()}
            title={
              extensionEnabled
                ? 'Power off FloatPlay extension'
                : 'Power on FloatPlay extension'
            }
            aria-label={
              extensionEnabled
                ? 'Power off FloatPlay extension'
                : 'Power on FloatPlay extension'
            }
            aria-pressed={extensionEnabled}
          >
            <svg
              viewBox="0 0 24 24"
              width="14"
              height="14"
              fill="none"
              stroke="currentColor"
              strokeWidth="2.2"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
            >
              <path d="M18.36 6.64a9 9 0 1 1-12.73 0" />
              <line x1="12" y1="2" x2="12" y2="12" />
            </svg>
          </button>
        </div>
      </header>

      {errorMsg && <div className="error-banner">{errorMsg}</div>}
      {statusNote && (
        <div className="muted-note" style={{ color: '#6ee7b7' }}>
          {statusNote}
        </div>
      )}

      {!extensionEnabled ? (
        <section className="card power-off-card">
          <div className="section-title">
            <span>Power Status</span>
            <span className="chip live">OFF</span>
          </div>
          <div className="power-off-title">FloatPlay Extension Powered Off</div>
          <div className="power-off-desc">
            The overlay pill, stream sniffing, keyboard shortcuts, and PiP blocking are paused.
            Native browser Picture-in-Picture is restored across open tabs.
          </div>
          <button
            type="button"
            className="primary-btn"
            disabled={powerBusy}
            onClick={() => void handleTogglePower()}
          >
            {powerBusy ? 'Powering On...' : 'Power On FloatPlay'}
          </button>
        </section>
      ) : (
        <>
          <section className="card">
            <div className="section-title">
              <span>Active Tab</span>
              {info?.videoState?.hasVideo && (
                <span>
                  {info.videoState.isLive
                    ? '● LIVE'
                    : `${formatTime(info.videoState.currentTime)}${
                        info.videoState.duration > 0
                          ? ` / ${formatTime(info.videoState.duration)}`
                          : ''
                      }`}
                </span>
              )}
            </div>

            <div className="tab-title" title={info?.tabUrl ?? undefined}>
              {loading
                ? 'Inspecting active tab...'
                : info?.tabTitle || info?.tabUrl || 'No active tab'}
            </div>

            <div className="meta-chips">
              {info?.videoState?.isLive && <span className="chip live">LIVE</span>}
              {info?.drmStreamingSite && <span className="chip stremio">DRM Web Overlay</span>}
              {info?.ytdlpPreferred && <span className="chip accent">yt-dlp extractor</span>}
              {info?.stremio?.isStremioWeb && (
                <span className="chip stremio">
                  Stremio Web
                  {info.stremio.imdbId ? ` · ${info.stremio.imdbId}` : ''}
                  {info.stremio.season !== undefined && info.stremio.episode !== undefined
                    ? ` S${String(info.stremio.season).padStart(2, '0')}E${String(
                        info.stremio.episode,
                      ).padStart(2, '0')}`
                    : ''}
                </span>
              )}
              {info?.videoState?.hasVideo && <span className="chip">&lt;video&gt; detected</span>}
              {info && info.streams.length > 0 && (
                <span className="chip accent">{info.streams.length} stream(s) sniffed</span>
              )}
            </div>

            <div style={{ display: 'flex', gap: 6 }}>
              <button
                type="button"
                className="primary-btn"
                style={{ flex: 1 }}
                disabled={loading || busy || queueBusy || !canActOnTab}
                onClick={handlePopOut}
              >
                {busy ? 'Opening FloatPlay...' : 'Pop out to FloatPlay'}
              </button>
              <button
                type="button"
                className="mini-btn"
                style={{ flex: 'none', padding: '0 10px', whiteSpace: 'nowrap' }}
                disabled={loading || busy || queueBusy || !canActOnTab}
                title="Add current tab or selected stream to FloatPlay Up-Next Queue"
                onClick={handleAddToQueue}
              >
                {queueBusy ? 'Adding...' : '+ Queue'}
              </button>
            </div>

            {info?.hostPermissionMissing && (
              <div
                className="muted-note"
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: 8,
                  paddingTop: 2,
                }}
              >
                <span>
                  Site access not granted yet — click to allow on {hostLabel ?? 'this site'}
                </span>
                <button
                  type="button"
                  className="mini-btn"
                  style={{
                    flex: 'none',
                    minWidth: 'auto',
                    padding: '2px 7px',
                    fontSize: 10,
                    whiteSpace: 'nowrap',
                  }}
                  disabled={permBusy}
                  onClick={() => void handleRequestAllSites()}
                >
                  {permBusy ? 'Allowing...' : 'Allow all sites'}
                </button>
              </div>
            )}
          </section>

          <section className="card">
            <div className="section-title">
              <span>Detected Streams &amp; Headers</span>
              {selectedStreamUrl && (
                <button
                  type="button"
                  className="mini-btn"
                  style={{ flex: 'none', minWidth: 'auto', padding: '1px 6px', fontSize: 10 }}
                  onClick={() => setSelectedStreamUrl(null)}
                >
                  Auto
                </button>
              )}
            </div>

            {!info || info.streams.length === 0 ? (
              <div className="muted-note">
                No direct .m3u8/.mpd/.mp4 requests sniffed on this tab yet. Start video playback or
                pop out via page URL extractor.
              </div>
            ) : (
              <div className="stream-list">
                {info.streams.map((stream) => {
                  const isSelected =
                    selectedStreamUrl === stream.url ||
                    (!selectedStreamUrl && info.bestStream?.url === stream.url);
                  const capturedHeaderNames = Object.keys(stream.headers);
                  return (
                    <button
                      key={stream.url}
                      type="button"
                      className={`stream-item ${isSelected ? 'selected' : ''}`}
                      onClick={() => setSelectedStreamUrl(stream.url)}
                    >
                      <div className="stream-top">
                        <span className="stream-kind">{stream.kind}</span>
                        <span className="muted-note">
                          {isSelected ? 'Selected' : `score ${stream.score}`}
                        </span>
                      </div>
                      <div className="stream-url" title={stream.url}>
                        {stream.url}
                      </div>
                      {capturedHeaderNames.length > 0 && (
                        <div className="header-pills">
                          {capturedHeaderNames.map((h) => (
                            <span key={h} className="header-pill">
                              {h}
                            </span>
                          ))}
                        </div>
                      )}
                    </button>
                  );
                })}
              </div>
            )}
          </section>
        </>
      )}

      <section className="card">
        <div className="section-title">
          <span>Quick Controls</span>
          {pb && !pb.idle && (
            <span>
              {pb.isLive ? '● LIVE' : `${formatTime(pb.timePosSec)} / ${formatTime(pb.durationSec)}`}
            </span>
          )}
        </div>

        {pb && !pb.idle && (
          <div className="muted-note" style={{ color: '#e2e8f0' }}>
            Playing: {pb.media?.title ?? pb.media?.url ?? 'Active stream'}
          </div>
        )}

        <div className="pill-row">
          <button
            type="button"
            className="mini-btn"
            disabled={!info?.connected}
            onClick={() => void runControl({ kind: 'togglePause' })}
          >
            {pb?.paused ? '▶ Resume' : '⏸ Pause'}
          </button>
          <button
            type="button"
            className="mini-btn"
            disabled={!info?.connected}
            onClick={() => void runControl({ kind: 'seek', timeSec: -10, relative: true })}
          >
            ↺ -10s
          </button>
          <button
            type="button"
            className="mini-btn"
            disabled={!info?.connected}
            onClick={() => void runControl({ kind: 'seek', timeSec: 10, relative: true })}
          >
            ↻ +10s
          </button>
          <button
            type="button"
            className="mini-btn danger"
            disabled={!info?.connected || !pb || pb.idle}
            onClick={() => void runControl({ kind: 'closeMedia' })}
          >
            ✕ Close
          </button>
        </div>

        <div className="pill-row">
          <button
            type="button"
            className={`mini-btn ${currentMode === 'overlay' ? 'active' : ''}`}
            disabled={!info?.connected}
            onClick={() => void runControl({ kind: 'setWindowMode', mode: 'overlay' })}
          >
            Overlay
          </button>
          <button
            type="button"
            className={`mini-btn ${
              isFullscreen || currentMode === 'standard' ? 'active' : ''
            }`}
            disabled={!info?.connected}
            title={isFullscreen ? 'Switch to Standard Window' : 'Switch to Fullscreen'}
            onClick={() =>
              void runControl({
                kind: 'setWindowMode',
                mode: isFullscreen ? 'standard' : 'fullscreen',
              })
            }
          >
            {isFullscreen ? 'Standard' : 'Fullscreen'}
          </button>
        </div>

        <div className="pill-row">
          {[1.0, 1.25, 1.5, 2.0].map((spd) => (
            <button
              key={spd}
              type="button"
              className={`mini-btn ${Math.abs(currentSpeed - spd) < 0.02 ? 'active' : ''}`}
              disabled={!info?.connected}
              onClick={() =>
                void runControl({ kind: 'setModifiers', modifiers: { speed: spd } })
              }
            >
              {spd}x
            </button>
          ))}
        </div>

        <div className="slider-row">
          <label htmlFor="fp-opacity">Opacity</label>
          <input
            id="fp-opacity"
            type="range"
            min={0.15}
            max={1}
            step={0.05}
            value={currentOpacity}
            disabled={!info?.connected}
            onChange={(e) =>
              void runControl({ kind: 'setOpacity', opacity: Number(e.target.value) })
            }
          />
          <span className="slider-val">{Math.round(currentOpacity * 100)}%</span>
        </div>

        <div className="pill-row">
          <button
            type="button"
            className={`mini-btn ${silenceEnabled ? 'active' : ''}`}
            disabled={!info?.connected}
            onClick={() =>
              void runControl({
                kind: 'setModifiers',
                modifiers: { silenceSkip: { enabled: !silenceEnabled } },
              })
            }
          >
            Silence Skip
          </button>
          <button
            type="button"
            className={`mini-btn ${nightModeEnabled ? 'active' : ''}`}
            disabled={!info?.connected}
            onClick={() =>
              void runControl({
                kind: 'setModifiers',
                modifiers: { audio: { nightMode: !nightModeEnabled } },
              })
            }
          >
            Night Mode
          </button>
          <button
            type="button"
            className="mini-btn"
            disabled={!info?.connected}
            onClick={() => void runControl({ kind: 'resetModifiers' })}
          >
            Reset
          </button>
        </div>
      </section>
    </div>
  );
}

export default Popup;
