import init, { abi_version, handle_request } from "./generated/somov_pages.js";
import wasmModule from "./generated/somov_pages_bg.wasm";
import { createHost } from "./host.js";

const ABI_VERSION = 1;
const MAX_REQUEST_BODY_BYTES = 256 * 1024;

const ENV_NAMES = [
  "SOMOV_API_KEY",
  "SOMOV_ALLOW_ANONYMOUS",
  "SOMOV_TOKEN_ENCRYPTION_KEY",
  "SOMOV_TOKEN_ENCRYPTION_KEY_ID",
  "SOMOV_TOKEN_ENCRYPTION_PREVIOUS_KEYS",
  "QOBUZ_APP_ID",
  "QOBUZ_APP_SECRET",
  "QOBUZ_USER_ID",
  "QOBUZ_USER_AUTH_TOKEN",
  "QOBUZ_BASE_URL",
  "QOBUZ_USER_AGENT",
  "SOMOV_ALLOW_EXPERIMENTAL_QOBUZ",
  "TIDAL_CLIENT_ID",
  "TIDAL_CLIENT_SECRET",
  "TIDAL_AUTH_URL",
  "TIDAL_API_URL",
  "TIDAL_USER_AGENT",
  "TIDAL_COUNTRY_CODE",
  "SOMOV_ALLOW_EXPERIMENTAL_TIDAL",
];

let wasmReady;

function ensureWasm() {
  if (!wasmReady) {
    wasmReady = init({ module_or_path: wasmModule }).then(() => {
      if (abi_version() !== ABI_VERSION) {
        throw new Error("Pages ABI mismatch");
      }
    });
    wasmReady.catch(() => {
      wasmReady = undefined;
    });
  }
  return wasmReady;
}

function forwardedEnv(env) {
  const forwarded = { TOKEN_STORE_BOUND: Boolean(env.TOKEN_STORE) };
  for (const name of ENV_NAMES) {
    const value = env[name];
    if (typeof value === "string" && value.length > 0) {
      forwarded[name] = value;
    }
  }
  return forwarded;
}

function internalError() {
  return new Response(
    JSON.stringify({
      error: "internal_error",
      message: "runtime failed to process the request",
    }),
    {
      status: 500,
      headers: { "content-type": "application/json" },
    },
  );
}

export async function onRequest(context) {
  try {
    await ensureWasm();
    const { request, env } = context;
    const declared = Number(request.headers.get("content-length"));
    if (Number.isFinite(declared) && declared > MAX_REQUEST_BODY_BYTES) {
      return new Response(
        JSON.stringify({
          error: "request_too_large",
          message: "request body is too large",
        }),
        {
          status: 413,
          headers: { "content-type": "application/json" },
        },
      );
    }
    const body = request.body
      ? new Uint8Array(await request.arrayBuffer())
      : new Uint8Array();
    if (body.byteLength > MAX_REQUEST_BODY_BYTES) {
      return new Response(
        JSON.stringify({
          error: "request_too_large",
          message: "request body is too large",
        }),
        {
          status: 413,
          headers: { "content-type": "application/json" },
        },
      );
    }
    const requestJson = JSON.stringify({
      method: request.method,
      url: request.url,
      headers: [...request.headers],
    });
    const result = await handle_request(
      requestJson,
      body,
      JSON.stringify(forwardedEnv(env)),
      createHost(env),
    );
    const envelope = JSON.parse(result);
    const headers = new Headers();
    for (const [name, value] of envelope.headers) {
      headers.append(name, value);
    }
    return new Response(envelope.body, {
      status: envelope.status,
      headers,
    });
  } catch {
    return internalError();
  }
}

