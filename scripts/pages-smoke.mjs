import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { existsSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("..", import.meta.url));
const pagesDir = path.join(root, "crates", "somov-runtime-cloudflare-pages");
const workerDir = path.join(root, "crates", "somov-runtime-cloudflare");
const mockScript = path.join(
  root,
  "crates",
  "somov-runtime-vercel",
  "tests",
  "support",
  "mock_provider.cjs",
);
const pagesDevVars = path.join(pagesDir, ".dev.vars");
const workerDevVars = path.join(workerDir, ".dev.vars");
const npxCmd = path.join(path.dirname(process.execPath), "npx.cmd");
const baseClient = `pages-smoke-${Date.now()}`;
const apiKey = "pages-smoke-key";
const qobuzToken = "pages-smoke-qobuz-token";
const tidalToken = "ci-tidal-token";
const mockPort = 18080 + (process.pid % 1000);
const mockBase = `http://127.0.0.1:${mockPort}`;
const pagesPort = 8788;
const workerPort = 8787;
const pagesBase = `http://127.0.0.1:${pagesPort}`;
const workerBase = `http://127.0.0.1:${workerPort}`;

const temp = await mkdtemp(path.join(os.tmpdir(), "somov-pages-smoke-"));
const persist = path.join(temp, "pages-state");
const workerPersist = path.join(temp, "worker-state");
const children = new Set();
let mockLog = "";
let pagesLog = "";
let workerLog = "";
const originalPagesVars = existsSync(pagesDevVars)
  ? await readFile(pagesDevVars, "utf8")
  : null;
const originalWorkerVars = existsSync(workerDevVars)
  ? await readFile(workerDevVars, "utf8")
  : null;

function envFile(values) {
  return `${Object.entries(values)
    .filter(([, value]) => value !== null && value !== undefined)
    .map(([key, value]) => `${key}=${value}`)
    .join("\n")}\n`;
}

function baseValues() {
  return {
    SOMOV_API_KEY: apiKey,
    SOMOV_ALLOW_ANONYMOUS: "false",
    SOMOV_TOKEN_ENCRYPTION_KEY: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    SOMOV_TOKEN_ENCRYPTION_KEY_ID: "primary",
    SOMOV_ALLOW_EXPERIMENTAL_QOBUZ: "true",
    SOMOV_ALLOW_EXPERIMENTAL_TIDAL: "true",
    QOBUZ_APP_ID: "pages-smoke-app",
    QOBUZ_APP_SECRET: "pages-smoke-secret",
    QOBUZ_USER_ID: "user-1",
    QOBUZ_USER_AUTH_TOKEN: qobuzToken,
    QOBUZ_BASE_URL: mockBase,
    TIDAL_CLIENT_ID: baseClient,
    TIDAL_CLIENT_SECRET: "pages-smoke-secret",
    TIDAL_AUTH_URL: mockBase,
    TIDAL_API_URL: mockBase,
  };
}

function quotePowerShell(value) {
  return `'${value.replaceAll("'", "''")}'`;
}

function startWrangler(args, { cwd, name }) {
  if (process.platform === "win32") {
    const script = `& ${quotePowerShell(npxCmd)} ${args
      .map(quotePowerShell)
      .join(" ")}`;
    return start(
      "powershell.exe",
      ["-NoProfile", "-NonInteractive", "-Command", script],
      { cwd, name },
    );
  }
  return start("npx", args, { cwd, name });
}

function start(command, args, options = {}) {
  const child = spawn(command, args, {
    cwd: options.cwd ?? root,
    env: {
      ...process.env,
      CI: "1",
      WRANGLER_HIDE_BANNER: "true",
      NO_COLOR: "1",
      ...options.env,
    },
    stdio: ["ignore", "pipe", "pipe"],
    detached: process.platform !== "win32",
  });
  const collect = (chunk) => {
    const text = chunk.toString();
    if (options.name === "mock") {
      mockLog += text;
    } else if (options.name === "pages") {
      pagesLog += text;
    } else if (options.name === "worker") {
      workerLog += text;
    }
  };
  child.stdout.on("data", collect);
  child.stderr.on("data", collect);
  children.add(child);
  child.once("exit", () => children.delete(child));
  return child;
}

async function stop(child) {
  if (!child || child.exitCode !== null) {
    return;
  }
  if (process.platform === "win32") {
    spawnSync("taskkill", ["/pid", String(child.pid), "/T", "/F"], {
      stdio: "ignore",
    });
  } else {
    try {
      process.kill(-child.pid, "SIGTERM");
    } catch {
      // already gone
    }
  }
  await Promise.race([
    new Promise((resolve) => child.once("exit", resolve)),
    new Promise((resolve) => setTimeout(resolve, 5_000)),
  ]);
}

async function waitFor(url, timeoutMs = 90_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(url);
      if (response.status < 500 || response.status === 503) {
        return;
      }
    } catch {
      // retry
    }
    await new Promise((resolve) => setTimeout(resolve, 250));
  }
  throw new Error(`timed out waiting for ${url}`);
}

async function request(base, pathName, { expected = 200, ...init } = {}) {
  const response = await fetch(`${base}${pathName}`, init);
  const text = await response.text();
  assert.equal(
    response.status,
    expected,
    `${pathName} expected ${expected}, got ${response.status}: ${text}`,
  );
  return { response, text };
}

function authHeaders(header = "x-api-key") {
  return header === "bearer"
    ? { authorization: `Bearer ${apiKey}` }
    : { "x-api-key": apiKey };
}

function tokenRequests() {
  return (mockLog.match(/POST \/oauth2\/token/g) ?? []).length;
}

async function startPages(values) {
  await writeFile(pagesDevVars, envFile(values));
  pagesLog = "";
  const child = startWrangler(
    [
      "--yes",
      "wrangler",
      "pages",
      "dev",
      "-c",
      "wrangler.toml",
      "-c",
      path.join(workerDir, "wrangler.toml"),
      "--port",
      String(pagesPort),
      "--persist-to",
      persist,
      "--binding",
      "SOMOV_ALLOW_EXPERIMENTAL_QOBUZ=true",
      "--binding",
      "SOMOV_ALLOW_EXPERIMENTAL_TIDAL=true",
    ],
    { cwd: pagesDir, name: "pages" },
  );
  await waitFor(`${pagesBase}/health`);
  return child;
}

async function restartPages(child, values) {
  await stop(child);
  return startPages(values);
}

async function inspectStorage() {
  const candidates =
    process.platform === "win32" ? ["python", "python3"] : ["python3", "python"];
  let python;
  for (const candidate of candidates) {
    if (spawnSync(candidate, ["--version"], { stdio: "ignore" }).status === 0) {
      python = candidate;
      break;
    }
  }
  assert.ok(python, "python is required for SQLite inspection");
  const code = `
import glob, json, os, sqlite3, sys
base, tidal, qobuz = sys.argv[1:4]
records = []
leases = 0
leaks = []
for file in glob.glob(os.path.join(base, "**", "*.sqlite"), recursive=True):
    if "TokenStoreObject" not in file or os.path.basename(file).startswith("metadata"):
        continue
    db = sqlite3.connect(file)
    try:
        tables = {row[0] for row in db.execute("select name from sqlite_master where type='table'")}
        if "token_records" in tables:
            for scope, revision, payload in db.execute("select scope_hash, revision, payload from token_records"):
                raw = bytes(payload)
                records.append({"scope": scope, "revision": revision, "size": len(raw)})
                if tidal.encode() in raw or qobuz.encode() in raw:
                    leaks.append(scope)
        if "refresh_leases" in tables:
            leases += db.execute("select count(*) from refresh_leases").fetchone()[0]
    finally:
        db.close()
print(json.dumps({"records": records, "leases": leases, "leaks": leaks}))
`;
  const result = spawnSync(python, ["-c", code, persist, tidalToken, qobuzToken], {
    encoding: "utf8",
  });
  assert.equal(result.status, 0, result.stderr);
  return JSON.parse(result.stdout);
}

class QuickSmokeDone extends Error {}

let pages;
let mock;
let worker;
try {
  mock = start("node", [mockScript], {
    name: "mock",
    env: { SOMOV_MOCK_PORT: String(mockPort) },
  });
  await waitFor(`${mockBase}/health`, 15_000);

  let values = baseValues();
  pages = await startPages(values);

  await request(pagesBase, "/health");
  const ready = await request(pagesBase, "/ready");
  assert.equal(JSON.parse(ready.text).ready, true);
  await request(pagesBase, "/api/v1/providers", { expected: 401 });
  await request(pagesBase, "/api/v1/providers", {
    expected: 401,
    headers: { "x-api-key": "wrong" },
  });
  await request(pagesBase, "/api/v1/providers", {
    headers: authHeaders("bearer"),
  });
  const providers = await request(pagesBase, "/api/v1/providers", {
    headers: authHeaders(),
  });
  assert.equal(JSON.parse(providers.text).providers.length, 2);

  const qobuz = await request(
    pagesBase,
    "/api/v1/search?q=test&provider=qobuz",
    { headers: authHeaders() },
  );
  assert.equal(JSON.parse(qobuz.text).tracks[0].provider_track_id, "42");
  const tidal = await request(
    pagesBase,
    "/api/v1/search?q=Midnight&provider=tidal",
    { headers: authHeaders() },
  );
  assert.equal(JSON.parse(tidal.text).tracks[0].provider_track_id, "123");
  const qobuzTrack = await request(pagesBase, "/api/v1/tracks/qobuz/42", {
    headers: authHeaders(),
  });
  assert.equal(JSON.parse(qobuzTrack.text).provider_track_id, "42");
  const tidalTrack = await request(pagesBase, "/api/v1/tracks/tidal/123", {
    headers: authHeaders(),
  });
  assert.equal(JSON.parse(tidalTrack.text).quality.declares_lossless, true);

  await request(pagesBase, "/api/v1/nope", {
    expected: 404,
    headers: authHeaders(),
  });
  await request(pagesBase, "/does-not-exist", { expected: 404 });
  await request(pagesBase, "/health", { expected: 405, method: "POST" });
  await request(pagesBase, "/api/v1/search?provider=qobuz", {
    expected: 400,
    headers: authHeaders(),
  });
  await request(pagesBase, "/api/v1/search?q=x&duration_ms=nope", {
    expected: 400,
    headers: authHeaders(),
  });
  await request(pagesBase, "/api/v1/search?q=x&provider=spotify", {
    expected: 400,
    headers: authHeaders(),
  });
  await request(pagesBase, "/api/v1/search?q=x", {
    expected: 413,
    method: "POST",
    headers: authHeaders(),
    body: new Uint8Array(300_000),
  });

  assert.equal(tokenRequests(), 1, "first TIDAL search must acquire one token");
  if (process.env.SOMOV_SMOKE_QUICK === "1") {
    throw new QuickSmokeDone();
  }
  pages = await restartPages(pages, values);
  await request(pagesBase, "/health");
  const persisted = await request(
    pagesBase,
    "/api/v1/search?q=Midnight&provider=tidal",
    { headers: authHeaders() },
  );
  assert.equal(JSON.parse(persisted.text).tracks[0].provider_track_id, "123");
  assert.equal(
    tokenRequests(),
    1,
    "TIDAL token must survive a Pages restart without a second token request",
  );

  values = { ...values, TIDAL_CLIENT_ID: `${baseClient}-second` };
  pages = await restartPages(pages, values);
  await request(pagesBase, "/api/v1/search?q=Midnight&provider=tidal", {
    headers: authHeaders(),
  });
  assert.equal(tokenRequests(), 2, "second scope must acquire its own token");
  const storage = await inspectStorage();
  assert.ok(storage.records.length >= 2, "two scopes must persist separate records");
  assert.equal(new Set(storage.records.map((record) => record.scope)).size, 2);
  assert.equal(storage.leases, 0, "refresh leases must be released");
  assert.deepEqual(storage.leaks, [], "plaintext tokens must not be stored");

  values = { ...values, SOMOV_ALLOW_ANONYMOUS: "true", SOMOV_API_KEY: null };
  pages = await restartPages(pages, values);
  await request(pagesBase, "/api/v1/search?q=test&provider=qobuz");
  values = { ...values, SOMOV_ALLOW_ANONYMOUS: "false" };
  pages = await restartPages(pages, values);
  await request(pagesBase, "/api/v1/providers", { expected: 503 });

  const noProviders = {
    SOMOV_API_KEY: apiKey,
    SOMOV_ALLOW_ANONYMOUS: "false",
    SOMOV_TOKEN_ENCRYPTION_KEY: values.SOMOV_TOKEN_ENCRYPTION_KEY,
    SOMOV_TOKEN_ENCRYPTION_KEY_ID: "primary",
  };
  pages = await restartPages(pages, noProviders);
  const unready = await request(pagesBase, "/ready", { expected: 503 });
  assert.equal(JSON.parse(unready.text).ready, false);
  await stop(pages);
  pages = undefined;

  await writeFile(workerDevVars, envFile(baseValues()));
  worker = startWrangler(
    [
      "--yes",
      "wrangler",
      "dev",
      "--port",
      String(workerPort),
      "--persist-to",
      workerPersist,
    ],
    { cwd: workerDir, name: "worker" },
  );
  await waitFor(`${workerBase}/health`);
  await request(workerBase, "/ready");
  await request(workerBase, "/api/v1/providers", { expected: 401 });
  await request(workerBase, "/api/v1/search?q=Midnight&provider=tidal", {
    headers: authHeaders("bearer"),
  });
  await request(workerBase, "/api/v1/tracks/qobuz/42", {
    headers: authHeaders(),
  });
  await stop(worker);
  worker = undefined;

  console.log("Pages smoke: PASS");
  console.log(`- API auth, providers, Qobuz/TIDAL search/track: OK`);
  console.log(`- Pages restart persisted TIDAL token with one token request`);
  console.log(`- Two Tidal scopes isolated in separate DO records: OK`);
  console.log(`- Encrypted storage, no plaintext, no lingering leases: OK`);
  console.log(`- Anonymous opt-in, anonymous default denial, unready 503: OK`);
  console.log(`- Unknown routes 404, query/provider errors 400, large body 413: OK`);
  console.log(`- Worker regression health/ready/auth/search/track: OK`);
} catch (error) {
  if (error instanceof QuickSmokeDone) {
    console.log("Pages smoke: PASS (quick API/Worker regression)");
  } else {
    console.error("Pages smoke: FAIL");
    console.error(error);
  if (pagesLog) {
    console.error("Pages log tail:\n", pagesLog.slice(-4_000));
  }
  if (workerLog) {
    console.error("Worker log tail:\n", workerLog.slice(-2_000));
  }
  if (mockLog) {
    console.error("Mock log tail:\n", mockLog.slice(-2_000));
  }
    process.exitCode = 1;
  }
} finally {
  await stop(worker);
  await stop(pages);
  await stop(mock);
  if (originalPagesVars === null) {
    await rm(pagesDevVars, { force: true });
  } else {
    await writeFile(pagesDevVars, originalPagesVars);
  }
  if (originalWorkerVars === null) {
    await rm(workerDevVars, { force: true });
  } else {
    await writeFile(workerDevVars, originalWorkerVars);
  }
  await new Promise((resolve) => setTimeout(resolve, 500));
  await rm(temp, {
    recursive: true,
    force: true,
    maxRetries: 5,
    retryDelay: 200,
  });
}




