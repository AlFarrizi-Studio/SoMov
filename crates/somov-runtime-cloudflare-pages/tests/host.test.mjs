import assert from "node:assert/strict";
import http from "node:http";
import { after, before, test } from "node:test";

import { createHost } from "../functions/_lib/host.js";

let server;
let base;

before(async () => {
  server = http.createServer((request, response) => {
    const url = new URL(request.url, "http://127.0.0.1");
    if (url.pathname === "/ok") {
      response.writeHead(200, { "content-type": "text/plain" });
      response.end("ok");
      return;
    }
    if (url.pathname === "/echo") {
      const chunks = [];
      request.on("data", (chunk) => chunks.push(chunk));
      request.on("end", () => {
        response.writeHead(200, { "content-type": "text/plain" });
        response.end(Buffer.concat(chunks));
      });
      return;
    }
    if (url.pathname === "/redirect") {
      response.writeHead(302, { location: "/ok" });
      response.end();
      return;
    }
    if (url.pathname === "/slow") {
      setTimeout(() => {
        response.writeHead(200, { "content-type": "text/plain" });
        response.end("late");
      }, 250);
      return;
    }
    if (url.pathname === "/large") {
      response.writeHead(200, {
        "content-type": "text/plain",
        "content-length": "64",
      });
      response.end("x".repeat(64));
      return;
    }
    if (url.pathname === "/error") {
      response.writeHead(500, { "content-type": "text/plain" });
      response.end("e".repeat(64));
      return;
    }
    response.writeHead(404);
    response.end();
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  base = `http://127.0.0.1:${address.port}`;
});

after(async () => {
  await new Promise((resolve) => server.close(resolve));
});

function spec(path, overrides = {}) {
  return {
    method: "GET",
    url: `${base}${path}`,
    headers: [],
    timeoutMs: 2_000,
    maxSuccessBytes: 1_024,
    maxErrorBytes: 1_024,
    ...overrides,
  };
}

test("successful GET and POST", async () => {
  const host = createHost({});
  const get = await host.fetch(spec("/ok"));
  assert.equal(get.status, 200);
  assert.equal(Buffer.from(get.body).toString(), "ok");

  const body = new TextEncoder().encode("posted-body");
  const post = await host.fetch(
    spec("/echo", {
      method: "POST",
      headers: [["content-type", "text/plain"]],
      body,
    }),
  );
  assert.equal(post.status, 200);
  assert.equal(Buffer.from(post.body).toString(), "posted-body");
});

test("redirects are not followed", async () => {
  const host = createHost({});
  const response = await host.fetch(spec("/redirect"));
  assert.equal(response.status, 302);
});

test("timeout is normalized", async () => {
  const host = createHost({});
  const response = await host.fetch(spec("/slow", { timeoutMs: 30 }));
  assert.deepEqual(response, { error: "timeout" });
});

test("oversized success bodies are rejected", async () => {
  const host = createHost({});
  const response = await host.fetch(spec("/large", { maxSuccessBytes: 8 }));
  assert.deepEqual(response, { error: "response_too_large" });
});

test("error bodies are truncated to the configured prefix", async () => {
  const host = createHost({});
  const response = await host.fetch(spec("/error", { maxErrorBytes: 8 }));
  assert.equal(response.status, 500);
  assert.equal(response.body.length, 8);
  assert.equal(response.truncated, true);
});

test("network failures are normalized", async () => {
  const host = createHost({});
  const response = await host.fetch(
    spec("/never", { url: "http://127.0.0.1:1/unreachable" }),
  );
  assert.deepEqual(response, { error: "network" });
});

test("invalid URLs and unsupported methods are rejected", async () => {
  const host = createHost({});
  const invalidUrl = await host.fetch(spec("/", { url: "not a url" }));
  assert.deepEqual(invalidUrl, { error: "invalid_request" });
  const invalidMethod = await host.fetch(spec("/ok", { method: "TRACE" }));
  assert.deepEqual(invalidMethod, { error: "invalid_request" });
});
