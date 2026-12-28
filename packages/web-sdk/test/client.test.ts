import { describe, it } from 'node:test';
import assert from 'node:assert/strict';

import {
  FLOATPLAY_RPC_HTTP_URL,
  FLOATPLAY_RPC_PORT,
  FLOATPLAY_RPC_WS_URL,
  createInitialPlaybackState,
  type PlaybackState,
  type RpcEvent,
  type RpcRequest,
} from '@floatplay/protocol';

import {
  FloatPlayClient,
  FloatPlayError,
  type WebSocketCloseEventLike,
  type WebSocketLike,
  type WebSocketMessageEventLike,
} from '../src/index.ts';
import { computeWakeRetryDelayMs } from '../src/client.ts';

class MockWebSocket implements WebSocketLike {
  readyState = 0; // CONNECTING
  readonly url: string;
  readonly sent: RpcRequest[] = [];
  closed = false;
  onopen: ((event: unknown) => void) | null = null;
  onclose: ((event: WebSocketCloseEventLike) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  onmessage: ((event: WebSocketMessageEventLike) => void) | null = null;

  constructor(url: string) {
    this.url = url;
  }

  send(data: string): void {
    this.sent.push(JSON.parse(data) as RpcRequest);
  }

  close(code?: number, reason?: string): void {
    this.closed = true;
    this.readyState = 3; // CLOSED
    this.onclose?.({ code, reason });
  }

  simulateOpen(): void {
    this.readyState = 1; // OPEN
    this.onopen?.({});
  }

  simulateFail(reason = 'ECONNREFUSED'): void {
    this.readyState = 3;
    this.onerror?.(new Error(reason));
    this.onclose?.({ code: 1006, reason });
  }

  simulateServerEvent(event: RpcEvent): void {
    this.onmessage?.({ data: JSON.stringify(event) });
  }
}

describe('@floatplay/web-sdk FloatPlayClient', () => {
  it('probes localhost /v1/health in isAvailable()', async () => {
    const requestedUrls: string[] = [];

    const healthyClient = new FloatPlayClient({
      fetch: async (input) => {
        requestedUrls.push(String(input));
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      },
    });
    assert.equal(await healthyClient.isAvailable(), true);
    assert.deepEqual(requestedUrls, [`${FLOATPLAY_RPC_HTTP_URL}/v1/health`]);

    const unhealthyClient = new FloatPlayClient({
      fetch: async () => new Response('down', { status: 503 }),
    });
    assert.equal(await unhealthyClient.isAvailable(), false);

    const timeoutClient = new FloatPlayClient({
      fetch: async (_input, init) =>
        new Promise((_resolve, reject) => {
          init?.signal?.addEventListener('abort', () => {
            reject(new Error('Aborted'));
          });
        }),
    });
    assert.equal(await timeoutClient.isAvailable(25), false);
  });

  it('connects via WebSocket, sends hello handshake, and tracks ready state', async () => {
    const sockets: MockWebSocket[] = [];
    const client = new FloatPlayClient({
      clientName: 'test-player-ui',
      clientVersion: '1.2.3',
      origin: 'https://movies.example.com',
      token: 'tok-existing',
      createWebSocket: (url) => {
        const ws = new MockWebSocket(url);
        sockets.push(ws);
        queueMicrotask(() => {
          ws.simulateOpen();
          queueMicrotask(() => {
            ws.simulateServerEvent({
              type: 'ready',
              version: '0.1.0',
              rpcPort: FLOATPLAY_RPC_PORT,
              authenticated: true,
            });
          });
        });
        return ws;
      },
    });

    const readyEvents: Array<Extract<RpcEvent, { type: 'ready' }>> = [];
    client.on('ready', (ev) => readyEvents.push(ev));

    // Concurrent connect calls share the same handshake.
    await Promise.all([client.connect(), client.connect()]);

    assert.equal(sockets.length, 1);
    assert.equal(sockets[0]!.url, FLOATPLAY_RPC_WS_URL);
    assert.equal(client.isConnected(), true);
    assert.equal(readyEvents.length, 1);
    assert.equal(readyEvents[0]!.authenticated, true);

    const hello = sockets[0]!.sent[0];
    assert.equal(hello?.type, 'hello');
    if (hello?.type === 'hello') {
      assert.equal(hello.clientName, 'test-player-ui');
      assert.equal(hello.clientVersion, '1.2.3');
      assert.equal(hello.origin, 'https://movies.example.com');
      assert.equal(hello.token, 'tok-existing');
    }

    client.disconnect();
    assert.equal(client.isConnected(), false);
    assert.equal(sockets[0]!.closed, true);
  });

  it('triggers floatplay://play?... fallback when player is closed and retries WS connection', async () => {
    const launchedUris: string[] = [];
    let attempt = 0;
    const createdSockets: MockWebSocket[] = [];

    const client = new FloatPlayClient({
      fetch: null,
      wakeRetryIntervalMs: 15,
      wakeTimeoutMs: 500,
      launchUri: (uri) => {
        launchedUris.push(uri);
      },
      createWebSocket: (url) => {
        attempt += 1;
        const ws = new MockWebSocket(url);
        createdSockets.push(ws);

        if (attempt <= 2) {
          queueMicrotask(() => ws.simulateFail('ECONNREFUSED'));
        } else {
          queueMicrotask(() => {
            ws.simulateOpen();
            queueMicrotask(() => {
              ws.simulateServerEvent({
                type: 'ready',
                version: '0.1.0',
                rpcPort: FLOATPLAY_RPC_PORT,
                authenticated: true,
              });
            });
          });
        }
        return ws;
      },
    });

    const sendSpyOriginal = MockWebSocket.prototype.send;
    MockWebSocket.prototype.send = function (data: string): void {
      sendSpyOriginal.call(this, data);
      const parsed = JSON.parse(data) as RpcRequest;
      if (parsed.type === 'openMedia' && parsed.requestId) {
        queueMicrotask(() => {
          this.simulateServerEvent({
            type: 'ack',
            requestId: parsed.requestId!,
            ok: true,
          });
        });
      }
    };

    try {
      await client.open({
        url: 'https://cdn.example.com/master.m3u8',
        title: 'Big Buck Bunny',
        startTimeSec: 42,
        headers: { Referer: 'https://example.com/' },
      });
    } finally {
      MockWebSocket.prototype.send = sendSpyOriginal;
    }

    assert.equal(launchedUris.length, 1);
    assert.match(launchedUris[0]!, /^floatplay:\/\/play\?/);
    const parsedUri = new URL(launchedUris[0]!);
    assert.equal(parsedUri.searchParams.get('url'), 'https://cdn.example.com/master.m3u8');
    assert.equal(parsedUri.searchParams.get('title'), 'Big Buck Bunny');
    assert.equal(parsedUri.searchParams.get('startTimeSec'), '42');
    assert.equal(attempt, 3);
    const activeSocket = createdSockets.at(-1);
    assert.ok(activeSocket);
    assert.equal(
      activeSocket.sent.some((req) => req.type === 'openMedia'),
      true,
    );

    client.disconnect();
  });

  it('supports wakeFallback: "wake" and avoids duplicate openMedia when state already reflects play URI', async () => {
    const launchedUris: string[] = [];
    let attempt = 0;

    const makeWakeClient = (options: { preloadedUrl?: string }) => {
      attempt = 0;
      return new FloatPlayClient({
        fetch: null,
        origin: 'https://app.example.com',
        clientName: 'wake-app',
        wakeRetryIntervalMs: 10,
        wakeTimeoutMs: 500,
        launchUri: (uri) => {
          launchedUris.push(uri);
        },
        createWebSocket: (url) => {
          attempt += 1;
          const ws = new MockWebSocket(url);
          const originalSend = ws.send.bind(ws);
          ws.send = (data: string) => {
            originalSend(data);
            const req = JSON.parse(data) as RpcRequest;
            if (req.type === 'openMedia' && req.requestId) {
              queueMicrotask(() => {
                ws.simulateServerEvent({ type: 'ack', requestId: req.requestId!, ok: true });
              });
            }
          };

          if (attempt === 1) {
            queueMicrotask(() => ws.simulateFail());
          } else {
            queueMicrotask(() => {
              ws.simulateOpen();
              queueMicrotask(() => {
                if (options.preloadedUrl) {
                  const st = createInitialPlaybackState();
                  st.idle = false;
                  st.media = { url: options.preloadedUrl };
                  ws.simulateServerEvent({ type: 'state', state: st });
                }
                ws.simulateServerEvent({
                  type: 'ready',
                  version: '0.1.0',
                  rpcPort: FLOATPLAY_RPC_PORT,
                  authenticated: true,
                });
              });
            });
          }
          return ws;
        },
      });
    };

    const wakeClient = makeWakeClient({});
    await wakeClient.open(
      { url: 'https://youtube.com/watch?v=dQw4w9WgXcQ' },
      { wakeFallback: 'wake', resolveWithYtdlp: true },
    );
    assert.equal(
      launchedUris[0],
      'floatplay://wake?origin=https%3A%2F%2Fapp.example.com&client=wake-app',
    );
    wakeClient.disconnect();

    const preloadedClient = makeWakeClient({
      preloadedUrl: 'https://cdn.example.com/already-loaded.mp4',
    });
    await preloadedClient.open(
      { url: 'https://cdn.example.com/already-loaded.mp4' },
      { wakeFallback: 'play' },
    );
    assert.equal(preloadedClient.getCachedState()?.media?.url, 'https://cdn.example.com/already-loaded.mp4');
    preloadedClient.disconnect();

    // Respect sendOpenAfterPlayUri: false even when resolveWithYtdlp is true (no duplicate yt-dlp).
    let duplicateSent = false;
    launchedUris.length = 0;
    let noDupAttempt = 0;
    const noDupClient = new FloatPlayClient({
      fetch: null,
      wakeRetryIntervalMs: 10,
      wakeTimeoutMs: 500,
      launchUri: (uri) => {
        launchedUris.push(uri);
      },
      createWebSocket: (url) => {
        noDupAttempt += 1;
        const ws = new MockWebSocket(url);
        const origSend = ws.send.bind(ws);
        ws.send = (data: string) => {
          origSend(data);
          const req = JSON.parse(data) as RpcRequest;
          if (req.type === 'openMedia') {
            duplicateSent = true;
          }
        };
        if (noDupAttempt === 1) {
          queueMicrotask(() => ws.simulateFail());
        } else {
          queueMicrotask(() => {
            ws.simulateOpen();
            queueMicrotask(() => {
              ws.simulateServerEvent({
                type: 'ready',
                version: '0.7.1',
                rpcPort: FLOATPLAY_RPC_PORT,
                authenticated: true,
              });
            });
          });
        }
        return ws;
      },
    });
    await noDupClient.open(
      { url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ' },
      { wakeFallback: 'play', resolveWithYtdlp: true, sendOpenAfterPlayUri: false },
    );
    assert.equal(launchedUris.length, 1);
    assert.match(launchedUris[0]!, /^floatplay:\/\/play\?/);
    assert.equal(duplicateSent, false);
    noDupClient.disconnect();

    // When connect() succeeds and openMedia fails, do NOT fall back to floatplay:// wake launch.
    let openFailWakeCount = 0;
    const openFailClient = new FloatPlayClient({
      wakeRetryIntervalMs: 10,
      wakeTimeoutMs: 500,
      fetch: async () => new Response(JSON.stringify({ ok: true }), { status: 200 }),
      launchUri: () => {
        openFailWakeCount += 1;
      },
      createWebSocket: (url) => {
        const ws = new MockWebSocket(url);
        const origSend = ws.send.bind(ws);
        ws.send = (data: string) => {
          origSend(data);
          const req = JSON.parse(data) as RpcRequest;
          if (req.type === 'openMedia' && req.requestId) {
            queueMicrotask(() => {
              ws.simulateServerEvent({
                type: 'error',
                requestId: req.requestId,
                code: 'OPEN_FAILED',
                message: 'Failed to open media',
              });
            });
          }
        };
        queueMicrotask(() => {
          ws.simulateOpen();
          queueMicrotask(() => {
            ws.simulateServerEvent({
              type: 'ready',
              version: '0.7.1',
              rpcPort: FLOATPLAY_RPC_PORT,
              authenticated: true,
            });
          });
        });
        return ws;
      },
    });
    await assert.rejects(
      () => openFailClient.open({ url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ' }, { wakeFallback: 'play' }),
      (err: unknown) => err instanceof FloatPlayError && err.code === 'OPEN_FAILED',
    );
    assert.equal(openFailWakeCount, 0);
    openFailClient.disconnect();

    await assert.rejects(
      () =>
        wakeClient.open({ url: 'file:///C:/secret.mkv' }),
      (err: unknown) => err instanceof FloatPlayError && err.code === 'INVALID_PAYLOAD',
    );
  });

  it('serializes all RPC commands accurately and supports HTTP /v1/state fallback', async () => {
    let serverSocket!: MockWebSocket;
    const expectedState: PlaybackState = {
      ...createInitialPlaybackState(),
      idle: false,
      media: { url: 'https://cdn.example.com/movie.mkv', title: 'Movie' },
      timePosSec: 120,
      durationSec: 3600,
    };

    const client = new FloatPlayClient({
      fetch: async (url) => {
        if (String(url).endsWith('/v1/state')) {
          return new Response(JSON.stringify(expectedState), { status: 200 });
        }
        return new Response('not found', { status: 404 });
      },
      createWebSocket: (url) => {
        const ws = new MockWebSocket(url);
        serverSocket = ws;
        const rawSend = ws.send.bind(ws);
        ws.send = (data: string) => {
          rawSend(data);
          const req = JSON.parse(data) as RpcRequest;
          queueMicrotask(() => {
            if (req.type === 'getState') {
              ws.simulateServerEvent({ type: 'state', state: expectedState });
            } else if (req.type === 'ping') {
              ws.simulateServerEvent({
                type: 'pong',
                requestId: req.requestId,
                timestampMs: 1732999999000,
              });
            } else if (req.requestId && req.type !== 'hello') {
              ws.simulateServerEvent({ type: 'ack', requestId: req.requestId, ok: true });
            }
          });
        };
        queueMicrotask(() => {
          ws.simulateOpen();
          queueMicrotask(() => {
            ws.simulateServerEvent({
              type: 'ready',
              version: '0.1.0',
              rpcPort: FLOATPLAY_RPC_PORT,
              authenticated: true,
            });
          });
        });
        return ws;
      },
    });

    // Offline getState falls back to HTTP /v1/state
    const httpState = await client.getState();
    assert.equal(httpState.timePosSec, 120);

    await client.connect();
    await client.setModifiers({
      speed: 1.75,
      shaderPreset: 'anime4k-fast',
      audio: { volume: 150, nightMode: true },
    });
    await client.resetModifiers();
    await client.seek(95, false);
    await client.seek(-10, true);
    await client.setPaused(true);
    await client.togglePause();
    await client.frameStep('forward');
    await client.setWindowMode('standard');
    await client.setOpacity(0.75);
    await client.selectTrack('sub', 2);
    await client.selectTrack('audio', null);
    await client.addSubtitle({
      url: 'https://subs.example/en.vtt',
      lang: 'eng',
      label: 'English',
      source: 'stremio',
    });
    const wsState = await client.getState();
    assert.equal(wsState.media?.title, 'Movie');
    assert.equal(await client.ping(), 1732999999000);
    await client.close();
    await client.close({ exitApp: true });

    const types = serverSocket.sent.map((r) => r.type);
    assert.deepEqual(types, [
      'hello',
      'setModifiers',
      'resetModifiers',
      'seek',
      'seek',
      'setPaused',
      'togglePause',
      'frameStep',
      'setWindowMode',
      'setOpacity',
      'selectTrack',
      'selectTrack',
      'addSubtitle',
      'getState',
      'ping',
      'closeMedia',
      'closeMedia',
    ]);
    const closeRequests = serverSocket.sent.filter((r) => r.type === 'closeMedia') as Array<{
      type: 'closeMedia';
      requestId?: string;
      exitApp?: boolean;
    }>;
    assert.equal(closeRequests.length, 2);
    assert.equal('exitApp' in closeRequests[0]!, false);
    assert.equal(closeRequests[1]!.exitApp, true);

    await assert.rejects(() => client.setOpacity(0.05), FloatPlayError);
    await assert.rejects(() => client.seek(-5, false), FloatPlayError);
    await assert.rejects(() => client.setModifiers({ speed: 20 }), FloatPlayError);

    client.disconnect();
  });

  it('dispatches all typed events, updates cachedState, and captures approved auth token', async () => {
    let socket!: MockWebSocket;
    const client = new FloatPlayClient({
      origin: 'https://thirdparty.example',
      createWebSocket: (url) => {
        const ws = new MockWebSocket(url);
        socket = ws;
        queueMicrotask(() => {
          ws.simulateOpen();
          queueMicrotask(() => {
            ws.simulateServerEvent({
              type: 'ready',
              version: '0.1.0',
              rpcPort: FLOATPLAY_RPC_PORT,
              authenticated: false,
            });
          });
        });
        return ws;
      },
    });

    await client.connect();

    const received: string[] = [];
    const unsubscribeTime = client.on('timePos', (ev) => {
      received.push(`timePos:${ev.timePosSec}`);
    });
    client.on('authRequired', (ev) => received.push(`authRequired:${ev.origin}`));
    client.on('authResult', (ev) => received.push(`authResult:${ev.approved}:${ev.token}`));
    client.on('state', (ev) => received.push(`state:${ev.state.windowMode}`));
    client.on('paused', (ev) => received.push(`paused:${ev.paused}`));
    client.on('speed', (ev) => received.push(`speed:${ev.effectiveSpeed}`));
    client.on('tracksChanged', (ev) => received.push(`tracks:${ev.tracks.length}`));
    client.on('skipSegments', (ev) => received.push(`segments:${ev.segments.length}`));
    client.on('windowModeChanged', (ev) => received.push(`mode:${ev.mode}`));
    client.on('closed', (ev) => received.push(`closed:${ev.lastTimePosSec}`));
    client.on('error', (ev) => received.push(`error:${ev.code}`));

    // Throwing listener must not break subsequent event delivery.
    client.on('paused', () => {
      throw new Error('listener boom');
    });

    socket.simulateServerEvent({
      type: 'authRequired',
      origin: 'https://thirdparty.example',
      message: 'Allow https://thirdparty.example?',
    });
    socket.simulateServerEvent({
      type: 'authResult',
      origin: 'https://thirdparty.example',
      approved: true,
      token: 'granted-token-123',
    });

    assert.equal(client.getToken(), 'granted-token-123');

    const baseState = createInitialPlaybackState();
    baseState.idle = false;
    socket.simulateServerEvent({ type: 'state', state: baseState });
    socket.simulateServerEvent({ type: 'timePos', timePosSec: 55.5, durationSec: 200 });
    unsubscribeTime();
    socket.simulateServerEvent({ type: 'timePos', timePosSec: 99, durationSec: 200 });

    socket.simulateServerEvent({ type: 'paused', paused: true });
    socket.simulateServerEvent({
      type: 'speed',
      speed: 1.5,
      effectiveSpeed: 3.0,
      silenceActive: true,
      holdBoostActive: false,
    });
    socket.simulateServerEvent({
      type: 'tracksChanged',
      tracks: [{ id: 1, type: 'audio', lang: 'jpn', selected: true }],
    });
    socket.simulateServerEvent({
      type: 'skipSegments',
      segments: [
        {
          id: 'intro-1',
          startSec: 10,
          endSec: 95,
          category: 'op',
          source: 'aniskip',
        },
      ],
    });
    socket.simulateServerEvent({ type: 'windowModeChanged', mode: 'fullscreen' });
    socket.simulateServerEvent({ type: 'error', code: 'SUBTITLE_FAIL', message: '404' });
    socket.simulateServerEvent({ type: 'closed', lastTimePosSec: 123.4, url: 'https://a/b.mp4' });

    assert.deepEqual(received, [
      'authRequired:https://thirdparty.example',
      'authResult:true:granted-token-123',
      'state:overlay',
      'timePos:55.5',
      'paused:true',
      'speed:3',
      'tracks:1',
      'segments:1',
      'mode:fullscreen',
      'error:SUBTITLE_FAIL',
      'closed:123.4',
    ]);

    const cached = client.getCachedState()!;
    assert.equal(cached.timePosSec, 123.4);
    assert.equal(cached.paused, true);
    assert.equal(cached.effectiveSpeed, 3.0);
    assert.equal(cached.silenceActive, true);
    assert.equal(cached.windowMode, 'fullscreen');
    assert.equal(cached.idle, true);

    client.disconnect();
  });

  it('uses fast 50ms stepped wake-retry backoff vs legacy 250ms polling', async () => {
    assert.equal(computeWakeRetryDelayMs(0), 50);
    assert.equal(computeWakeRetryDelayMs(999), 50);
    assert.equal(computeWakeRetryDelayMs(1000), 100);
    assert.equal(computeWakeRetryDelayMs(2999), 100);
    assert.equal(computeWakeRetryDelayMs(3000), 200);
    assert.equal(computeWakeRetryDelayMs(10_000), 200);

    const runWakeScenario = async (overrideIntervalMs?: number): Promise<number> => {
      let attempts = 0;
      const client = new FloatPlayClient({
        fetch: null,
        wakeTimeoutMs: 2500,
        ...(overrideIntervalMs !== undefined ? { wakeRetryIntervalMs: overrideIntervalMs } : {}),
        launchUri: () => {},
        createWebSocket: (url) => {
          attempts += 1;
          const ws = new MockWebSocket(url);
          const originalSend = ws.send.bind(ws);
          ws.send = (data: string) => {
            originalSend(data);
            const req = JSON.parse(data) as RpcRequest;
            if (req.type === 'openMedia' && req.requestId) {
              queueMicrotask(() => {
                ws.simulateServerEvent({ type: 'ack', requestId: req.requestId!, ok: true });
              });
            }
          };

          // Fail initial connect + 3 wake retries (succeed on attempt 4).
          if (attempts <= 3) {
            queueMicrotask(() => ws.simulateFail('ECONNREFUSED'));
          } else {
            queueMicrotask(() => {
              ws.simulateOpen();
              queueMicrotask(() => {
                ws.simulateServerEvent({
                  type: 'ready',
                  version: '0.1.0',
                  rpcPort: FLOATPLAY_RPC_PORT,
                  authenticated: true,
                });
              });
            });
          }
          return ws;
        },
      });

      const started = performance.now();
      await client.open({ url: 'https://cdn.example.com/video.mp4' });
      const elapsedMs = performance.now() - started;
      assert.equal(attempts, 4);
      client.disconnect();
      return elapsedMs;
    };

    const fastMs = await runWakeScenario();
    const legacyMs = await runWakeScenario(250);

    assert.ok(
      fastMs < legacyMs / 2,
      `expected 50ms stepped backoff (${fastMs.toFixed(1)}ms) to be >2x faster than 250ms (${legacyMs.toFixed(1)}ms)`,
    );
  });

  it('probes isAvailable(150) before WS connect in open() and falls back cleanly without fetch', async () => {
    const launched: string[] = [];
    let attempt = 0;

    // Simulate a Windows loopback TCP SYN stall where fetch hangs past 150ms AND initial
    // unprobed WS connect would otherwise wait 2,000ms before timing out.
    const fastProbeClient = new FloatPlayClient({
      connectTimeoutMs: 2000,
      wakeTimeoutMs: 1500,
      fetch: async () => new Promise<Response>(() => {
        // Intentionally never resolves on first probe; resolve on retry once launched.
      }),
      launchUri: (uri) => {
        launched.push(uri);
      },
      createWebSocket: (url) => {
        attempt += 1;
        const ws = new MockWebSocket(url);
        if (attempt === 1 && launched.length === 0) {
          // If open() ignored the 150ms probe and tried WS anyway, stall it!
          return ws;
        }
        return ws;
      },
    });

    // Replace fetch dynamically once launchUri triggers so connectWithRetry proceeds immediately.
    let probeCount = 0;
    const dynamicClient = new FloatPlayClient({
      connectTimeoutMs: 2000,
      wakeTimeoutMs: 1500,
      fetch: async (_url, init) => {
        probeCount += 1;
        if (launched.length === 0) {
          return new Promise<Response>((_resolve, reject) => {
            init?.signal?.addEventListener('abort', () => reject(new Error('Aborted')));
          });
        }
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      },
      launchUri: (uri) => {
        launched.push(uri);
      },
      createWebSocket: (url) => {
        attempt += 1;
        const ws = new MockWebSocket(url);
        const originalSend = ws.send.bind(ws);
        ws.send = (data: string) => {
          originalSend(data);
          const req = JSON.parse(data) as RpcRequest;
          if (req.type === 'openMedia' && req.requestId) {
            queueMicrotask(() => {
              ws.simulateServerEvent({ type: 'ack', requestId: req.requestId!, ok: true });
            });
          }
        };
        queueMicrotask(() => {
          ws.simulateOpen();
          queueMicrotask(() => {
            ws.simulateServerEvent({
              type: 'ready',
              version: '0.1.0',
              rpcPort: FLOATPLAY_RPC_PORT,
              authenticated: true,
            });
          });
        });
        return ws;
      },
    });

    const t0 = performance.now();
    await dynamicClient.open({ url: 'https://cdn.example.com/fast-wake.m3u8' });
    const elapsedMs = performance.now() - t0;

    assert.equal(launched.length, 1);
    assert.ok(probeCount >= 2);
    assert.equal(attempt, 1, 'should not attempt WS connect while initial 150ms health probe timed out');
    assert.ok(elapsedMs < 600, `expected fast probe + wake under 600ms, got ${elapsedMs.toFixed(1)}ms`);
    dynamicClient.disconnect();
    fastProbeClient.disconnect();

    // Verify fetch: null falls back cleanly to direct WS connect() + wake fallback.
    let noFetchAttempts = 0;
    let noFetchLaunched = 0;
    const noFetchClient = new FloatPlayClient({
      fetch: null,
      wakeTimeoutMs: 1000,
      launchUri: () => {
        noFetchLaunched += 1;
      },
      createWebSocket: (url) => {
        noFetchAttempts += 1;
        const ws = new MockWebSocket(url);
        const originalSend = ws.send.bind(ws);
        ws.send = (data: string) => {
          originalSend(data);
          const req = JSON.parse(data) as RpcRequest;
          if (req.type === 'openMedia' && req.requestId) {
            queueMicrotask(() => {
              ws.simulateServerEvent({ type: 'ack', requestId: req.requestId!, ok: true });
            });
          }
        };
        if (noFetchAttempts === 1) {
          queueMicrotask(() => ws.simulateFail('ECONNREFUSED'));
        } else {
          queueMicrotask(() => {
            ws.simulateOpen();
            queueMicrotask(() => {
              ws.simulateServerEvent({
                type: 'ready',
                version: '0.1.0',
                rpcPort: FLOATPLAY_RPC_PORT,
                authenticated: true,
              });
            });
          });
        }
        return ws;
      },
    });

    await noFetchClient.open({ url: 'https://cdn.example.com/no-fetch.mp4' });
    assert.equal(noFetchLaunched, 1);
    assert.equal(noFetchAttempts, 2);
    noFetchClient.disconnect();
  });

  it('sends openMedia with 0 extra handshakes or health probes when already preconnected', async () => {
    let fetchCalls = 0;
    let wsCreated = 0;
    let socket!: MockWebSocket;

    const client = new FloatPlayClient({
      fetch: async () => {
        fetchCalls += 1;
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      },
      createWebSocket: (url) => {
        wsCreated += 1;
        const ws = new MockWebSocket(url);
        socket = ws;
        const originalSend = ws.send.bind(ws);
        ws.send = (data: string) => {
          originalSend(data);
          const req = JSON.parse(data) as RpcRequest;
          if (req.type === 'openMedia' && req.requestId) {
            queueMicrotask(() => {
              ws.simulateServerEvent({ type: 'ack', requestId: req.requestId!, ok: true });
            });
          }
        };
        queueMicrotask(() => {
          ws.simulateOpen();
          queueMicrotask(() => {
            ws.simulateServerEvent({
              type: 'ready',
              version: '0.1.0',
              rpcPort: FLOATPLAY_RPC_PORT,
              authenticated: true,
            });
          });
        });
        return ws;
      },
    });

    await client.connect();
    const t0 = performance.now();
    await client.open({ url: 'https://cdn.example.com/instant.m3u8' });
    const openMs = performance.now() - t0;

    assert.equal(fetchCalls, 0);
    assert.equal(wsCreated, 1);
    assert.deepEqual(
      socket.sent.map((r) => r.type),
      ['hello', 'openMedia'],
    );
    assert.ok(openMs < 100, `expected preconnected open() < 100ms, got ${openMs.toFixed(1)}ms`);
    client.disconnect();
  });

  it('joins an in-flight connect() in open() without a duplicate health probe', async () => {
    let fetchCalls = 0;
    let socket!: MockWebSocket;

    const client = new FloatPlayClient({
      fetch: async () => {
        fetchCalls += 1;
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      },
      createWebSocket: (url) => {
        const ws = new MockWebSocket(url);
        socket = ws;
        const originalSend = ws.send.bind(ws);
        ws.send = (data: string) => {
          originalSend(data);
          const req = JSON.parse(data) as RpcRequest;
          if (req.type === 'openMedia' && req.requestId) {
            queueMicrotask(() => {
              ws.simulateServerEvent({ type: 'ack', requestId: req.requestId!, ok: true });
            });
          }
        };
        setTimeout(() => {
          ws.simulateOpen();
          queueMicrotask(() => {
            ws.simulateServerEvent({
              type: 'ready',
              version: '0.1.0',
              rpcPort: FLOATPLAY_RPC_PORT,
              authenticated: true,
            });
          });
        }, 15);
        return ws;
      },
    });

    const connectTask = client.connect();
    await client.open({ url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ' }, { resolveWithYtdlp: true });
    await connectTask;

    assert.equal(fetchCalls, 0);
    assert.deepEqual(
      socket.sent.map((r) => r.type),
      ['hello', 'openMedia'],
    );
    client.disconnect();
  });

  it('sends POST /v1/prefetch safely and returns null when unreachable or invalid', async () => {
    const requests: Array<{ url: string; method?: string; body?: string }> = [];

    const okClient = new FloatPlayClient({
      fetch: async (input, init) => {
        requests.push({
          url: String(input),
          method: init?.method,
          body: typeof init?.body === 'string' ? init.body : undefined,
        });
        return new Response(JSON.stringify({ ok: true, cached: false, direct: false }), {
          status: 200,
        });
      },
    });

    const res = await okClient.prefetch('https://www.youtube.com/watch?v=dQw4w9WgXcQ', {
      headers: { 'User-Agent': 'TestUA' },
    });
    assert.deepEqual(res, { ok: true, cached: false, direct: false });
    assert.equal(requests.length, 1);
    assert.equal(requests[0]!.url, `${FLOATPLAY_RPC_HTTP_URL}/v1/prefetch`);
    assert.equal(requests[0]!.method, 'POST');
    assert.deepEqual(JSON.parse(requests[0]!.body!), {
      url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
      headers: { 'User-Agent': 'TestUA' },
    });

    // Non-HTTP(S) URLs are ignored without issuing fetch
    assert.equal(await okClient.prefetch('file:///C:/video.mp4'), null);
    assert.equal(requests.length, 1);

    // Timeout / failure resolves to null without throwing
    const timeoutClient = new FloatPlayClient({
      fetch: async (_input, init) =>
        new Promise((_resolve, reject) => {
          init?.signal?.addEventListener('abort', () => reject(new Error('Aborted')));
        }),
    });
    assert.equal(
      await timeoutClient.prefetch('https://www.youtube.com/watch?v=dQw4w9WgXcQ', { timeoutMs: 20 }),
      null,
    );
  });

  it('emits disconnected on unexpected close after handshake, but not on failed handshake or explicit disconnect()', async () => {
    const sockets: MockWebSocket[] = [];
    let shouldFailHandshake = true;

    const client = new FloatPlayClient({
      createWebSocket: (url) => {
        const ws = new MockWebSocket(url);
        sockets.push(ws);
        queueMicrotask(() => {
          if (shouldFailHandshake) {
            ws.simulateFail('ECONNREFUSED');
          } else {
            ws.simulateOpen();
            queueMicrotask(() => {
              ws.simulateServerEvent({
                type: 'ready',
                version: '0.1.0',
                rpcPort: FLOATPLAY_RPC_PORT,
                authenticated: true,
              });
            });
          }
        });
        return ws;
      },
    });

    const disconnectedEvents: Array<{ code?: number; reason?: string }> = [];
    client.on('disconnected', (ev) => {
      disconnectedEvents.push({ code: ev.code, reason: ev.reason });
    });

    // Closing before handshake completes must reject connect() without emitting 'disconnected'.
    await assert.rejects(() => client.connect(), FloatPlayError);
    assert.equal(disconnectedEvents.length, 0);

    // Unexpected server close after handshake completes emits 'disconnected' once.
    shouldFailHandshake = false;
    await client.connect();
    assert.equal(client.isConnected(), true);
    sockets.at(-1)!.close(1001, 'Desktop closed');
    assert.equal(client.isConnected(), false);
    assert.deepEqual(disconnectedEvents, [{ code: 1001, reason: 'Desktop closed' }]);

    // Explicit client.disconnect() must not emit 'disconnected'.
    await client.connect();
    client.disconnect();
    assert.equal(disconnectedEvents.length, 1);
  });

  it('gates WS on /v1/health with cache: no-store, honors connect({ timeoutMs }), and falls back to POST /v1/open when WS fails while healthy', async () => {
    const fetchInits: Array<RequestInit | undefined> = [];
    const probeResponses = [
      new Response(JSON.stringify({ ok: true, idle: false }), { status: 200 }),
      new Response(JSON.stringify({ ok: true, idle: true }), { status: 200 }),
    ];
    let probeIdx = 0;
    const probeClient = new FloatPlayClient({
      fetch: async (_input, init) => {
        fetchInits.push(init);
        return probeResponses[probeIdx++] ?? new Response(JSON.stringify({ ok: true }), { status: 200 });
      },
    });
    assert.deepEqual(await probeClient.probeHealthInfo(200), { status: 'up', idle: false });
    assert.deepEqual(await probeClient.probeHealthInfo(200), { status: 'up', idle: true });
    assert.equal(await probeClient.probeHealth(200), 'up');
    assert.equal(fetchInits[0]?.cache, 'no-store');
    assert.equal(fetchInits[1]?.cache, 'no-store');

    // connect({ timeoutMs }) closes a stalled socket cleanly within the per-call budget.
    const stalledSockets: MockWebSocket[] = [];
    const timeoutClient = new FloatPlayClient({
      connectTimeoutMs: 5_000,
      createWebSocket: (url) => {
        const ws = new MockWebSocket(url);
        stalledSockets.push(ws);
        return ws;
      },
    });
    const tTimeout = performance.now();
    await assert.rejects(
      () => timeoutClient.connect({ timeoutMs: 40 }),
      (err: unknown) => err instanceof FloatPlayError && err.code === 'CONNECT_TIMEOUT',
    );
    const timeoutElapsed = performance.now() - tTimeout;
    assert.ok(timeoutElapsed < 500, `expected short connect timeout, got ${timeoutElapsed.toFixed(1)}ms`);
    assert.equal(stalledSockets[0]?.closed, true);

    // When FloatPlay is closed (/v1/health fails), open() creates 0 WebSockets before launchUri,
    // polls /v1/health without creating failed WebSockets while booting, and connects WS cleanly once up.
    const origFetch = globalThis.fetch;
    let healthUp = false;
    let healthCalls = 0;
    let wsAttemptsBeforeHealthy = 0;
    let wsAttemptsTotal = 0;
    let launchedCount = 0;
    globalThis.fetch = (async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith('/v1/health')) {
        healthCalls += 1;
        if (!healthUp) {
          throw new Error('ECONNREFUSED');
        }
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      }
      throw new Error(`unexpected fetch: ${url}`);
    }) as typeof fetch;
    try {
      const gatedClient = new FloatPlayClient({
        wakeTimeoutMs: 1500,
        wakeRetryIntervalMs: 15,
        launchUri: () => {
          launchedCount += 1;
          setTimeout(() => {
            healthUp = true;
          }, 40);
        },
        createWebSocket: (url) => {
          wsAttemptsTotal += 1;
          if (!healthUp) {
            wsAttemptsBeforeHealthy += 1;
          }
          const ws = new MockWebSocket(url);
          const origSend = ws.send.bind(ws);
          ws.send = (data: string) => {
            origSend(data);
            const req = JSON.parse(data) as RpcRequest;
            if (req.type === 'openMedia' && req.requestId) {
              queueMicrotask(() => {
                ws.simulateServerEvent({ type: 'ack', requestId: req.requestId!, ok: true });
              });
            }
          };
          queueMicrotask(() => {
            ws.simulateOpen();
            queueMicrotask(() => {
              ws.simulateServerEvent({
                type: 'ready',
                version: '0.7.1',
                rpcPort: FLOATPLAY_RPC_PORT,
                authenticated: true,
              });
            });
          });
          return ws;
        },
      });
      await gatedClient.open({ url: 'https://cdn.example.com/gated-ws.mp4' });
      assert.equal(launchedCount, 1);
      assert.ok(healthCalls >= 2, `expected multiple /v1/health probes, got ${healthCalls}`);
      assert.equal(
        wsAttemptsBeforeHealthy,
        0,
        'must not open WebSockets before /v1/health returns 200 OK',
      );
      assert.equal(wsAttemptsTotal, 1);
      gatedClient.disconnect();
    } finally {
      globalThis.fetch = origFetch;
    }

    // When /v1/health is 200 OK (already running) while WebSocket fails (Firefox backoff),
    // open() falls back to POST /v1/open without throwing or waking twice.
    let httpOpenCalls = 0;
    let httpOpenBody: unknown;
    let runningFallbackWakes = 0;
    const runningHttpFallbackClient = new FloatPlayClient({
      wakeTimeoutMs: 1000,
      fetch: async (input, init) => {
        const url = String(input);
        if (url.endsWith('/v1/health')) {
          return new Response(JSON.stringify({ ok: true }), { status: 200 });
        }
        if (url.endsWith('/v1/open')) {
          httpOpenCalls += 1;
          httpOpenBody = JSON.parse(String(init?.body ?? '{}'));
          return new Response(JSON.stringify({ ok: true }), { status: 200 });
        }
        throw new Error(`unexpected fetch: ${url}`);
      },
      launchUri: () => {
        runningFallbackWakes += 1;
      },
      createWebSocket: (url) => {
        const ws = new MockWebSocket(url);
        queueMicrotask(() => ws.simulateFail('WS backoff'));
        return ws;
      },
    });
    await runningHttpFallbackClient.open(
      { url: 'https://www.youtube.com/watch?v=runningFallback1' },
      { resolveWithYtdlp: true },
    );
    assert.equal(runningFallbackWakes, 0, 'must not wake again when /v1/health is already up');
    assert.equal(httpOpenCalls, 1);
    assert.deepEqual(httpOpenBody, {
      payload: { url: 'https://www.youtube.com/watch?v=runningFallback1' },
      resolveWithYtdlp: true,
    });
    runningHttpFallbackClient.disconnect();

    // When /v1/health becomes 200 OK post-wake while WebSocket keeps failing, open() falls back
    // to POST /v1/open instead of throwing WAKE_TIMEOUT.
    let postWakeHealthUp = false;
    let postWakeLaunches = 0;
    let postWakeHttpOpens = 0;
    let postWakeHttpBody: unknown;
    const postWakeFallbackClient = new FloatPlayClient({
      wakeTimeoutMs: 1500,
      wakeRetryIntervalMs: 15,
      fetch: async (input, init) => {
        const url = String(input);
        if (url.endsWith('/v1/health')) {
          if (!postWakeHealthUp) {
            throw new Error('ECONNREFUSED');
          }
          return new Response(JSON.stringify({ ok: true }), { status: 200 });
        }
        if (url.endsWith('/v1/open')) {
          postWakeHttpOpens += 1;
          postWakeHttpBody = JSON.parse(String(init?.body ?? '{}'));
          return new Response(JSON.stringify({ ok: true }), { status: 200 });
        }
        throw new Error(`unexpected fetch: ${url}`);
      },
      launchUri: () => {
        postWakeLaunches += 1;
        setTimeout(() => {
          postWakeHealthUp = true;
        }, 30);
      },
      createWebSocket: (url) => {
        const ws = new MockWebSocket(url);
        queueMicrotask(() => ws.simulateFail('WS backoff'));
        return ws;
      },
    });
    await postWakeFallbackClient.open(
      { url: 'https://cdn.example.com/post-wake-http.mp4' },
      { resolveWithYtdlp: false },
    );
    assert.equal(postWakeLaunches, 1);
    assert.equal(postWakeHttpOpens, 1);
    assert.deepEqual(postWakeHttpBody, {
      payload: { url: 'https://cdn.example.com/post-wake-http.mp4' },
      resolveWithYtdlp: false,
    });
    postWakeFallbackClient.disconnect();
  });

  it('falls back to POST /v1/close when WS is disconnected and rejects with NOT_CONNECTED when fetch is null', async () => {
    const closeCalls: Array<{ url: string; method?: string; cache?: RequestCache; body: unknown }> = [];
    const httpCloseClient = new FloatPlayClient({
      fetch: async (input, init) => {
        closeCalls.push({
          url: String(input),
          method: init?.method,
          cache: init?.cache,
          body: JSON.parse(String(init?.body ?? '{}')),
        });
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      },
    });

    await httpCloseClient.close({ exitApp: true });
    await httpCloseClient.close();
    assert.deepEqual(closeCalls, [
      {
        url: `${FLOATPLAY_RPC_HTTP_URL}/v1/close`,
        method: 'POST',
        cache: 'no-store',
        body: { exitApp: true },
      },
      {
        url: `${FLOATPLAY_RPC_HTTP_URL}/v1/close`,
        method: 'POST',
        cache: 'no-store',
        body: {},
      },
    ]);

    const noFetchClient = new FloatPlayClient({ fetch: null });
    await assert.rejects(
      () => noFetchClient.close({ exitApp: true }),
      (err: unknown) => err instanceof FloatPlayError && err.code === 'NOT_CONNECTED',
    );
  });

  it('supports addToQueue over WS, HTTP /v1/queue, floatplay://queue URI fallback, and queueChanged events', async () => {
    // 1. Rejects file:// payloads immediately.
    const guardClient = new FloatPlayClient({ fetch: null });
    await assert.rejects(
      () => guardClient.addToQueue({ url: 'file:///tmp/secret.mp4' }),
      (err: unknown) => err instanceof FloatPlayError && err.code === 'INVALID_PAYLOAD',
    );

    // 2. Disconnected + healthy /v1/health -> POST /v1/queue returning queueLength.
    const httpCalls: Array<{ url: string; body: unknown }> = [];
    const httpClient = new FloatPlayClient({
      token: 'tok-queue',
      fetch: async (input, init) => {
        const url = String(input);
        if (url.endsWith('/v1/health')) {
          return new Response(JSON.stringify({ ok: true, idle: false }), { status: 200 });
        }
        httpCalls.push({ url, body: JSON.parse(String(init?.body ?? '{}')) });
        return new Response(JSON.stringify({ ok: true, queueLength: 3 }), { status: 200 });
      },
    });
    const httpRes = await httpClient.addToQueue(
      { url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ', title: 'Next Video' },
      { resolveWithYtdlp: true, playNext: true },
    );
    assert.deepEqual(httpRes, { ok: true, queueLength: 3 });
    assert.equal(httpCalls.length, 1);
    assert.equal(httpCalls[0]!.url, `${FLOATPLAY_RPC_HTTP_URL}/v1/queue`);
    assert.deepEqual(httpCalls[0]!.body, {
      payload: { url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ', title: 'Next Video' },
      resolveWithYtdlp: true,
      playNext: true,
    });

    // 3. Connected WS -> sends addToQueue request and dispatches queueChanged events.
    let activeWs: MockWebSocket | null = null;
    const wsClient = new FloatPlayClient({
      fetch: null,
      createWebSocket: (url) => {
        const ws = new MockWebSocket(url);
        activeWs = ws;
        const origSend = ws.send.bind(ws);
        ws.send = (data: string) => {
          origSend(data);
          const req = JSON.parse(data) as RpcRequest;
          if (req.type === 'addToQueue' && req.requestId) {
            queueMicrotask(() => {
              ws.simulateServerEvent({ type: 'ack', requestId: req.requestId!, ok: true });
            });
          }
        };
        queueMicrotask(() => {
          ws.simulateOpen();
          queueMicrotask(() => {
            ws.simulateServerEvent({
              type: 'ready',
              version: '0.8.0',
              rpcPort: FLOATPLAY_RPC_PORT,
              authenticated: true,
            });
          });
        });
        return ws;
      },
    });
    await wsClient.connect();
    const queueLengths: number[] = [];
    wsClient.on('queueChanged', (ev) => queueLengths.push(ev.queueLength));
    const wsRes = await wsClient.addToQueue(
      { url: 'https://cdn.example.com/ep2.mp4', title: 'Episode 2' },
      { playNext: false },
    );
    assert.deepEqual(wsRes, { ok: true });
    assert.equal(
      activeWs!.sent.some((r) => r.type === 'addToQueue'),
      true,
    );
    activeWs!.simulateServerEvent({ type: 'queueChanged', queueLength: 4 });
    assert.deepEqual(queueLengths, [4]);
    wsClient.disconnect();

    // 4. Unreachable -> triggers floatplay://queue?... URI without duplicate WS addToQueue.
    const launched: string[] = [];
    let attempt = 0;
    let dupAddSent = false;
    const wakeQueueClient = new FloatPlayClient({
      fetch: null,
      wakeRetryIntervalMs: 10,
      wakeTimeoutMs: 500,
      launchUri: (uri) => {
        launched.push(uri);
      },
      createWebSocket: (url) => {
        attempt += 1;
        const ws = new MockWebSocket(url);
        const origSend = ws.send.bind(ws);
        ws.send = (data: string) => {
          origSend(data);
          const req = JSON.parse(data) as RpcRequest;
          if (req.type === 'addToQueue') {
            dupAddSent = true;
          }
        };
        if (attempt === 1) {
          queueMicrotask(() => ws.simulateFail('ECONNREFUSED'));
        } else {
          queueMicrotask(() => {
            ws.simulateOpen();
            queueMicrotask(() => {
              ws.simulateServerEvent({
                type: 'ready',
                version: '0.8.0',
                rpcPort: FLOATPLAY_RPC_PORT,
                authenticated: true,
              });
            });
          });
        }
        return ws;
      },
    });
    const wakeRes = await wakeQueueClient.addToQueue(
      { url: 'https://cdn.example.com/later.mp4', title: 'Watch Later' },
      { playNext: true, resolveWithYtdlp: false },
    );
    assert.deepEqual(wakeRes, { ok: true });
    assert.equal(launched.length, 1);
    assert.match(launched[0]!, /^floatplay:\/\/queue\?/);
    const parsedUri = new URL(launched[0]!);
    assert.equal(parsedUri.searchParams.get('url'), 'https://cdn.example.com/later.mp4');
    assert.equal(parsedUri.searchParams.get('playNext'), 'true');
    assert.equal(parsedUri.searchParams.get('resolveWithYtdlp'), 'false');
    assert.equal(dupAddSent, false);
    wakeQueueClient.disconnect();

    // 5. Post-launch http-only mode: wakeFallback 'queue' must NOT POST /v1/queue again,
    // while wakeFallback 'wake' MUST POST /v1/queue once.
    const makeHttpOnlyWakeClient = (postQueueCalls: string[]) => {
      let launchedUri: string | null = null;
      const client = new FloatPlayClient({
        wakeRetryIntervalMs: 10,
        wakeTimeoutMs: 500,
        launchUri: (uri) => {
          launchedUri = uri;
        },
        fetch: async (input) => {
          const url = String(input);
          if (url.endsWith('/v1/health')) {
            return new Response(JSON.stringify({ ok: true, idle: false }), {
              status: launchedUri ? 200 : 503,
            });
          }
          postQueueCalls.push(url);
          return new Response(JSON.stringify({ ok: true, queueLength: 5 }), { status: 200 });
        },
        createWebSocket: (url) => {
          const ws = new MockWebSocket(url);
          queueMicrotask(() => ws.simulateFail('WS blocked'));
          return ws;
        },
      });
      return { client, getLaunched: () => launchedUri };
    };

    const queueModePosts: string[] = [];
    const queueMode = makeHttpOnlyWakeClient(queueModePosts);
    const queueModeRes = await queueMode.client.addToQueue(
      { url: 'https://cdn.example.com/no-dup.mp4' },
      { wakeFallback: 'queue' },
    );
    assert.deepEqual(queueModeRes, { ok: true });
    assert.match(queueMode.getLaunched()!, /^floatplay:\/\/queue\?/);
    assert.equal(queueModePosts.length, 0);

    const wakeModePosts: string[] = [];
    const wakeMode = makeHttpOnlyWakeClient(wakeModePosts);
    const wakeModeRes = await wakeMode.client.addToQueue(
      { url: 'https://cdn.example.com/via-wake.mp4' },
      { wakeFallback: 'wake' },
    );
    assert.deepEqual(wakeModeRes, { ok: true, queueLength: 5 });
    assert.match(wakeMode.getLaunched()!, /^floatplay:\/\/wake\?/);
    assert.deepEqual(wakeModePosts, [`${FLOATPLAY_RPC_HTTP_URL}/v1/queue`]);

    // 6. Forwards optional thumbnailUrl and durationSec over HTTP, WS, and floatplay://queue,
    //    omitting them when undefined, and rejects invalid values.
    await assert.rejects(
      () =>
        guardClient.addToQueue(
          { url: 'https://example.com/v.mp4' },
          { thumbnailUrl: 'javascript:alert(1)' },
        ),
      (err: unknown) => err instanceof FloatPlayError && err.code === 'INVALID_PAYLOAD',
    );
    await assert.rejects(
      () =>
        guardClient.addToQueue(
          { url: 'https://example.com/v.mp4' },
          { durationSec: 0 },
        ),
      (err: unknown) => err instanceof FloatPlayError && err.code === 'INVALID_PAYLOAD',
    );

    const metaHttpBody: unknown[] = [];
    const metaHttpClient = new FloatPlayClient({
      fetch: async (input, init) => {
        if (String(input).endsWith('/v1/health')) {
          return new Response(JSON.stringify({ ok: true }), { status: 200 });
        }
        metaHttpBody.push(JSON.parse(String(init?.body ?? '{}')));
        return new Response(JSON.stringify({ ok: true, queueLength: 1 }), { status: 200 });
      },
    });
    await metaHttpClient.addToQueue(
      { url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ', title: 'Track' },
      {
        thumbnailUrl: 'https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg',
        durationSec: 212.5,
      },
    );
    assert.deepEqual(metaHttpBody[0], {
      payload: { url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ', title: 'Track' },
      thumbnailUrl: 'https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg',
      durationSec: 212.5,
    });
    assert.equal('thumbnailUrl' in (httpCalls[0]!.body as Record<string, unknown>), false);
    assert.equal('durationSec' in (httpCalls[0]!.body as Record<string, unknown>), false);

    let metaWs: MockWebSocket | null = null;
    const metaWsClient = new FloatPlayClient({
      fetch: null,
      createWebSocket: (url) => {
        const ws = new MockWebSocket(url);
        metaWs = ws;
        const origSend = ws.send.bind(ws);
        ws.send = (data: string) => {
          origSend(data);
          const req = JSON.parse(data) as RpcRequest;
          if (req.type === 'addToQueue' && req.requestId) {
            queueMicrotask(() => {
              ws.simulateServerEvent({ type: 'ack', requestId: req.requestId!, ok: true });
            });
          }
        };
        queueMicrotask(() => {
          ws.simulateOpen();
          queueMicrotask(() => {
            ws.simulateServerEvent({
              type: 'ready',
              version: '0.8.0',
              rpcPort: FLOATPLAY_RPC_PORT,
              authenticated: true,
            });
          });
        });
        return ws;
      },
    });
    await metaWsClient.connect();
    await metaWsClient.addToQueue(
      { url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ' },
      {
        playNext: true,
        thumbnailUrl: 'https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg',
        durationSec: 212,
      },
    );
    const metaAddReq = metaWs!.sent.find((r) => r.type === 'addToQueue');
    assert.equal(metaAddReq?.type, 'addToQueue');
    if (metaAddReq?.type === 'addToQueue') {
      assert.equal(
        metaAddReq.thumbnailUrl,
        'https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg',
      );
      assert.equal(metaAddReq.durationSec, 212);
      assert.equal(metaAddReq.playNext, true);
    }
    metaWsClient.disconnect();

    const metaLaunched: string[] = [];
    let metaAttempt = 0;
    const metaUriClient = new FloatPlayClient({
      fetch: null,
      wakeRetryIntervalMs: 10,
      wakeTimeoutMs: 500,
      launchUri: (uri) => {
        metaLaunched.push(uri);
      },
      createWebSocket: (url) => {
        metaAttempt += 1;
        const ws = new MockWebSocket(url);
        if (metaAttempt === 1) {
          queueMicrotask(() => ws.simulateFail('ECONNREFUSED'));
        } else {
          queueMicrotask(() => {
            ws.simulateOpen();
            queueMicrotask(() => {
              ws.simulateServerEvent({
                type: 'ready',
                version: '0.8.0',
                rpcPort: FLOATPLAY_RPC_PORT,
                authenticated: true,
              });
            });
          });
        }
        return ws;
      },
    });
    await metaUriClient.addToQueue(
      { url: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ' },
      {
        thumbnailUrl: 'https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg',
        durationSec: 212,
      },
    );
    const parsedMetaUri = new URL(metaLaunched[0]!);
    assert.equal(
      parsedMetaUri.searchParams.get('thumbnailUrl'),
      'https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg',
    );
    assert.equal(parsedMetaUri.searchParams.get('durationSec'), '212');
    metaUriClient.disconnect();
  });
});
