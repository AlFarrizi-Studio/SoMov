# Integration tests

Test di direktori ini dijalankan setelah crate inti memiliki implementasi (M1+):

- `matching/` — ISRC, normalisasi, durasi, versi/edition, fuzzy, ambiguitas.
- `providers/` — kontrak mock Qobuz/Tidal, parsing response, error mapping.
- `quality/` — matriks format/bit depth/sample rate, strict preset, preview, Atmos.
- `failover/` — recording identity lintas provider, expiry, retry policy.
- `protocol/` — kontrak BitChord dan Mochy (manifest, search, stream, auth).

Test provider nyata hanya dijalankan dengan akun yang sah dan tidak boleh masuk CI publik.
