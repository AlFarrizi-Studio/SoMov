# ADR 0004 — Authentication and Token Management Model

- Status: Accepted (M0)
- Date: 2026-12-09

## Context

Qobuz and Tidal have different auth models. Qobuz separates app credentials and user
tokens; Tidal uses OAuth2 device code. BitChord adds host verification (JWT + proof).
Common mistakes: storing plaintext tokens, concurrent refresh, login loops, displaying
tokens on a dashboard, or accepting passwords through a public endpoint.

## Decision

1. Separate three layers:
   - application credentials (Qobuz app id/secret; Tidal client id/secret);
   - user authorization (Qobuz token + user id; Tidal access/refresh token);
   - host authorization (BitChord JWT + proof).
2. Qobuz:
   - token from the operator's own account; password login is only an explicit option;
   - refresh lock + 30-second guard;
   - atomic token file `0600`; old token deleted after success;
   - auth failure must not become a login loop.
3. Tidal:
   - device code flow with the polling interval respected;
   - refresh lock; access/refresh/expiry stored securely;
   - authorization revoked → manual reconnect.
4. BitChord:
   - Rust verifier from protocol facts (JWT EdDSA + P-256 proof);
   - public manifest; `/search` and `/stream` protected;
   - fail closed; JWKS cache; 401 `WWW-Authenticate: BitChord`.
5. No public endpoint to receive provider passwords/tokens.
6. All secrets redacted in logs/errors/responses; sensitive buffers zeroed.
7. Multiple accounts to avoid rate limits are prohibited.

## Consequences

- Positive: secrets do not leak; safe refresh; clear failures.
- Negative: implementation is more complex than storing tokens in config.
- Negative: BitChord auth adds cryptographic dependencies and a JWKS dependency.

## Rejected alternatives

- Storing tokens in public TOML: insecure.
- Refresh without a lock: races and invalid tokens.
- Accepting passwords via public `/login`: violates the specification.
- Copying the GPL Python verifier: violates the license.

## Compliance

Details in `AUTHENTICATION.md`; risks in `PROVIDER_COMPLIANCE.md`.
