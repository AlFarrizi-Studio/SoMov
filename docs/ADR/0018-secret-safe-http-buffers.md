# ADR 0018 — Secret-Safe HTTP Request Buffers (M3.2.1)

- Status: Accepted (M3.2.1)
- Date: 2026-12-11

## Context

M3.2 moved Qobuz/Tidal to `somov-http`, but Tidal Client Credentials still built the
form body as `Zeroizing<Vec<u8>>` and then copied it into an ordinary `Vec<u8>` via
`.to_vec()`. That copy was handed to Reqwest and was not zeroized. The bearer header
also used `format!("Bearer ...")`, which creates an intermediate `String`. Qobuz login
put the token in the query without a sensitive marker.

## Decision

### Request body

- Add `SensitiveBody` with zeroize-on-drop (`zeroize::Zeroize`).
- `HttpBody` distinguishes `Plain` and `Sensitive`.
- `SensitiveBody::from_form_urlencoded` builds the form directly into the buffer with
  `byte_serialize`, worst-case capacity, no intermediate `String`, and no realloc.
- `SensitiveBody::into_vec` moves ownership to the transport without cloning.
- If a request fails before transfer, `Drop` zeroizes. After transfer, Reqwest/hyper
  owns the buffer and it is not guaranteed to be zeroized.

### Headers and query

- `try_sensitive_header` marks a sensitive header.
- `try_sensitive_bearer_auth` builds `Authorization: Bearer` through a temporary
  zeroizing buffer.
- `QueryValue::Sensitive(Zeroizing<String>)` marks a sensitive query.
- `Debug` redacts all queries, headers, and bodies.
- `http::HeaderValue` and the final URL still hold copies that SoMov cannot zeroize.
  This is documented, not claimed fully safe.

### Reqwest boundary

- `ReqwestTransport::client()` was removed because there were no consumers.
- Providers/auth use only `HttpTransport`; there is no native bypass.

## Consequences

- Positive: `.to_vec()` is no longer used for the Client Credentials body.
- Positive: application buffers are zeroized on drop/early error; cancellation does
  not leave sensitive buffers in persistent state.
- Positive: the bearer header does not create an ordinary intermediate `String`.
- Negative: zeroization does not cover Reqwest/hyper/TLS/hyper-rustls/OS copies.
- Neutral: Qobuz/Tidal wire formats, quality, provenance, and the playback veto are
  unchanged.

## Status update M3.2.2 (2026-12-11)

The M3.2.1 review found that `try_sensitive_header` only delegated to `try_header`
without setting the sensitivity flag on `http::HeaderValue`. M3.2.2 fixes this:

- `try_sensitive_header` validates the value, creates a `HeaderValue`, calls
  `set_sensitive(true)`, then inserts it.
- `try_sensitive_bearer_auth` does the same after building `Bearer <token>` from a
  `Zeroizing` buffer.
- `try_header` remains non-sensitive.
- New tests verify the flag, `HeaderValue`/`HeaderMap` Debug output, the wire value, and
  ordinary header behavior.

Wire format, body/query handling, auth/provider behavior, and the zeroization boundary
are unchanged.
