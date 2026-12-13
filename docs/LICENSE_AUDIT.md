# LICENSE AUDIT

## 1. Project license

SoMov v3 is licensed **MIT OR Apache-2.0** (dual license). The `LICENSE-MIT` and
`LICENSE-APACHE` files are in the root.

## 2. Reference repository licenses

| Repository | License | Evidence |
|---|---|---|
| `confnameless/confih-addon` | GNU GPL v3.0 | `LICENSE` lines 1–2; `pyproject.toml` metadata `GPL-3.0-or-later` |
| `kushagrasinghx/BitChord` | GNU GPL v3.0 | `LICENSE` lines 1–2 |
| `realidkroo/Mochy-Music` | GNU GPL v3.0 | `LICENSE` lines 1–2 |

No reference repository is MIT/Apache licensed. Claims to the contrary are false.

## 3. Clean-room policy

SoMov **does not copy code** from the GPL repositories above. What is used:

- facts about API behavior (endpoints, fields, request order, observed format IDs);
- host protocol contracts (BitChord/Mochy) that are documented publicly;
- high-level architecture ideas (search → match → resolve → validate → return);
- test scenarios and edge cases as inspiration, rewritten from scratch.

What is **not** used:

- copies of Python/Kotlin/Java source;
- copies of comments, internal function names, or file structure;
- a copy of the Python verifier `app/vendor/bitchord_addon_auth.py`;
- copies of UI/dashboard/assets;
- client secrets or tokens from the repositories.

API facts and JSON field names required for interoperability (for example `tracks`,
`bitDepth`, `manifest`) are not protected creative expression; nevertheless, the Rust
implementation is written independently.

## 4. BitChord auth verifier

Confih vendors `app/vendor/bitchord_addon_auth.py` and says it comes from official
BitChord documentation. That file is in a GPL repository, so it **must not be
copied** into SoMov without a license decision.

SoMov will implement the verifier in Rust based on protocol facts:

- JWT EdDSA Ed25519 + JWKS;
- claims `iss`, `aud`, `exp`, `iat`, `cnf.jwk`;
- ECDSA P-256 proof `v1.<timestamp>.<r||s>`;
- canonical four-line message;
- 401 response header.

The implementation must be written from scratch and tested with its own test vectors. If
official BitChord documentation becomes available in the future under a permissive license,
the implementation can be re-verified against it.

## 5. License impact on architecture

ADRs recording this impact:

- `ADR/0001-source-resolver.md`
- `ADR/0002-qobuz-provider.md`
- `ADR/0003-tidal-provider.md`
- `ADR/0004-authentication.md`
- `ADR/0005-quality-resolution.md`
- `ADR/0006-stream-delivery.md`
- `ADR/0007-addon-adapters.md`

All ADRs state that Confih/BitChord/Mochy are behavior references only, not source
code. There is no GPL derived work in this workspace.

## 6. Evaluated dependencies

Metadata was fetched with `cargo info` on 2026-12-09. All the following licenses are compatible
with MIT OR Apache-2.0; `BSD-3-Clause` (ed25519-dalek) is a permissive license and
is acceptable with attribution.

| Crate | Version | License | Rust-version |
|---|---|---|---|
| tokio | 1.54.1 | MIT | 1.85 |
| axum | 0.8.9 | MIT | 1.80 |
| reqwest | 0.13.5 | MIT OR Apache-2.0 | 1.85.0 |
| serde | 1.0.230 | MIT OR Apache-2.0 | 1.71 |
| serde_json | 1.0.157 | MIT OR Apache-2.0 | 1.71 |
| moka | 0.12.16 | (MIT OR Apache-2.0) AND Apache-2.0 | 1.71.1 |
| governor | 0.10.4 | MIT | unknown |
| secrecy | 0.10.3 | Apache-2.0 OR MIT | 1.60 |
| zeroize | 1.9.2 | Apache-2.0 OR MIT | 1.85 |
| tracing | 0.1.44 | MIT | 1.65.0 |
| tracing-subscriber | 0.3.23 | MIT | 1.65.0 |
| strsim | 0.11.1 | MIT | 1.56 |
| thiserror | 2.0.21 | MIT OR Apache-2.0 | 1.77 |
| async-trait | 0.1.92 | MIT OR Apache-2.0 | 1.71 |
| md-5 | 0.11.0 | MIT OR Apache-2.0 | 1.85 |
| wiremock (dev) | 0.6.5 | MIT OR Apache-2.0 | not listed |
| tempfile (dev) | 3.27.0 | MIT OR Apache-2.0 | 1.63 |
| p256 | 0.14.0 | Apache-2.0 OR MIT | 1.85 |
| ed25519-dalek | 3.0.0 | BSD-3-Clause | 1.85 |
| jsonwebtoken | 12.0.0 | MIT | 1.88.0 |
| url | 2.5.9 | MIT OR Apache-2.0 | 1.63 |
| toml | 1.2.3+spec-1.1.0 | MIT OR Apache-2.0 | 1.85 |

Notes:

- `moka` has an Apache-2.0 component; attribution is still required.
- `ed25519-dalek` BSD-3-Clause requires a notice; there is no copyleft.
- `governor` does not list a rust-version; the actual MSRV must be verified when pinning.
- All versions are a snapshot; final pinning happens at M1 after feature review.

## 7. License for generated/AI code

SoMov code is written for this project and licensed MIT OR Apache-2.0. No third-party
provenance certificates are claimed. Contributors must ensure they do not
copy code from incompatible sources.

## 8. Distribution compliance

If SoMov distributes binaries:

- include `LICENSE-MIT`, `LICENSE-APACHE`, and dependency notices;
- run `cargo deny check licenses` with the allowlist:
  `MIT`, `Apache-2.0`, `BSD-3-Clause`, `ISC`, `Unicode-3.0`, `Zlib`, `MPL-2.0`
  (MPL for dependencies only, not project code);
- do not add GPL/AGPL dependencies without an explicit decision and license review;
- retain required dependency `NOTICE`/copyright.

## 9. Trademarks and affiliation

Qobuz, Tidal, BitChord, Mochy Music, YouTube Music, and other names are their owners' trademarks.
SoMov is not affiliated with, endorsed by, or sponsored by them. Documentation
must not imply a partnership without a written agreement.

## 10. Conclusion

- GPL references: behavior audit only.
- SoMov: MIT OR Apache-2.0, no GPL code.
- Dependencies: permissive, with notice obligations.
- Remaining license risk: low, provided the clean-room policy is followed and dependencies
  are re-reviewed on every change.
