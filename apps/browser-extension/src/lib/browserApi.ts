export interface StorageReadableArea {
  get: (
    keys: string | string[],
    callback?: (items: Record<string, unknown>) => void,
  ) => Promise<Record<string, unknown>> | void;
}

/**
 * Returns the Promise-native `browser` WebExtension namespace (Firefox MV3) when available,
 * falling back to `chrome` (Chromium MV3 and Node test environments).
 */
export function getBrowserApi(): typeof chrome | undefined {
  const g = globalThis as { browser?: typeof chrome; chrome?: typeof chrome };
  if (g.browser) {
    return g.browser;
  }
  if (typeof chrome !== 'undefined') {
    return chrome;
  }
  return g.chrome;
}

/**
 * Reads a key from WebExtension storage using Promise-first invocation with NO callback argument
 * (required by Firefox's `browser.storage.*`), falling back to callback-style only when the
 * underlying implementation returns `undefined`.
 */
export function readStorageKeySafe(
  area: StorageReadableArea | undefined | null,
  key: string,
): Promise<Record<string, unknown> | undefined> {
  if (!area || typeof area.get !== 'function') {
    return Promise.resolve(undefined);
  }

  return new Promise((resolve) => {
    let settled = false;
    const finish = (items?: Record<string, unknown>): void => {
      if (settled) {
        return;
      }
      settled = true;
      resolve(items);
    };

    try {
      const maybePromise = (area.get as (keys: string) => unknown)(key);
      if (
        maybePromise &&
        typeof (maybePromise as Promise<Record<string, unknown>>).then === 'function'
      ) {
        void (maybePromise as Promise<Record<string, unknown>>).then(
          (items) => finish(items),
          () => finish(undefined),
        );
        return;
      }
    } catch {
      // Fall back to callback-style get() below when Promise-style call throws synchronously.
    }

    try {
      const cbResult = area.get(key, (items) => finish(items));
      if (
        cbResult &&
        typeof (cbResult as Promise<Record<string, unknown>>).then === 'function'
      ) {
        void (cbResult as Promise<Record<string, unknown>>).then(
          (items) => finish(items),
          () => finish(undefined),
        );
      } else if (cbResult === undefined) {
        setTimeout(() => finish(undefined), 0);
      }
    } catch {
      finish(undefined);
    }
  });
}

/**
 * Sends a runtime message using Promise-first invocation via `getBrowserApi()`, falling back to
 * callback-style only when `sendMessage` returns `undefined`.
 */
export function sendRuntimeMessageSafe<T = unknown>(message: unknown): Promise<T | undefined> {
  const api = getBrowserApi();
  const runtime = api?.runtime;
  if (!runtime || typeof runtime.sendMessage !== 'function') {
    return Promise.resolve(undefined);
  }

  return new Promise((resolve) => {
    let settled = false;
    const finish = (value?: T): void => {
      if (settled) {
        return;
      }
      settled = true;
      resolve(value);
    };

    try {
      const maybePromise = (runtime.sendMessage as (msg: unknown) => unknown)(message);
      if (maybePromise && typeof (maybePromise as Promise<T>).then === 'function') {
        void (maybePromise as Promise<T>).then(
          (res) => finish(res),
          () => finish(undefined),
        );
        return;
      }
    } catch {
      // Fall back to callback-style sendMessage() below when Promise-style throws synchronously.
    }

    try {
      const cbResult = (
        runtime.sendMessage as (msg: unknown, cb: (res?: T) => void) => unknown
      )(message, (res) => {
        void (runtime as { lastError?: unknown }).lastError;
        finish(res);
      });
      if (cbResult && typeof (cbResult as Promise<T>).then === 'function') {
        void (cbResult as Promise<T>).then(
          (res) => finish(res),
          () => finish(undefined),
        );
      } else if (cbResult === undefined) {
        setTimeout(() => finish(undefined), 0);
      }
    } catch {
      finish(undefined);
    }
  });
}

export interface NativeMessagingRuntimeLike {
  runtime?: {
    sendNativeMessage?: (
      application: string,
      message: unknown,
      callback?: (response: unknown) => void,
    ) => unknown;
    lastError?: { message?: string };
  };
}

/**
 * Sends a single Native Messaging request using Promise-first invocation (Firefox MV3),
 * falling back to callback-style invocation (Chromium MV3) when `sendNativeMessage` returns `undefined`.
 */
export function sendNativeMessageSafe<T = unknown>(
  api: NativeMessagingRuntimeLike | undefined | null,
  hostName: string,
  message: unknown,
): Promise<{ ok: true; response: T } | { ok: false; error: string }> {
  const runtime = api?.runtime;
  const sendNative = runtime?.sendNativeMessage;
  if (!runtime || typeof sendNative !== 'function') {
    return Promise.resolve({ ok: false, error: 'nativeMessaging API is unavailable' });
  }

  return new Promise((resolve) => {
    let settled = false;
    const finishOk = (response: T): void => {
      if (settled) return;
      settled = true;
      resolve({ ok: true, response });
    };
    const finishErr = (err: unknown): void => {
      if (settled) return;
      settled = true;
      const message =
        err instanceof Error
          ? err.message
          : typeof err === 'string' && err.trim().length > 0
            ? err
            : typeof err === 'object' &&
                err !== null &&
                'message' in err &&
                typeof (err as { message?: unknown }).message === 'string' &&
                (err as { message: string }).message.trim().length > 0
              ? (err as { message: string }).message
              : 'Native messaging call failed';
      resolve({ ok: false, error: message });
    };

    try {
      const maybePromise = (
        sendNative as (application: string, msg: unknown) => unknown
      ).call(runtime, hostName, message);
      if (maybePromise && typeof (maybePromise as Promise<T>).then === 'function') {
        void (maybePromise as Promise<T>).then(finishOk, finishErr);
        return;
      }
      if (maybePromise !== undefined) {
        finishOk(maybePromise as T);
        return;
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      // Only fall back to callback-style if the browser rejected missing callback arity.
      if (!/callback|argument|parameter|at least 3/i.test(msg)) {
        finishErr(err);
        return;
      }
    }

    try {
      const cbResult = sendNative.call(runtime, hostName, message, (response) => {
        const lastError = runtime.lastError;
        if (lastError?.message) {
          finishErr(lastError.message);
          return;
        }
        finishOk(response as T);
      });
      if (cbResult && typeof (cbResult as Promise<T>).then === 'function') {
        void (cbResult as Promise<T>).then(finishOk, finishErr);
      }
    } catch (err) {
      finishErr(err);
    }
  });
}

/** Formats a positive playback timestamp in seconds as `M:SS` or `H:MM:SS`. */
export function formatPipTimestamp(sec?: number): string | null {
  if (typeof sec !== 'number' || !Number.isFinite(sec) || sec <= 0) {
    return null;
  }
  const total = Math.floor(sec);
  if (total <= 0) {
    return null;
  }
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  const ss = String(seconds).padStart(2, '0');
  if (hours > 0) {
    return `${hours}:${String(minutes).padStart(2, '0')}:${ss}`;
  }
  return `${minutes}:${ss}`;
}

export interface PermissionsSnapshot {
  origins?: string[];
  permissions?: string[];
}

export interface PermissionsApiLike {
  contains?: (
    permissions: { origins?: string[] },
    callback?: (result: boolean) => void,
  ) => Promise<boolean> | void;
  request?: (
    permissions: { origins?: string[] },
    callback?: (granted: boolean) => void,
  ) => Promise<boolean> | void;
  getAll?: (
    callback?: (permissions: PermissionsSnapshot) => void,
  ) => Promise<PermissionsSnapshot> | void;
  onAdded?: {
    addListener: (
      callback: (permissions: PermissionsSnapshot) => void,
    ) => void;
  };
  onRemoved?: {
    addListener: (
      callback: (permissions: PermissionsSnapshot) => void,
    ) => void;
  };
}

export interface PermissionRequestResult {
  granted: boolean;
  error?: string;
}

function toPermissionErrorMessage(err: unknown): string {
  if (err instanceof Error && err.message.trim().length > 0) {
    return err.message;
  }
  if (typeof err === 'string' && err.trim().length > 0) {
    return err;
  }
  if (
    typeof err === 'object' &&
    err !== null &&
    'message' in err &&
    typeof (err as { message?: unknown }).message === 'string' &&
    (err as { message: string }).message.trim().length > 0
  ) {
    return (err as { message: string }).message;
  }
  return 'Permission request failed';
}

function invokePermissionBoolSafe(
  api: { permissions?: PermissionsApiLike } | undefined | null,
  methodName: 'contains' | 'request',
  origins: string[],
): Promise<boolean | null> {
  const permissions = api?.permissions;
  const fn = permissions?.[methodName];
  if (!permissions || typeof fn !== 'function') {
    return Promise.resolve(null);
  }
  const query = { origins };

  return new Promise((resolve) => {
    let settled = false;
    const finish = (value: boolean | null): void => {
      if (settled) {
        return;
      }
      settled = true;
      resolve(value);
    };

    try {
      const maybePromise = (fn as (perms: { origins: string[] }) => unknown).call(
        permissions,
        query,
      );
      if (maybePromise && typeof (maybePromise as Promise<boolean>).then === 'function') {
        void (maybePromise as Promise<boolean>).then(
          (res) => finish(Boolean(res)),
          () => finish(null),
        );
        return;
      }
      if (typeof maybePromise === 'boolean') {
        finish(maybePromise);
        return;
      }
    } catch {
      // Fall back to callback-style invocation below when Promise-style call throws synchronously.
    }

    try {
      const cbResult = fn.call(permissions, query, (res) => {
        finish(Boolean(res));
      });
      if (cbResult && typeof (cbResult as Promise<boolean>).then === 'function') {
        void (cbResult as Promise<boolean>).then(
          (res) => finish(Boolean(res)),
          () => finish(null),
        );
      } else if (cbResult === undefined) {
        setTimeout(() => finish(null), 0);
      }
    } catch {
      finish(null);
    }
  });
}

/**
 * Checks whether the extension holds host permission for `origins`.
 * Returns `null` when `permissions.contains` is unavailable or fails.
 */
export function checkHostPermissionSafe(
  api: { permissions?: PermissionsApiLike } | undefined | null,
  origins: string[],
): Promise<boolean | null> {
  return invokePermissionBoolSafe(api, 'contains', origins);
}

/**
 * Requests host permission for `origins` (Promise-first for Firefox MV3, callback fallback for Chromium).
 * Returns `false` when unavailable or rejected.
 */
export async function requestHostPermissionSafe(
  api: { permissions?: PermissionsApiLike } | undefined | null,
  origins: string[],
): Promise<boolean> {
  const result = await invokePermissionBoolSafe(api, 'request', origins);
  return result === true;
}

/**
 * Requests host permission for `origins` SYNCHRONOUSLY inside the caller's turn (critical for
 * Firefox MV3 user-gesture requirements — do not `await` before calling this).
 * Distinguishes explicit user denial (`{ granted: false }`) from API/manifest errors
 * (`{ granted: false, error }`).
 */
export function requestHostPermissionDetailed(
  api: { permissions?: PermissionsApiLike; runtime?: { lastError?: { message?: string } } } | undefined | null,
  origins: string[],
): Promise<PermissionRequestResult> {
  const permissions = api?.permissions;
  const fn = permissions?.request;
  if (!permissions || typeof fn !== 'function') {
    return Promise.resolve({
      granted: false,
      error: 'permissions.request API is unavailable',
    });
  }
  const query = { origins };

  return new Promise((resolve) => {
    let settled = false;
    const finish = (result: PermissionRequestResult): void => {
      if (settled) {
        return;
      }
      settled = true;
      resolve(result);
    };

    try {
      const maybePromise = (fn as (perms: { origins: string[] }) => unknown).call(
        permissions,
        query,
      );
      if (maybePromise && typeof (maybePromise as Promise<boolean>).then === 'function') {
        void (maybePromise as Promise<boolean>).then(
          (res) => finish({ granted: Boolean(res) }),
          (err) => finish({ granted: false, error: toPermissionErrorMessage(err) }),
        );
        return;
      }
      if (typeof maybePromise === 'boolean') {
        finish({ granted: maybePromise });
        return;
      }
    } catch (err) {
      const msg = toPermissionErrorMessage(err);
      if (!/callback|argument|parameter|at least 2|invocation/i.test(msg)) {
        finish({ granted: false, error: msg });
        return;
      }
    }

    try {
      const cbResult = fn.call(permissions, query, (res) => {
        const lastError = api?.runtime?.lastError?.message;
        if (lastError) {
          finish({ granted: false, error: lastError });
          return;
        }
        finish({ granted: Boolean(res) });
      });
      if (cbResult && typeof (cbResult as Promise<boolean>).then === 'function') {
        void (cbResult as Promise<boolean>).then(
          (res) => finish({ granted: Boolean(res) }),
          (err) => finish({ granted: false, error: toPermissionErrorMessage(err) }),
        );
      } else if (cbResult === undefined) {
        setTimeout(() => finish({ granted: false, error: 'Permission request timed out' }), 60_000);
      }
    } catch (err) {
      finish({ granted: false, error: toPermissionErrorMessage(err) });
    }
  });
}

/** Reads the extension's currently granted permissions snapshot when `permissions.getAll` is available. */
export function getAllPermissionsSafe(
  api: { permissions?: PermissionsApiLike } | undefined | null,
): Promise<PermissionsSnapshot | null> {
  const permissions = api?.permissions;
  const fn = permissions?.getAll;
  if (!permissions || typeof fn !== 'function') {
    return Promise.resolve(null);
  }

  return new Promise((resolve) => {
    let settled = false;
    const finish = (value: PermissionsSnapshot | null): void => {
      if (settled) {
        return;
      }
      settled = true;
      resolve(value);
    };

    try {
      const maybePromise = (fn as () => unknown).call(permissions);
      if (maybePromise && typeof (maybePromise as Promise<PermissionsSnapshot>).then === 'function') {
        void (maybePromise as Promise<PermissionsSnapshot>).then(
          (res) => finish(res ?? null),
          () => finish(null),
        );
        return;
      }
      if (maybePromise && typeof maybePromise === 'object') {
        finish(maybePromise as PermissionsSnapshot);
        return;
      }
    } catch {
      // Fall back to callback-style getAll() below.
    }

    try {
      const cbResult = fn.call(permissions, (res) => finish(res ?? null));
      if (cbResult && typeof (cbResult as Promise<PermissionsSnapshot>).then === 'function') {
        void (cbResult as Promise<PermissionsSnapshot>).then(
          (res) => finish(res ?? null),
          () => finish(null),
        );
      } else if (cbResult === undefined) {
        setTimeout(() => finish(null), 0);
      }
    } catch {
      finish(null);
    }
  });
}
