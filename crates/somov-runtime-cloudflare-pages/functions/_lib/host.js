const DO_TIMEOUT_MS = 5_000;

export async function readBounded(response, limit) {
  if (!response.body) {
    return { body: new Uint8Array(), truncated: false };
  }
  const reader = response.body.getReader();
  const chunks = [];
  let total = 0;
  let truncated = false;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) {
        break;
      }
      const chunk = value instanceof Uint8Array ? value : new Uint8Array(value);
      const remaining = limit - total;
      if (remaining <= 0) {
        truncated = true;
        await reader.cancel();
        break;
      }
      if (chunk.byteLength > remaining) {
        chunks.push(chunk.slice(0, remaining));
        total = limit;
        truncated = true;
        await reader.cancel();
        break;
      }
      chunks.push(chunk);
      total += chunk.byteLength;
    }
  } finally {
    reader.releaseLock();
  }
  const body = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    body.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return { body, truncated };
}

export function createHost(env) {
  return {
    nowMs() {
      return Date.now();
    },

    async fetch(spec) {
      if (spec.method !== "GET" && spec.method !== "POST") {
        return { error: "invalid_request" };
      }
      try {
        new URL(spec.url);
      } catch {
        return { error: "invalid_request" };
      }
      const controller = new AbortController();
      let timedOut = false;
      const timer = setTimeout(() => {
        timedOut = true;
        controller.abort();
      }, spec.timeoutMs);
      try {
        const response = await fetch(spec.url, {
          method: spec.method,
          headers: spec.headers,
          body: spec.body ?? undefined,
          redirect: "manual",
          signal: controller.signal,
        });
        const success = response.status >= 200 && response.status < 300;
        const limit = success ? spec.maxSuccessBytes : spec.maxErrorBytes;
        const declared = Number(response.headers.get("content-length"));
        if (success && Number.isFinite(declared) && declared > limit) {
          return { error: "response_too_large" };
        }
        const { body, truncated } = await readBounded(response, limit);
        if (success && truncated) {
          return { error: "response_too_large" };
        }
        return {
          status: response.status,
          headers: [...response.headers],
          body,
          truncated,
        };
      } catch {
        return { error: timedOut ? "timeout" : "network" };
      } finally {
        clearTimeout(timer);
      }
    },

    async doFetch(scopeHash, path, body) {
      if (!env.TOKEN_STORE) {
        return { error: "missing_binding" };
      }
      let timer;
      try {
        const stub = env.TOKEN_STORE.get(env.TOKEN_STORE.idFromName(scopeHash));
        const pending = stub.fetch(
          new Request(`https://token-store.internal${path}`, {
            method: "POST",
            headers: { "content-type": "application/json" },
            body,
          }),
        );
        const timeout = new Promise((resolve) => {
          timer = setTimeout(() => resolve(null), DO_TIMEOUT_MS);
        });
        const response = await Promise.race([pending, timeout]);
        if (response === null) {
          return { error: "timeout" };
        }
        return { status: response.status, body: await response.text() };
      } catch {
        return { error: "network" };
      } finally {
        if (timer !== undefined) {
          clearTimeout(timer);
        }
      }
    },
  };
}
