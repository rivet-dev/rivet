# pkg/tls: TLS 1.3 and X.509 path validation, sans-I/O

> [!WARNING]
> **Blood TLS is early pre-alpha and unaudited. Do not use it in production.** APIs will change.
> See [audit onboarding](tls-audit-onboarding.md).

Caller supplies incoming bytes, verification time and 32 fresh random bytes per handshake.
`step` consumes complete records from `rx` and appends outgoing records to `tx`. Pure Blood over
`std`, with no foreign symbols or package C sources. `pkg/tls/package.blood` currently declares
`caps: [.Fs]` solely because `TrustStore.system()` requests `std.sys.TlsRoots` (which currently
widens from `.Fs` because manifests have no dedicated `.TlsRoots` word; the manifest therefore
permits `.Fs`, though no non-test function in `pkg/tls` requests `std.sys.Fs` or any other host
service).

Both roles support all three RFC 8446 §B.4 suites, X25519/P-256, at most one HelloRetryRequest and
ALPN. The server selects an SNI identity with optional fallback and signs CertificateVerify with
Ed25519, ECDSA P-256/P-384 (RFC 6979), or RSA-PSS (`rsa_pss_rsae_sha256/384/512`) for
2048–4096-bit two-prime keys. RSA-PSS signing is blinded and post-checked (a failed post-check wipes the candidate signature before returning `BadSignature`); signing failures (blinding
exhaustion, failed `r * r^-1 == 1 mod n`, malformed packed RSA keys, mismatched key/scheme pairs)
fail `BadSignature` rather than trapping, and in a server handshake fail `Rule.InternalError`
(`internal_error`) before `ServerHello`. Client verifies Ed25519, ECDSA P-256/P-384, RSA-PSS
(`rsa_pss_rsae_*`, `rsa_pss_pss_*`); PKCS#1 v1.5 is certificate-only.

`ServerIdentity.from_pem` loads a leaf-first chain (up to 8 certificates) and an unencrypted
key: PKCS#8 (Ed25519, P-256/P-384, two-prime RSA), SEC1 (P-256/P-384), or PKCS#1 (two-prime RSA); encrypted keys are rejected. It
checks links, CA/usage constraints, RSA CRT relations and key correspondence. `ServerKey` is a public type with private fields wrapped behind linear `WipeGuard` (cleared via `wipe`); RSA needs an `rsaEncryption` leaf key.
The client checks chain, trust store, time and SAN DNS/IP; common names never establish identity.

TLS 1.3 only; NewSessionTicket is parsed and discarded. No resumption, 0-RTT, client certificate
authentication, `rsa_pss_pss_*` leaf signing or OCSP/CRL checking.

## Using it

`Net` is the transport: `read` appends arrived bytes and returns how many (0 at EOF);
`write` sends a buffer and empties it.

```blood
fn connect(cfg: ClientConfig, seed: [u8; 32], now: std.time.Timestamp, mut rx: std.bytes.Bytes, mut tx: std.bytes.Bytes) -> Session needs { Net } fails { Error } {
    defer Net.write(mut tx) // a step that fails leaves its alert in `tx`: send it on every way out
    loop (hs: TlsHandshake = TlsHandshake.client(cfg, seed, now)) {
        match hs.step(mut rx, mut tx)? {
            Progress.Established { session, peer } => break session
            Progress.NeedMore { hs: waiting } => {
                Net.write(mut tx)
                if Net.read(mut rx) == 0 { fail Error.Truncated { at: waiting.abort() } }
                continue(waiting)
            }
        }
    }
}
```

Call `tx.reserve(tls.sealed_len(plain.len))` before `session.seal(plain, mut tx)`. Writes become
records of at most 16,384 content bytes. The receiver checks the 16,640-byte ciphertext ceiling
before opening, then the 16,385-byte inner limit **including** type and padding after
authentication.

`session.update_keys(.Requested, mut tx)` appends KeyUpdate under the current write key then
switches to the next at sequence zero; `.NotRequested` rotates only sending. `open` handles peer
updates, replying in `tx`; flush `tx` even with no app data. Writes rotate at 2²³ records; `open`
requests `KeyUpdate(update_requested)` once per epoch at 2²³ and fails `SeqOverflow`
(`internal_error`) before decrypting at 2²⁴ (§5.5).

A peer `KeyUpdate(update_requested)` is answered once. While its answer sits at `tx`'s tail
(`0 < tx.len() <= saved.len`, tag unsent), further requests ratchet the read key without a reply
(§4.6.3). `open` checks the saved answer's trailing 16-byte AEAD tag (or remaining suffix <16); partial drains
set `saved.len = tx.len()`; the note clears on full drain (`tx.len() == 0`), growth past
`saved.len`, another buffer with nonmatching tail, or an appended trailing record (`.Requested`,
`seal`, `seal_pair`, `seal_empty`, teardown).

A session ends with `close_notify` or `abort`. EOF before authenticated `close_notify` is
truncation: `mark_failed` wipes both keys and exhausts both sequence numbers in place, so later
`seal`/`open` fails `SeqOverflow`. On `open` failure, send the pending alert and abort.

```sh
blood map pkg/tls
blood test pkg/tls/
```

## Rules

- One namespace: free `priv fn` items share its one-owner rule; use clear names or file-local `priv fn Type.helper`. A test title matching a definition's (`test "be16"`) is `duplicate_definition`.
- Secrets use `std.crypto` constant-time helpers for compares, selects and copies, never bare `==`, `if` or table indexes; public values may take any time.
- Docs and tests cite the RFC section; it decides, both fixed in one commit.

## Record protection

Plain Blood with no C sources and no secret-indexed memory table
lookups. Both AES-GCM and ChaCha20-Poly1305 check the whole 16-byte tag in constant time with `ct_eq16` (stitched SIMD
`chacha20_poly1305_open` writes into `out`'s spare tail then calls `Bytes.truncate_zeroize` on tag
mismatch before returning).

## Using another TLS library

Only `http.HttpStream` and its helpers use the `http.Tls` service and can swap libraries via
another layer. Other HTTP clients/servers and `pkg/pg` call `pkg/tls` directly:
`http.ClientFetch`, `http.Client.Reactor`, `http.H2Socket`, `http.accept_tls`.

## CI verification coverage

These automated checks are not an independent audit. The push and pull request workflows do not run
for `compiler/**` changes, and they build with the pinned seed compiler. `compiler-release.yml` runs
`tools/binsec`, `tools/ctgrind`, `tools/wycheproof`, and `tools/tls-limbo` against the compiler
being released (all four are required gates for `release` and `publish`).

The automated cryptography workflows cover `std.crypto` and `pkg/tls` together (repo-wide counts,
not `pkg/tls`-only):

- **`tools/binsec`** (`.github/workflows/crypto-binsec.yml` and `.github/workflows/compiler-release.yml`):
  every target in `tools/binsec/targets.tsv` (`secure` checks covering `pkg/tls` and `std.crypto`,
  including secret erasure, plus `insecure` negative controls), run with BINSEC/Rel on the Linux baseline `x86-64` (SSE2) software
  path (6-way sharded in `compiler-release.yml`) with
  `BLOOD_LTO=off` in automated CI (`thin`/`full` are manual `workflow_dispatch` only). CPUID
  latches pin off AES-NI, PCLMULQDQ, and SHA-NI, and results hold only for the fixed public lengths tested.
  `x86-64-v3` (AVX2/BMI2) is outside `tools/binsec`.
- **`tools/ctgrind`** (`.github/workflows/crypto-ctgrind.yml` and `.github/workflows/compiler-release.yml`):
  33 fail-closed Valgrind Memcheck suites (covering `std.crypto` and `pkg/tls`; in those suites,
  only key setup and `*_seal` paths run with poisoned secrets, while `aes_gcm_open`,
  `chacha20_poly1305_open`, and `HalfConn.open` run with unpoisoned keys for functional round-trip
  and tampered-tag checks only; poisoned-secret `HalfConn.open` runs only inside the tracked capped
  `tls-record-open` suite below), 2 negative
  controls (branch and address taint), and a fail-closed zero-`div`/`idiv` `objdump` gate on Linux
  `x86-64` (plus `udiv`/`sdiv` on `aarch64-unknown-linux-gnu` via `--arm64-div`, and
  `// ctgrind:allow(...)` anchor resolution for `rsa_sign.blood`). Push and PR runs execute
  `x86-64-v3` with `BLOOD_LTO=off` (`generic` and `thin`/`full` LTO are manual `workflow_dispatch`
  only); automated `generic` coverage and `BLOOD_LTO=thin`/`full` run in the release workflow's
  `x86-64-v3`/`generic` × `off`/`thin`/`full` matrix. `tools/ctgrind` does not latch `__blood_cpuid_*`,
  so it executes whichever AES-NI, PCLMULQDQ, or SHA-NI path Valgrind and the runner CPU expose
  (`x86-64-v3` itself does not statically enable those instructions). It is dynamic taint analysis
  over executed inputs for secret-dependent branches and memory addresses, not an exhaustive proof.
  Both workflows also pass `--include-known-leaks` to run 4 tracked `pkg/tls` known-leak audit
  suites (`tls-ec-mul`, `tls-ecdsa-sign`, `tls-rsa-pss` — which exercises `rsa_pss_sign` /
  `rsa_pss_sign_message` and therefore `rsa_crt_sign` — and `tls-record-open`; see `tools/ctgrind/`
  for per-suite caps and baseline sites). Findings within their documented sites and error/context
  caps emit warnings and do not block; exceeding a cap, introducing an unexpected error, missing
  the completion marker, or crashing still fails the run.
- **`tools/wycheproof`** (`.github/workflows/crypto-wycheproof.yml` and `.github/workflows/compiler-release.yml`): 52 pinned C2SP Wycheproof
  files (38 calling `pkg/tls` verification/ECDH entry points directly — 12,735 executed, 299
  skipped, 13,034 total — and 14 targeting `std.crypto` primitives, with `ed25519` also verifying
  `publicKeyDer` via `tls.Cert.parse`; 14,963 executed, 506 skipped for unsupported parameters,
  15,469 total), plus the built-in BLAKE3 vector suite (105 checks; 15,068 executed across 53
  suites).
- **`tools/tls-limbo`** (`.github/workflows/crypto-limbo.yml` and `.github/workflows/compiler-release.yml`): pinned C2SP `x509-limbo` X.509
  path-validation suite (9,810 total, 9,762 run, 9,740 passing, 9 `skips.tsv` rules covering 48
  non-goal cases). The 22 `xfail.tsv` entries are 21 `false_accept` cases, where `pkg/tls`
  accepts a chain the suite rejects, and 1 `false_reject`. The file gives the reason for each.
- **Not in CI:** the BoringSSL BoGo shim in `tools/tls-bogo` (200 `DisabledTests`, 20 `XFailTests`)
  and 5 libFuzzer + ASan harnesses that aren't in the public repository yet. Argon2 is in none of
  the suites above.
- **Outside automated CI constant-time coverage:** hardware-accelerated `x86-64` paths are latched
  off in `tools/binsec` (and not guaranteed to execute in `tools/ctgrind`), dynamic `arm64`
  execution (including ARMv8 AES/PMULL) is not exercised by either constant-time gate (only the
  static `udiv`/`sdiv` gate runs via `ctgrind --arm64-div`), `x86-64-v3` is outside
  `tools/binsec`, `generic` and `thin`/`full` LTO in `tools/ctgrind` are release-only (not run on
  push/PR), and `thin`/`full` LTO in `tools/binsec` are manual `workflow_dispatch` only.

## Check the server against OpenSSL

To verify a `pkg/tls` server against OpenSSL 3 on loopback, run a `pkg/tls/io` `Handshake.server` listener on `127.0.0.1:8443` with a certificate chain and key for `example.test` (serving one connection at a time and sending `close_notify` after each handshake), then probe it from another terminal (Linux, OpenSSL 3):

```sh
for suite in TLS_AES_128_GCM_SHA256 TLS_AES_256_GCM_SHA384 TLS_CHACHA20_POLY1305_SHA256; do
  for group in X25519 P-256 P-384:P-256; do
    timeout 5s openssl s_client -connect 127.0.0.1:8443 -tls1_3 \
      -ciphersuites "$suite" -groups "$group" -alpn http/1.1 \
      -servername example.test -verify_hostname example.test \
      -CAfile root.pem -verify_return_error -brief -ign_eof </dev/null || exit 1
  done
done
```

`P-384:P-256` offers a first share the server cannot use, so it must request P-256.
