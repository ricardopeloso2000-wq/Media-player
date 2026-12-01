import { useCallback, useEffect, useState } from 'react';
import type { WindowMode } from '@floatplay/protocol';
import type {
  ControlAction,
  ExtensionRuntimeMessage,
  PopOutResult,
  TabInspectionResponse,
} from '../lib/messages.ts';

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
  return (await chrome.runtime.sendMessage(msg)) as T;
}

export function Popup() {
  const [info, setInfo] = useState<TabInspectionResponse | null>(null);
  const [selectedStreamUrl, setSelectedStreamUrl] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [statusNote, setStatusNote] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [disableNativePip, setDisableNativePip] = useState(true);

  useEffect(() => {
    chrome.storage?.local?.get('disableNativePip', (result) => {
      if (typeof result?.disableNativePip === 'boolean') {
        setDisableNativePip(result.disableNativePip);
      }
    });
  }, []);

  const handleToggleNativePip = async () => {
    const next = !disableNativePip;
    setDisableNativePip(next);
    try {
      await chrome.storage?.local?.set({ disableNativePip: next });
      const tabs = await chrome.tabs?.query({});
      if (tabs) {
        await Promise.allSettled(
          tabs
            .filter((t): t is chrome.tabs.Tab & { id: number } => typeof t.id === 'number')
            .map((t) =>
              chrome.tabs.sendMessage(t.id, {
                type: 'floatplay:setDisableNativePip',
                disabled: next,
              }),
            ),
        );
      }
      setStatusNote(
        next
          ? 'Browser PiP disabled — videos open in FloatPlay Overlay'
          : 'Browser PiP enabled — native PiP option restored',
      );
    } catch {
      setErrorMsg('Failed to update Picture-in-Picture mode');
    }
  };

  const refresh = useCallback(async () => {
    try {
      const response = await sendRuntime<TabInspectionResponse>({
        type: 'floatplay:getTabInfo',
      });
      setInfo(response);
      setErrorMsg(null);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Unable to query extension background');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refresh();
    const timer = setInterval(() => {
      void refresh();
    }, 1500);
    return () => clearInterval(timer);
  }, [refresh]);

  const handlePopOut = async () => {
    setBusy(true);
    setErrorMsg(null);
    setStatusNote(null);
    try {
      const res = await sendRuntime<PopOutResult>({
        type: 'floatplay:popOut',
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
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Pop-out failed');
    } finally {
      setBusy(false);
    }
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
  const silenceEnabled = pb?.modifiers.silenceSkip.enabled ?? false;
  const nightModeEnabled = pb?.modifiers.audio.nightMode ?? false;

  return (
    <div className="popup-shell">
      <header className="header-row">
        <div className="brand">
          <span className="brand-dot" />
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
        </div>
      </header>

      {errorMsg && <div className="error-banner">{errorMsg}</div>}
      {statusNote && (
        <div className="muted-note" style={{ color: '#6ee7b7' }}>
          {statusNote}
        </div>
      )}

      <section className="card">
        <div className="section-title">
          <span>Active Tab</span>
          {info?.videoState?.hasVideo && (
            <span>
              {formatTime(info.videoState.currentTime)}
              {info.videoState.duration > 0 ? ` / ${formatTime(info.videoState.duration)}` : ''}
            </span>
          )}
        </div>

        <div className="tab-title" title={info?.tabUrl ?? undefined}>
          {loading ? 'Inspecting active tab...' : info?.tabTitle || info?.tabUrl || 'No active tab'}
        </div>

        <div className="meta-chips">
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

        <button
          type="button"
          className="primary-btn"
          disabled={busy || !info?.tabUrl}
          onClick={() => void handlePopOut()}
        >
          {busy ? 'Opening FloatPlay...' : 'Pop out Current Tab'}
        </button>

        <button
          type="button"
          className="mini-btn"
          style={{ width: '100%', marginTop: 8, padding: '7px 10px' }}
          onClick={() => void handleToggleNativePip()}
        >
          {disableNativePip
            ? 'PiP: FloatPlay Overlay (Click to enable Browser PiP)'
            : 'PiP: Browser PiP Enabled (Click for FloatPlay Overlay)'}
        </button>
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
            No direct .m3u8/.mpd/.mp4 requests sniffed on this tab yet. Start video playback or pop
            out via page URL extractor.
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

      <section className="card">
        <div className="section-title">
          <span>Quick Controls</span>
          {pb && !pb.idle && (
            <span>
              {formatTime(pb.timePosSec)} / {formatTime(pb.durationSec)}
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
          {(['overlay', 'standard', 'fullscreen'] as WindowMode[]).map((mode) => (
            <button
              key={mode}
              type="button"
              className={`mini-btn ${currentMode === mode ? 'active' : ''}`}
              disabled={!info?.connected}
              onClick={() => void runControl({ kind: 'setWindowMode', mode })}
            >
              {mode === 'overlay' ? 'Overlay' : mode === 'standard' ? 'Window' : 'Fullscreen'}
            </button>
          ))}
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
