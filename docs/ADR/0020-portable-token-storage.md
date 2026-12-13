# ADR 0020 — Portable Token Storage & Encryption at Rest (M3.4)

- Status: Accepted (M3.4)
- Date: 2026-12-11

## Context

M3.3 still has two provider-specific storage implementations in `somov-auth`:
`TokenStorage`/`FileTokenStorage` (Qobuz) and `TidalTokenStore`/
`FileTidalTokenStore`/`MemoryTidalTokenStore` (Tidal). Both write plaintext JSON, use
the filesystem from the auth crate, and duplicate atomic write, permission, and
revision logic. Serverless runtimes cannot use these implementations.

## Decision

### Contract

`somov-storage` provides an object-safe async `TokenStore`:

```rust
fn load(key) -> StorageFuture<Option<StoredRecord>>;
fn save(key, payload, condition) -> StorageFuture<RecordRevision>;
fn delete(key, condition) -> StorageFuture<()>;
```

- Native uses `Send + Sync`; wasm32 does not enforce thread bounds.
- `TokenKey` is validated and covers provider, application, account/subject, and
  purpose; canonical bytes are used for the file hash and AAD.
- `RecordRevision` + `WriteCondition` (`InsertOnly`, `ReplaceIfRevision`,
  `Unconditional`) and `DeleteCondition` prevent stale overwrites on backends that
  honor CAS.
- `StorageError` is sanitized; it carries no token/plaintext.

### Provider schema

- Qobuz still uses `StoredToken` (user auth token, user id, updated/expires).
- Tidal still uses `TidalTokenRecord` (access token, expiry, token type, scope).
- Serialization/validation stay in `somov-auth`; the file record includes a schema
  version and accepts the old format only through explicit migration.

### Native storage

`somov-storage-native` is the only filesystem adapter:

- `FileTokenStore` stores one file per SHA-256 key.
- Unix `0600`, atomic rename; Windows best-effort backup/rollback. Windows ACLs are not
  claimed equivalent to `0600`, and cross-process CAS is not claimed.
- `key_provider_from_env` reads `SOMOV_TOKEN_ENCRYPTION_KEY`, key id, and previous keys.
- `OsNonceSource` uses `getrandom`; failure means encryption failure (fail closed).
- `read_legacy_plaintext_token` reads old files without parsing; the server only calls
  it when `SOMOV_ALLOW_LEGACY_PLAINTEXT_TOKEN_IMPORT=true`.

### Encryption

- `EncryptedTokenStore` uses XChaCha20-Poly1305 from RustCrypto.
- Envelope: `v`, `alg`, `kid`, `nonce`, `revision_hint`, `rsv`, `ct`.
- AAD binds the canonical key scope, envelope/record version, algorithm, key id, and
  revision hint. Ciphertext cannot be moved to another provider/application/account.
- 32-byte key; 24-byte random nonce. No nonce from timestamp/PID/counter.
- `rotate_record` decrypts with the old key, then rewrites with the active key using
  CAS. Old keys must not be removed until all records are validated.
- Zeroization guarantees buffers owned by SoMov/`zeroize`; ciphertext, filesystem, DB
  client, and internal crypto/network copies are not claimed zeroized.

### Legacy migration

- Default `SOMOV_ALLOW_LEGACY_PLAINTEXT_TOKEN_IMPORT=false`; plaintext found without
  permission → `Configuration` (fail closed).
- Explicit migration: validate the typed record → write encrypted with CAS → reload and
  verify → only then return the manager. The original plaintext file is not overwritten.
- Operators must delete old files after verification. No token contents are logged.

### Runtime

- The native server creates one `EncryptedTokenStore<FileTokenStore>` and injects it
  into Qobuz/Tidal auth. Memory only with explicit opt-in.
- Vercel compiles but has no durable backend yet; it does not use the local filesystem.
- Worker/Pages compile the storage contract but have no Durable Object/D1 adapter yet.
- Cloudflare Durable Object/D1 and Vercel PostgreSQL/Redis are planned work for the next runtime
  milestone.

## Consequences

- Positive: one storage contract for native and future durable backends.
- Positive: native tokens encrypted at rest with key rotation and AAD scope.
- Positive: `somov-auth` no longer depends on the filesystem and can be compiled for
  wasm32.
- Negative: auth constructors changed and the native file format changed (migration
  required).
- Negative: native cross-process CAS is process-local only; a distributed lease does
  not exist yet.
- Neutral: provider schema, quality, provenance, and the playback veto are unchanged.
