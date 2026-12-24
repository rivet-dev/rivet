# External Auditor Onboarding Pack: Blood TLS 1.3 and X.509 Stack

- **Repository:** [anomalyco/blood](https://github.com/anomalyco/blood) (MIT license)
- **Snapshot date:** 2026-12-20, with line and test counts from 2026-12-21 (re-verify counts and
  hashes at the frozen audit commit)
- **Security status:** Early pre-alpha, unaudited pure-Blood TLS 1.3 and X.509 implementation. **Do
  not use it in production.** Automated CI checks are not an independent audit.
- **Audience:** Cryptography and systems-security auditors familiar with Rust, C, or Go.

This pack covers five topics:

1. A concise Blood language primer focused on semantics that affect cryptographic code.
2. The threat model, verified scope table, compiler TCB, and explicit non-goals.
3. A file-by-file reading map for `pkg/tls/`, `pkg/tls/io/`, and TLS-used `std/crypto/` files.
4. Exact commands to run existing verification suites and dump LLVM IR and assembly.
5. A reproducible build and commit-freeze checklist.

---

## 1. Blood Language Primer for Cryptography Auditors

Blood is a statically typed, compiled systems language with single ownership, explicit algebraic
effects, checked error propagation, and an LLVM release backend.

### 1.1 Memory Safety Without Garbage Collection

- **Single ownership and no hidden refcounts:** Values have one owner and are freed
  deterministically at scope exit. Containers (`buf<T>`, `Vec<T>`, `Map<K, V>`, `str`,
  `std.bytes.Bytes`) carry no garbage collector, no implicit reference counting, and no
  copy-on-write. Atomic reference counts appear only in `Shared<T>` and `Channel<T>`/`Sink<T>`; recursive enum
  variant cells are headerless and uniquely owned (deep-copied on `.clone()`, with no reference
  count).
- **Explicit copies:** Only fixed-width scalars and `@derive(Copy)` types copy bitwise. Heap owners
  require `.clone()`; borrowed views require `.to_owned()`.
- **Ownership moves:** Transferring ownership uses `move` in both the parameter declaration and the
  call site (`f(move x)`).
- **Linear (must-consume) types:** A `linear struct` or `linear enum` cannot be copied implicitly or
  silently dropped on any exit path, including early `return`, `?`, and `fail`. Every path must
  consume the value through a function that destructures or releases it (for example,
  `WipeGuard.disarm(move g)` in `pkg/tls/ct.blood` (private to `pkg/tls/ct.blood`, with a
  convention-internal `pub fn tls.internal.disarm_wipe_guard` wrapper used by sibling `pkg/tls/`
  files and standalone harnesses) and `Secret.wipe(move s)` in
  `std/crypto/secret.blood`).
- **Deterministic cleanup:** `defer` runs on normal returns and checked-failure exits (`?` and
  `fail`); it is not guaranteed to run on runtime traps (such as bounds checks or integer overflow)
  or abrupt process termination. `errdefer` runs only on checked-failure exits. In `pkg/tls`,
  `defer` is used to flush pending TLS alerts and wipe local scratch buffers.
- **Scoped arenas:** `provide { std.mem.Arena } { ... }` introduces a lexical arena; slices
  allocated with `std.slice.new` cannot escape that block.
- **Zero `unsafe` in `.blood` source:** Blood has no `unsafe` block syntax in regular `.blood` code.
  `pkg/tls` contains zero `unsafe`, zero package C sources, and zero `extern` blocks. Low-level
  memory operations live strictly behind trusted `std` `@intrinsic` declarations or `std.Unsafe`
  inside local FFI packages.
- **Bounds checks and runtime contracts:** Array, slice, and `Vec` indexing (`xs[i]`) traps
  (`bounds_check`) on out-of-bounds access. `requires` and `ensures` clauses on functions are
  checked at runtime and trap on violation; they are not erased compile-time proofs.

### 1.2 Capabilities, Effects, and Error Handling

- **Algebraic effect capabilities (`needs` / `provide`):** Functions list required services in
  `needs { S1, S2 }`. Callers must either propagate the requirement or satisfy it lexically with
  `provide { Layer } { ... }`. `main` automatically receives default `System*` layers.
- **Checked errors (`fails`):** Functions declare fallible error types in `fails { E1, E2 }`. There
  are no exceptions or stack unwinding. The return type always precedes `needs` and `fails`:

```blood
fn connect(cfg: ClientConfig, mut rx: std.bytes.Bytes) -> tls.Session
    needs { Net }
    fails { tls.Error }
```

- **Error operators:** `?` propagates a failure to the caller; `fail .Variant` (or
  `fail .Variant { field: value }`) raises a failure matching the declared `fails` set;
  `expr catch { E { .. } => v }` handles one error type per arm (`_ => ?` re-propagates);
  `expr ?? alt` evaluates `alt` when `expr` is `.None` or fails.
- **`pkg/tls` manifest capabilities:** `pkg/tls/package.blood` currently declares `caps: [.Fs]`
  (so the manifest permits filesystem-level authority today, with no network, process, environment,
  stdio, clock, or RNG access, and no `ffi` block). That `.Fs` entry is present only because
  `TrustStore.system()` (`pkg/tls/trust.blood`) declares `needs { std.sys.TlsRoots }`, and
  `Cap.TlsRoots` currently widens from `.Fs` because manifests have no dedicated `.TlsRoots` word
  (code holding only `std.sys.TlsRoots` cannot escalate to `std.sys.Fs`). No non-test function in
  `pkg/tls` declares `needs { std.sys.Fs }` or any other `std.sys.*` service; only `test_caps`
  lists host capabilities for test batches. Callers pass `seed: [u8; 32]` and
  `now: std.time.Timestamp` explicitly per handshake.
- **Explicit FFI boundaries:** A package may use `extern service`, `@export`, `@c_fn`, or
  `std.os.Libc` only when its `package.blood` declares `ffi: Ffi { symbols: [...] }` (exact symbol
  names or trailing `*`) with optional per-OS link blocks (`common`, `macos`, `linux`, `windows`).
  External dependencies that use FFI require `allow_ffi: true` (and `allow_callbacks` for exported
  callbacks) in the dependent's `Dep` entry, plus a root-only
  `Grant { via, caps, allow_ffi, allow_callbacks }` (matching by package name and `via` chain; exact
  BLAKE3 tree hashes remain pinned in `package.lock`) for transitive dependencies. As stated in
  `.github/SECURITY.md`, `allow_ffi: true` grants trusted native execution with host-process privileges; it
  is an audit manifest, not an OS sandbox.
- **Single namespace per package:** All `.blood` files in `pkg/tls` share `namespace tls`. `priv fn`
  restricts access outside the package while still occupying the package-wide name table, so helpers
  carry file-specific prefixes (for example, `rec_`, `hs_`, `mont_`, `der_`, `x509_`). All qualified
  paths use `.` rather than `::`.

### 1.3 Syntax Quick-Reference

| Construct | Blood syntax | Comparison (Rust / C / Go) |
| --- | --- | --- |
| Local binding | `let i: u64 = 0`, then `i += 1` | No `let mut`; locals are mutable until borrowed |
| Mutable parameter | `fn f(mut x: [u8])`, called as `f(mut a)` | Call site repeats `mut` (dot-call receiver omits `mut`) |
| Moved parameter | `fn f(move s: Key)`, called as `f(move k)` | Call site repeats `move` |
| Struct literal | `Pair { lo: a, hi }` or `Pair { lo: 1, ..p }` | Explicit fields; shorthand when variable matches field name |
| Option / Result | `.Some(v)`, `.None`, `.Ok(v)`, `.Err(e)` | Write `Option<T>.None` when no expected type is in scope |
| Pattern test / guard | `if x is .Some(v) { ... }`, `let .Some(v) = x else { return }` | No range (`0..=9`) or slice patterns; guards use `x if cond` |
| Exhaustive match | `match x { .A => 1, .B => 2 }` | All variants must be handled |
| Loops | `for i in 0..n`, `while cond`, `loop (a = 0) { continue(a + 1) }` | `loop (...)` binds loop state; exits via `break value` |
| Fixed array | `[u8; 32]` | Value type, length bounded by `u32.MAX` |
| Borrowed slice | `[u8]` | Pointer-and-length pair `{ ptr, i64 }` |
| Raw buffer | `buf<T>` | 24-byte `{ ptr, len, cap }` on 64-bit targets, no refcount |
| Growable collections | `Vec<T>`, `std.bytes.Bytes`, `str` | `Vec` wraps `buf<T>`; `str` is 24 bytes (up to 23 bytes inline) |
| Scalar widths | `u8`, `u16`, `u32`, `u64`, `i8`, `i16`, `i32`, `i64`, `f16`, `f32`, `f64` | No `u128`, `i128`, `usize`, or `isize`; lengths use `u64` |
| Numeric casts | `x.to_u64()`, `n.to_u8()` | No `as` cast; float-to-int saturates (`NaN -> 0`) |
| Bitwise NOT | `~x` | `!x` is logical NOT; `&`, `\|`, `^` match C/Rust/Go |
| Literals | `0xff`, `0o755`, `0b1010`, `42u64` | Leading zero is decimal (`0755` is 755); trailing `;` omitted |
| String interpolation | `"$name (${n + 1})"` | `$` interpolates in double-quoted strings; `r"..."` is raw |

**Implicit unsigned widening:** Blood implicitly zero-extends narrower unsigned integers (`u8`,
`u16`, `u32`) in exactly three positions when types are already known: (1) indexing and slice
offsets (`xs[i]`, `s[a..b]`) to `u64`, (2) equality and order comparisons (`==`, `!=`, `<`, `<=`,
`>`, `>=`) against a wider unsigned integer, and (3) shift counts where the right-hand operand is
narrower than the unsigned left-hand operand. Arithmetic, bitwise operators, signed pairs, and
cross-sign pairs require matching types.

**Integer arithmetic and overflow rules:**

- **No wrapping operator syntax:** Blood has no `+%`, `-%`, or `*%` operators.
- **Default trapping in dev and release:** Integer `+`, `-`, `*`, and unary `-` trap
  (`integer_overflow`) on overflow in **both** `--dev` and `--release` builds. Unsigned unary `-` is
  rejected at compile time.
- **Wrapping opt-out:** Use per-operation methods from `std/num.blood` (`wrapping_*`, `checked_*`,
  `saturating_*`) or annotate a function with `@overflow(wrap)`. `@overflow` is strictly
  **per-function** (never on blocks or namespaces); its only values are `wrap` and `trap`. Inside
  `@overflow(wrap)`, `+`, `-`, `*`, and unary `-` wrap modulo `2^width`, and shifts mask the shift
  count to `rhs & (width - 1)`.
- **Division and remainder always trap:** `/` (truncating toward zero) and `%` (sign of the left
  operand) always trap on `/ 0`, `% 0`, signed `MIN / -1`, and signed `MIN % -1`, even inside
  `@overflow(wrap)`. `division_by_zero` is checked before `integer_overflow`.
- **Shifts and rotates:** Outside `@overflow(wrap)`, `<<` and `>>` trap (`shift_out_of_bounds`) when
  the unsigned shift count is `>= width` (including negative signed counts). `>>` is logical on
  unsigned integers and arithmetic on signed integers. `rotate_left` and `rotate_right` always
  reduce the count modulo `width`.
- **Static prover elision:** `compiler/prove/domain/` upgrades checked operations to
  `nsw`/`nuw`, non-zero, or in-range forms when static range analysis proves the check cannot fire.
- **Auditor check:** Trapping arithmetic, bounds-checked slice indexing, and runtime `requires`
  clauses introduce conditional branches. Inside secret-bearing functions, inspect emitted IR and
  disassembly to verify that no trap branch or `requires` check depends on secret data.

### 1.4 Constant-Time Primitives and Zeroization

- **Constant-time helpers (`std/crypto/ct.blood`):** Provides `ct_eq`, `ct_eq_fixed`,
  `ct_carry_u64`, `ct_add_carry_u64`, `ct_borrow_u64`, `ct_add_wide`, `ct_is_zero_u64`,
  `ct_select_u8`, `ct_select_u32`, `ct_select_u64`, `ct_mask_u64`, `ct_pick_u64`, and `ct_copy_if`.
  - `ct_eq(a, b)` executes `a.len` iterations without branching on byte contents or
    `a.len != b.len`. When `b.len` is secret and `a.len > 0`, it has three documented limits: one
    branch selects a 1-byte zero slice when `b.len == 0` (revealing empty vs. non-empty `b`),
    clamping the read index to `0` for `i >= b.len` causes memory accesses to repeat `b[0]` across
    cache lines, and callers must bound untrusted `a.len`. Use `ct_eq_fixed` for equal-length tags
    (requires `a.len == b.len`, no index clamping), or compare fixed-length keyed MACs when length
    secrecy is required.
  - `ct_mask_u64`, `ct_select_*`, and `ct_copy_if` omit runtime `requires bit <= 1` guards to avoid
    branching on a secret bit; callers must pass `0` or `1`.
- **Optimizer barrier (`black_box`):** Declared in `std/num.blood` as `@intrinsic("black_box")` for
  fixed-width scalars and `bool`. On the LLVM backend (`compiler/llvm/llvm_body.blood`), it emits:

```llvm
%d = call <ty> asm sideeffect "", "=r,0,~{memory}"(<ty> %s)
```

  (widening `bool` and `f16` through `i32`) and marks the enclosing function `FnMemory.Impure`.
  These measures are intended to inhibit LLVM from folding masked selections back into conditional
  branches, and are not a formal guarantee of constant-time final machine code; auditors must verify
  the generated machine code (and run BINSEC/Rel and `ctgrind`) for each supported compiler version,
  target, and optimization flag. On direct native development backends (`compiler/dev_x64`,
  `compiler/dev_arm64`), `black_box` lowers as a plain copy.
- **Volatile zeroization:** `std.mem.volatile_zero` (`std/mem.blood`) maps to
  `@intrinsic("volatile_zero_bytes")`, which lowers in `compiler/llvm/llvm_rt_views.blood` to a
  non-zero length check followed by:

```llvm
call void @llvm.memset.p0.i64(ptr writeonly align 1 %base, i8 0, i64 %len, i1 true)
```

  and marks the enclosing function `FnMemory.Impure` to prevent dead-store elimination.
  `std.bytes.Bytes.zeroize()` and `Wipe` for `Vec<u8>` wipe the full backing capacity `0..cap()`,
  not only `0..len()`.
- **`std.crypto.Secret<T>` and `Wipe` (`std/crypto/secret.blood`):** `Wipe` defines `wipe_in_place`,
  `wipe_blank`, and `wipe_transfer`. `Secret<T>` is a `linear struct` holding a single-element heap
  `buf<T>`; its `std.Show` implementation emits `"<REDACTED>"`, `expose_bytes` / `with_bytes` expose
  only borrowed `[u8]` slices (preventing implicit copies of `[u8; N]`), `init_with` and `from_mut`
  avoid whole-value stack copies, and `Secret.wipe` / `Secret.wipe_with` consume and zeroize the
  slot. Note that `pkg/tls` uses `std.crypto.Wipe` and embeds its own `pub linear struct WipeGuard`
  (`pkg/tls/ct.blood`) inside inline state structs (`AeadKey`, `Sha2`, `Hmac`, `ServerKey`) rather
  than wrapping them in `Secret<T>`.
- **Allocation budgets:** `@budget(max_heap_allocs: 0)` (and `max_buffer_copies: 0`, `max_steps: N`)
  enforces zero heap allocations during tests and verification helpers in `std/crypto/*_tests.blood`
  and `pkg/tls/trust_tests.blood`.
- **Wiping caveats:** `volatile_zero` and `Secret.from_mut` clear addressable memory slots; they do
  not clear compiler-chosen register spills or stack slots below `%rsp` (such as callee-saved
  registers or the red zone). In `pkg/tls/rsa_sign.blood`, `rsa_ct_wipe` (and the 133-limb squaring
  scratch) clear `u64` arrays via `std.mem.volatile_zero_slice`. On the stitched SIMD path
  (`n >= CC_AEAD_SIMD_MIN`), `chacha20_poly1305_open` (`std/crypto/chacha20_poly1305.blood`) calls
  `out.write_spare(n, ...)` before tag
  verification and `out.truncate_zeroize(start)` on `BadTag`, restoring length and zeroizing written
  bytes while leaving the `n` bytes of reserved spare capacity allocated.

### 1.5 Mapping to LLVM IR and `std/crypto` Intrinsics

Compilation proceeds from `.blood` source through the compiler's incremental store,
type/effect/ownership checking, BIR (`compiler/bir/`), static range proving (`compiler/prove/`),
sharded textual LLVM IR (`compiler/llvm/`), and Clang/LLVM code generation and linking.

Running `blood build --release --emit-ir ENTRY -o OUT_DIR` writes sorted textual shard files
(`0000-<name>.ll`), `MANIFEST.txt` (entry, target, compiler version, compiler path, flags, and
per-shard byte lengths and digests), and `bootstrap.sh` (plus `bootstrap.ps1` for Windows targets),
implemented in `compiler/emit/emit_ir.blood`. Per `compiler/drive/cli_parse.blood`, `--emit-ir`
exports plain release IR and rejects `--lto`, `--pgo`, `--opt`, `--rt-prefix`, and sanitizers
(`--asan`, `--tsan`, `--ubsan`); those flags apply to the linked binary build.

In LLVM IR, internal Blood symbols follow `blood$$<qualified.name>$$<hash>` or `blood_<name>`, while
`@export("name")` emits the exact unmangled symbol (for example, `ct_*` in
`tools/binsec/harness/main.blood`). Runtime traps call `cold noreturn nounwind` helpers such as
`@__blood_trap_assertion_failed`.

`std/crypto/` declares seven `@intrinsic` operations:

| Intrinsic | Declared in `std/crypto/` | LLVM lowering | Behavior and hardware dispatch |
| --- | --- | --- | --- |
| `try_crypto_aes_ctr_xor` | `std/crypto/aes_gcm.blood` | `compiler/llvm/crypto/aes_gcm.blood` | Returns `bool`. Uses AES-NI on x86-64 (`+aes`, cached CPUID leaf 1 ECX bit 25) or ARMv8 AES on AArch64 (`NeonCrypto`, Linux `getauxval`, or Windows `IsProcessorFeaturePresent(30)`). Returns `false` without writing `dst` when absent so the bitsliced pure-Blood AES path runs. |
| `try_crypto_ghash_blocks` | `std/crypto/aes_gcm.blood` | `compiler/llvm/crypto/aes_gcm.blood` | Returns `bool`. Uses PCLMULQDQ on x86-64 (`+pclmul`) or ARMv8 PMULL64 on AArch64 over complete 16-byte blocks. Returns `false` when absent so the SIMD-swizzle software GHASH runs. |
| `crypto_sha256_blocks` | `std/crypto/sha256.blood` | `compiler/llvm/crypto/sha256.blood`, `compiler/llvm/crypto/sha256_avx2.blood` | Processes complete 64-byte blocks. Dispatches SHA-NI, 8-lane AVX2 plus a `noinline` 4-lane tail for `4..=7` blocks (volatile-zeroes its three 2,048-byte (6,144-byte) double-buffered / 1,024-byte stack message schedules before return or tail-call), or scalar on x86-64; ARMv8 SHA-256 on AArch64; `v128` on Wasm SIMD128; or scalar. |
| `try_crypto_sha512_blocks` | `std/crypto/sha512.blood` | `compiler/llvm/crypto/sha512.blood` | Returns `bool`. Uses ARMv8.2 SHA-512 instructions (gated under LLVM `+sha3` on AArch64 macOS `NeonCrypto` or Linux `getauxval` `HWCAP_SHA3 \| HWCAP_SHA512`) over complete 128-byte blocks. Returns `false` on x86-64 and other targets so pure-Blood SHA-512 runs. |
| `try_crypto_sha1_blocks` | `std/crypto/sha1.blood` | `compiler/llvm/crypto/sha1.blood` | Returns `bool`. Uses x86-64 SHA-NI instructions (gated under LLVM `+sha,+ssse3,+sse4.1` on Linux, macOS, and Windows via cached CPUID probe `@__blood_cpuid_shani`, skipped under `SimdIsa.Generic`, `monotonic_contracts`, or disable flags) or ARMv8 `FEAT_SHA1` instructions (gated under LLVM `+sha2` on Apple ARM64 `NeonCrypto` or Linux `getauxval` `HWCAP_SHA1`) over complete 64-byte blocks, keeping the schedule in vector registers (zero stack allocas). Returns `false` without writing `state` on Wasm32, Windows ARM64, CPUs without the feature, and other targets so pure-Blood SHA-1 runs. Not used by `pkg/tls`. |
| `atomic_addr` | `std/crypto/secret.blood`, `std/crypto/siphash.blood` | `compiler/llvm/llvm_body.blood` | Returns the address of a slot as `u64`. Used by `std.rt.crypto_volatile_zero_vec_u8` to inspect the `data` pointer and `cap` field of a 24-byte `Vec<u8>` header in place without copying. |
| `buf_grow_u8` | `std/crypto/secret.blood` | `compiler/llvm/buf.blood` | Exposes already-allocated spare tail bytes `used..cap` of a `buf<u8>` in place so `crypto_volatile_zero_vec_u8` wipes `[0..cap)` via `std.mem.volatile_zero` before truncating back to `0`. |

Outside `std/crypto/`, the TLS stack also reaches `@intrinsic("black_box")` (`std/num.blood`),
`@intrinsic("volatile_zero_bytes")` (`std/mem.blood`), `extern service std.os.RandomSys`
(`std/rand.blood`), and `extern service` plus `@intrinsic("rt_slice_ptr")` in
`std/sys/darwin_tls_roots.blood` and `std/sys/pal/win/tls_roots.blood`. (`compiler/llvm/crypto/sha1.blood`
lowers SHA-1 and is not used by `pkg/tls`.)

---

## 2. Threat Model and Explicit Non-Goals

### 2.1 Scope and Verified Line Counts

Counts below cover non-test `.blood` files as of 2026-12-21. **Raw LOC** counts every
line; **Code LOC** excludes blank lines and comment-only lines (`//` and `/* ... */`).
`package.blood` and `README.md` are counted separately. In Blood's `package.blood` syntax, `*`
matches across `/`, so `pkg/tls/handshake/` and `pkg/tls/x509/` belong to the `tls` package batch.

| Component | Files | Raw LOC | Code LOC | Notes |
| --- | ---: | ---: | ---: | --- |
| `pkg/tls` — client-only subset | 20 | 10,326 | 7,522 | Full `pkg/tls` minus the 6 server/issuance files below |
| `pkg/tls` — server and issuance subset | 6 | 3,326 | 2,855 | `handshake/server`, `handshake/server_wire`, `server_config`, `rsa_sign`, `sign`, `x509/write` |
| **`pkg/tls` total (non-test)** | **26** | **13,652** | **10,377** | Plus 30 test files (16,550 raw / 14,329 code, 485 tests), `README.md`, `package.blood` |
| `pkg/tls/io` (non-test) | 2 | 653 | 443 | `stream.blood`, `wire.blood`; plus 2 test files (1,514 raw / 1,381 code, 37 tests) |
| `std/crypto/` — TLS-used files | 12 | 7,990 | 6,523 | Excludes the 8 files in the next row (`hmac.blood` still references `sha1`) |
| `std/crypto/` — remaining files | 8 | 4,041 | 3,049 | `argon2`, `blake2b`, `blake2s`, `md5`, `redacted`, `sha1`, `sha3`, `siphash` (all 20 non-test: 12,031 raw / 9,572 code; 20 test files, 230 tests) |
| `std/rand.blood` | 1 | 298 | 200 | `std.sys.Random` (`getentropy` / `BCryptGenRandom`) and non-crypto SplitMix64 `Rng` |
| `std/sys/{tls_roots,darwin_tls_roots,pal/win/tls_roots}.blood` | 3 | 1,681 | 1,296 | `tls_roots`, `darwin_tls_roots`, `pal/win/tls_roots` |
| `compiler/llvm/` TLS crypto IR files | 3 | 1,063 | 875 | `aes_gcm`, `sha256_avx2`, `sha512`; plus SHA-256 emitter in `compiler/llvm/crypto/sha256.blood` and shared probe helpers in `compiler/llvm/crypto/probes.blood` |
| `compiler/llvm/crypto/sha1.blood` | 1 | 242 | 182 | Not used by `pkg/tls` |
| `pkg/http/tls` (optional adapter) | 4 | 1,965 | 1,764 | `http.Tls` provider `http.tls.Live` over `pkg/tls/io` + `pkg/tls`; plus 2 test files (4,987 raw / 4,538 code, 27 tests) |

Cumulative non-test `.blood` totals for common engagement scopes:

| Scope option | Files | Raw LOC | Code LOC |
| --- | ---: | ---: | ---: |
| `pkg/tls` client-only subset | 20 | 10,326 | 7,522 |
| `pkg/tls` full (client + server + issuance) | 26 | 13,652 | 10,377 |
| `pkg/tls` + `pkg/tls/io` | 28 | 14,305 | 10,820 |
| `pkg/tls` + `pkg/tls/io` + 12 TLS-used `std/crypto/` files | 40 | 22,295 | 17,343 |
| Above + `std/rand.blood` + 3 root loaders + 3 `compiler/llvm/` TLS IR files | 47 | 25,337 | 19,714 |
| Above + `pkg/http/tls` | 51 | 27,302 | 21,478 |

### 2.2 In-Scope Attackers and Security Goals

- **Active on-path network attacker:** Controls the network transport completely (may inject, drop,
  reorder, replay, truncate, fragment to 1-byte reads, or modify TLS records, handshake messages,
  and X.509 certificate chains). Includes algorithmic-complexity and resource-exhaustion inputs
  targeting DER parsing, PEM decoding, and X.509 path-search backtracking.
- **Remote timing attacker:** Measures response latency across repeated handshakes or records to
  extract private signing keys, key-exchange secrets, or authentication-tag/padding validity.
- **Local co-tenant cache and microarchitectural timing (caveats):** Secret-dependent branches,
  secret-indexed memory lookups, and integer division in secret-bearing paths are treated as bugs.
  However, existing automated checks (`tools/binsec` and `tools/ctgrind`) run only on Linux `x86-64`
  (not `arm64`), BINSEC latches `__blood_cpuid_*` to `1` (software path only), and neither tool
  models speculative execution (Spectre), CPU frequency scaling, execution-port contention, or
  register spills below `%rsp`. Resistance against co-tenant microarchitectural leakage beyond
  data-oblivious control flow and memory addresses is not currently verified.
- **Caller responsibilities:** Because `pkg/tls` is sans-I/O (declaring `caps: [.Fs]` only for
  `TrustStore.system()`'s `std.sys.TlsRoots`, with no network, clock, or RNG capability), callers
  must supply 32
  fresh OS-CSPRNG bytes (`seed: [u8; 32]`) and an accurate `now: std.time.Timestamp` per handshake,
  flush pending alert bytes in `tx` on error, and treat transport EOF before an authenticated
  `close_notify` as truncation by calling `abort` or failing the session.

### 2.3 Compiler and Toolchain TCB

- **In-scope compiler backend:** Blood's release LLVM backend (`blood build --release`, which is
  also the default for `blood build`) plus Clang 16+ and the host linker. The hand-authored LLVM IR
  cryptographic files (`compiler/llvm/crypto/aes_gcm.blood`, `compiler/llvm/crypto/sha256_avx2.blood`,
  `compiler/llvm/crypto/sha512.blood`, the SHA-256 emitter in `compiler/llvm/crypto/sha256.blood`, and
  shared probe helpers in `compiler/llvm/crypto/probes.blood`) and their CPUID/HWCAP
  dispatch routines are part of the cryptographic TCB.
- **Explicitly excluded backends:** Blood's direct native development backends (`compiler/dev_x64`,
  `compiler/dev_arm64`, selected via `--dev`) emit no optimizer, lower `black_box` as a plain copy,
  and are not checked by BINSEC/Rel or `ctgrind`. They are out of scope for production cryptography.
  Unoptimized LLVM builds (`--opt 0`) and the BIR VM (`--engine vm`) are likewise out of scope.
- **OS and hardware TCB:** OS CSPRNG (`getentropy` on POSIX in chunks of at most 256 bytes;
  `BCryptGenRandom` on Windows via `std/rand.blood`), OS certificate root stores and FFI loaders
  (`std/sys/darwin_tls_roots.blood`, `std/sys/pal/win/tls_roots.blood`), libc, kernel, and CPU
  hardware. Note that `std.rand.Rng` is SplitMix64 and must never be used for cryptographic
  material.

### 2.4 Explicit Non-Goals and Known Limitations

**Implemented surface:** TLS 1.3 (RFC 8446); cipher suites `TLS_AES_128_GCM_SHA256`,
`TLS_AES_256_GCM_SHA384`, and `TLS_CHACHA20_POLY1305_SHA256` (16,384-byte max plaintext, 16,640-byte
max ciphertext, 16,385-byte max inner plaintext); key exchange `X25519` and `Secp256r1` (P-256); at
most one `HelloRetryRequest`; ALPN; `KeyUpdate` (automatic write rotation at 2^23 records, read-side
request at 2^23, `SeqOverflow` error at 2^24); X.509 v3 path validation (RFC 5280) with SAN DNS/IP
matching; Ed25519, ECDSA P-256/P-384 (RFC 6979 deterministic signing), RSA-PSS
(`rsa_pss_rsae_{sha256,sha384,sha512}` verify and CRT sign for 2048–4096-bit two-prime keys with
seed-derived salt; `rsa_pss_pss_*` client verify only), and RSA PKCS#1 v1.5 (certificate signature
verification only).

**Explicit non-goals (not implemented or out of scope):**

- TLS 1.2 and earlier protocol versions.
- Session resumption (`NewSessionTicket` is parsed and discarded) and 0-RTT early data.
- Client-certificate authentication (mTLS).
- Revocation checking via OCSP, OCSP stapling, or CRLs.
- Post-quantum key exchange or signatures (`X25519MLKEM768`, ML-DSA), `X448`, and `secp384r1` ECDHE
  negotiation (`p384_public_into` and `p384_shared` exist in `pkg/tls`, but `Group` in
  `pkg/tls/types.blood` offers only `X25519` and `Secp256r1`).
- Encrypted private key loading (`ServerIdentity.from_pem` rejects encrypted keys).
- `rsa_pss_pss_*` server signing.
- Common-name (CN) host matching (only SAN DNS/IP entries establish host identity).
- Linux kTLS (`std/os/ktls.blood`, 448 raw / 312 code LOC; zero non-test callers, unused by
  `pkg/tls`).
- `std/hash.blood` (BLAKE3 and Xxh64), `std/bigint.blood`, and unused `std/crypto/` modules
  (`argon2.blood`, `blake2b.blood`, `blake2s.blood`, `md5.blood`, `redacted.blood`, `sha1.blood`,
  `sha3.blood`, `siphash.blood`).
- Unoptimized `--dev` binaries, unoptimized LLVM `--opt 0` builds, and the BIR VM.

**Known limitations on `dev`:**

- **RSA-CRT blinding:** `pkg/tls/rsa_sign.blood` applies full mod-`n` base blinding
  (`m_blind = m * r^e mod n` before any mod-`p` / mod-`q` reduction, Montgomery entry, or Garner
  recombination, unblinded afterward by `r_inv`) and independent 64-bit per-half exponent blinding
  (`d + b * (prime - 1)`) derived via HKDF from the signing seed, key, and encoded message. A
  failed post-sign verification check wipes the candidate signature and fails closed with
  `BadSignature` (aborting a server handshake with `internal_error` before sending `ServerHello`).
- **AES-GCM and constant-time CI coverage boundaries:** dynamic constant-time execution is Linux
  `x86-64` only; `arm64` receives the static `udiv`/`sdiv` disassembly gate via
  `ctgrind --arm64-div`. Exact automated coverage is:
  - **BINSEC/Rel (`tools/binsec`):** runs **only** with `BLOOD_CPU=x86-64` and `BLOOD_LTO=off` in
    both `.github/workflows/crypto-binsec.yml` (push/PR) and
    `.github/workflows/compiler-release.yml` (6-way sharded release gate); `BLOOD_LTO=thin` and
    `full` are available only via manual `workflow_dispatch`. Latches `__blood_cpuid_*` to `1`
    (software path only, skipping AES-NI, PCLMULQDQ, and SHA-NI). Covers AES-128/256-GCM key init,
    hoist, and `seal`, `HalfConn` seal/rekey, `KeySchedule`, and erasure checks for `tls.AeadKey`
    (ChaCha20), `tls.Sha2`, `tls.Hmac`, and `std.crypto` hash/HMAC/SipKey/BLAKE3 state, but omits
    `aes128_gcm_open`, `aes256_gcm_open`, `chacha20_poly1305_open`, `rsa_sign`, and ECDSA `sign`.
    `p256_*`/`p384_*` targets restrict scalars to odd values below `2^255`/`2^383` against
    generator `G`.
  - **Valgrind `ctgrind` (`tools/ctgrind`):** runs `BLOOD_CPU=x86-64-v3` with `BLOOD_LTO=off` on
    push/PR in `.github/workflows/crypto-ctgrind.yml` (`generic`, `thin`, and `full` are manual
    `workflow_dispatch` only), and runs the 2×3 matrix `cpu: [x86-64-v3, generic]` ×
    `lto: [off, thin, full]` in `.github/workflows/compiler-release.yml` (so `generic`, `thin`,
    and `full` are release-only, not run on push/PR). In the 33 fail-closed suites (including `aead`, `tls_aead`, and
    `tls_record`), only key setup and `*_seal` run with poisoned secrets; `aes_gcm_open`,
    `chacha20_poly1305_open`, and `HalfConn.open` run with unpoisoned keys for functional
    round-trip and tampered-tag checks only. Poisoned-secret `HalfConn.open` runs only inside the
    tracked capped `tls-record-open` suite (`--include-known-leaks`), covering all three TLS 1.3
    suites (`Aes128GcmSha256`, `Aes256GcmSha384`, and `ChaCha20Poly1305Sha256`). Both workflows
    also pass `--arm64-div` to verify emitted `aarch64-unknown-linux-gnu` object files contain zero
    integer `udiv`/`sdiv` instructions, and `rsa_sign.blood` baseline sites are resolved
    dynamically from `// ctgrind:allow(...)` comment anchors (`tools/ctgrind/src/anchors.blood`).
    Unlike BINSEC, `ctgrind` does not latch `__blood_cpuid_*`: it executes whichever
    AES-NI/PCLMULQDQ path Valgrind exposes on the runner CPU (including `gcm_open_hw` when
    supported) rather than forcing both software and hardware paths separately. See Section 4.4
    regarding raw-log inspection of the 4 capped suites.
- **Protocol conformance and fuzzing:** C2SP `x509-limbo` (`tools/tls-limbo`,
  `.github/workflows/crypto-limbo.yml`, `.github/workflows/compiler-release.yml`, pinned
  `5a527272010712a5f27ba70eaacb3cc3e72f30cd`: 9,810 total, 9,762 run, 9,740 passing, 22
  `xfail.tsv`, 9 `skips.tsv` rules covering 48 non-goal cases), BoringSSL BoGo (`tools/tls-bogo`, standalone shim pinned at
  `f825229291043d674fffa6bad2086ebdc2a0b936`, 200 `DisabledTests`, 20 `XFailTests`; not wired into
  CI), and the `arm64` `udiv`/`sdiv` disassembly gate (`ctgrind --arm64-div`) are in `dev`.
  There are also 5 coverage-guided libFuzzer + ASan harnesses for `pkg/tls` (`fuzz_der`,
  `fuzz_x509`, `fuzz_pem`, `fuzz_handshake`, and `fuzz_record_open`); they are run by hand, not in
  CI, and aren't in the public repository yet. TLS-Anvil / tlsfuzzer, `dudect`, and dynamic `arm64`
  constant-time execution are not yet in the repository. `pkg/tls/server_fuzz_tests.blood` is a
  deterministic PRNG test, not a coverage-guided fuzzer.
- **Release-workflow gating:** `.github/workflows/crypto-wycheproof.yml` and
  `.github/workflows/crypto-limbo.yml` each run on path-filtered pushes to `dev`, path-filtered
  PRs, and `workflow_dispatch`; in `.github/workflows/compiler-release.yml`, `crypto-wycheproof`
  and `crypto-limbo` are required jobs for both `release` and `publish` alongside
  `crypto-binsec` and `crypto-ctgrind`.

---

## 3. File-by-File Reading Map

Recommended review order: (1) `pkg/tls` primitives and wrappers (`types`, `bytes`, `ct`, `sha2`,
`hkdf`, `aes_gcm`, `aead`), (2) `std/crypto/` and `compiler/llvm/` kernels, (3) asymmetric/bignum
math (`mont`, `p256`, `ecdsa`, `rsa`), (4) DER and X.509 (`der`, `x509`, `x509/name`,
`x509/verify`, `trust`), (5) record layer and client handshake (`record`, `handshake`,
`handshake/wire`, `handshake/client`), (6) `pkg/tls/io/`, and (7) server and issuance files if in
scope (`server_config`, `sign`, `rsa_sign`, `x509/write`, `handshake/server_wire`,
`handshake/server`).

### 3.1 `pkg/tls/` (26 Non-Test Files)

Also present: `pkg/tls/package.blood`, `pkg/tls/README.md`, and 30 `pkg/tls/*_tests.blood` files.

| File | Subset | Raw LOC | Code LOC | Role |
| --- | --- | ---: | ---: | --- |
| `pkg/tls/types.blood` | Client + server | 1,096 | 739 | Code points, `Group`, failure types, config structs, `TlsHandshake`, `tls.Session` |
| `pkg/tls/bytes.blood` | Client + server | 66 | 46 | Big-endian reads/writes, array-to-slice helpers |
| `pkg/tls/ct.blood` | Client + server | 32 | 12 | Linear `WipeGuard` (`new`, `priv disarm`; `tls.internal.disarm_wipe_guard` wrapper), `zeroize_bytes`, `zeroize_buffer` |
| `pkg/tls/sha2.blood` | Client + server | 247 | 178 | Inline `Sha2` and `Hmac` wrapping `std.crypto` behind `WipeGuard` |
| `pkg/tls/hkdf.blood` | Client + server | 95 | 59 | HKDF adapters, `HKDF-Expand-Label`, `Derive-Secret` |
| `pkg/tls/aes_gcm.blood` | Client + server | 31 | 19 | `tls.aes_gcm_seal` / `tls.aes_gcm_open` wrappers enforcing `GCM_MAX_LEN` |
| `pkg/tls/aead.blood` | Client + server | 224 | 162 | Inline `AeadKey` (`AesGcmKey` + ChaCha20-Poly1305) behind `WipeGuard` |
| `pkg/tls/mont.blood` | Client + server | 366 | 271 | Shared constant-time 64-bit-limb CIOS Montgomery and bignum helpers |
| `pkg/tls/p256.blood` | Client + server | 860 | 714 | Constant-time 4-limb (radix-2^64) Montgomery arithmetic and scalar mul for P-256 |
| `pkg/tls/ecdsa.blood` | Client + server | 1,239 | 971 | ECDSA verification (P-256, P-384) and P-256/P-384 ECDHE helpers |
| `pkg/tls/rsa.blood` | Client + server | 380 | 285 | RSA-PSS and RSA PKCS#1 v1.5 verification |
| `pkg/tls/der.blood` | Client + server | 337 | 226 | Strict DER reader |
| `pkg/tls/x509.blood` | Client + server | 802 | 595 | X.509 certificate and extension parsing |
| `pkg/tls/x509/name.blood` | Client + server | 703 | 555 | Distinguished names, SAN DNS/IP matching, name constraints |
| `pkg/tls/x509/verify.blood` | Client + server | 772 | 551 | RFC 5280 path validation, backtracking, validity, usage, EKU |
| `pkg/tls/trust.blood` | Client + server | 315 | 219 | Trust anchors, PEM parsing, `TrustStore.system()` (`needs { std.sys.TlsRoots }`) |
| `pkg/tls/record.blood` | Client + server | 394 | 267 | Record framing, `HalfConn`, per-direction keys/IVs/sequence numbers, padding |
| `pkg/tls/handshake.blood` | Client + server | 804 | 554 | Shared handshake parsing, key schedule, traffic labels, `Finished` |
| `pkg/tls/handshake/wire.blood` | Client + server | 782 | 626 | Handshake wire encoding/decoding for client and server flights |
| `pkg/tls/handshake/client.blood` | Client + server | 781 | 473 | Client state machine, server-flight handling, `tls.Session` methods |
| `pkg/tls/sign.blood` | Server / issuance | 260 | 219 | RFC 6979 deterministic ECDSA P-256 and P-384 signing, canonical DER encoding |
| `pkg/tls/rsa_sign.blood` | Server / issuance | 1,058 | 886 | RSA-PSS CRT signing (2048–4096-bit), CRT validation, cached Montgomery params, fault check |
| `pkg/tls/server_config.blood` | Server / issuance | 455 | 407 | Strict PEM/DER identity loading, chain/key checks, SNI and ALPN selection, `ServerKey` |
| `pkg/tls/x509/write.blood` | Server / issuance | 401 | 338 | P-256 CA/leaf issuance, SKI/AKI, PKCS#8 and PEM encoding |
| `pkg/tls/handshake/server_wire.blood` | Server / issuance | 593 | 518 | `ClientHello` decoding and server-flight wire encoding |
| `pkg/tls/handshake/server.blood` | Server / issuance | 559 | 487 | Server TLS 1.3 state machine |

### 3.2 `pkg/tls/io/` (2 Non-Test Files)

Also present: `pkg/tls/io/package.blood`, `pkg/tls/io/README.md`, `pkg/tls/io/stream_tests.blood`,
and `pkg/tls/io/l1_tlsio_fast_tests.blood`.

| File | Raw LOC | Code LOC | Role |
| --- | ---: | ---: | --- |
| `pkg/tls/io/stream.blood` | 488 | 334 | Non-blocking TLS handshakes and record streams over an owned socket |
| `pkg/tls/io/wire.blood` | 165 | 109 | Buffered non-blocking socket I/O shared by handshakes and established streams |

### 3.3 TLS-Used `std/crypto/` (12 Non-Test Files)

Excluded `std/crypto/` files not called by `pkg/tls`: `argon2.blood`, `blake2b.blood`,
`blake2s.blood`, `md5.blood`, `redacted.blood`, `sha1.blood`, `sha3.blood`, and `siphash.blood`.

| File | Raw LOC | Code LOC | Role |
| --- | ---: | ---: | --- |
| `std/crypto/aead.blood` | 57 | 30 | Shared AEAD constants, bounds helpers, `AeadError`, `AeadSealError` |
| `std/crypto/aes.blood` | 366 | 312 | Bitsliced FIPS 197 AES-128 and AES-256 core backing `aes_gcm.blood` |
| `std/crypto/aes_gcm.blood` | 1,578 | 1,305 | AES-128-GCM and AES-256-GCM (SP 800-38D); declares `try_crypto_aes_ctr_xor` and `try_crypto_ghash_blocks` |
| `std/crypto/chacha20_poly1305.blood` | 1,731 | 1,416 | RFC 8439 ChaCha20, Poly1305, and `AEAD_CHACHA20_POLY1305` |
| `std/crypto/ct.blood` | 148 | 83 | Constant-time equality, carry/borrow, masks, selects, conditional copy |
| `std/crypto/ed25519.blood` | 1,624 | 1,482 | RFC 8032 Ed25519: constant-time keygen and signing, variable-time verification of public inputs |
| `std/crypto/hkdf.blood` | 317 | 255 | RFC 5869 HKDF over SHA-256, SHA-384, and SHA-512 |
| `std/crypto/hmac.blood` | 771 | 612 | RFC 2104 HMAC (SHA-1/256/384/512; `pkg/tls` uses SHA-256/384/512 only) |
| `std/crypto/secret.blood` | 309 | 194 | `Wipe`, `SecretBytes`, `SecretStruct`, `Secret<T>`; declares `atomic_addr` and `buf_grow_u8` |
| `std/crypto/sha256.blood` | 199 | 141 | Streaming and one-shot SHA-256; declares `crypto_sha256_blocks` |
| `std/crypto/sha512.blood` | 712 | 562 | Streaming and one-shot SHA-384/512; declares `try_crypto_sha512_blocks` |
| `std/crypto/x25519.blood` | 178 | 131 | RFC 7748 X25519 Montgomery ladder over GF(2^255 - 19) in five radix-2^51 limbs |

### 3.4 Supporting TCB and Optional Adapter Files

Include these files when the engagement covers OS randomness, platform trust stores, compiler IR
kernels, or HTTP integration:

| File | Role |
| --- | --- |
| `std/rand.blood` | `std.sys.Random` (`extern service std.os.RandomSys`: `getentropy` / `BCryptGenRandom`) and SplitMix64 `Rng` |
| `std/sys/tls_roots.blood` | Platform-independent `std.sys.TlsRoots` service definition |
| `std/sys/darwin_tls_roots.blood` | macOS system root loader (`extern service DarwinTlsSys`, `rt_slice_ptr`) |
| `std/sys/pal/win/tls_roots.blood` | Windows system root loader (`crypt32.dll`, `extern service`, `rt_slice_ptr`) |
| `compiler/llvm/crypto/aes_gcm.blood` | Raw LLVM IR emitters for AES-NI and PCLMULQDQ / ARMv8 AES and PMULL64 |
| `compiler/llvm/crypto/sha256_avx2.blood` | 8-block AVX2 SHA-256 LLVM IR emitter (with 4-block tail) for x86-64 without SHA-NI |
| `compiler/llvm/crypto/sha512.blood` | ARMv8.2 SHA-512 LLVM IR emitter (`+sha3`) |
| `compiler/llvm/crypto/sha256.blood` | Contains `emit_crypto_sha256_blocks` and `clmul_u64` IR emitters |
| `compiler/llvm/crypto/probes.blood` | Shared CPUID/AArch64 CPU-feature probe IR builders and feature-token predicates |
| `pkg/http/tls/native_tls.blood` | Optional `http.Tls` adapter root (with `pkg/http/tls/native_tls/provider.blood`, `pkg/http/tls/native_tls/slots.blood`, `pkg/http/tls/native_tls/transport.blood`) |

---

## 4. Running Existing Verification and Dumping IR/Assembly

**Prerequisites:** A `blood` compiler binary (pinned release seed metadata lives in
`.github/release/seed.json`; Linux/macOS provisioning helper is `.github/release/seed.sh`),
Clang 16+, `ld.lld` on Linux, `git`, and `llvm-objdump` or `objdump`. Before you start, run
`export BLOOD_CC=/path/to/clang` with the Clang you want to audit with. Without it, Blood and
`tools/tls-audit-dump.sh` can each pick a different one.

### 4.1 Unit, KAT, and Recorded-Handshake Tests

From the repository root (`blood check`, `blood lint`, and `blood test` sync the local store automatically):

```sh
blood check pkg/tls/
blood lint pkg/tls/
BLOOD_RT_SCRUB=1 BLOOD_RT_NOCACHE=1 blood test pkg/tls/
blood test pkg/tls/io/
blood test std/crypto/
blood test -k 'RFC 8448' pkg/tls/record_tests.blood
```

`BLOOD_RT_SCRUB=1` fills freed blocks and arenas with `0xDD`. `BLOOD_RT_NOCACHE=1` bypasses the
internal free-list cache so allocations go directly to `malloc`/`free`.

### 4.2 C2SP Wycheproof (`tools/wycheproof`)

Matches `.github/workflows/crypto-wycheproof.yml` and `tools/wycheproof/README.md`. Covers 52
SHA-256-pinned `testvectors_v1` files (15,469 total tests, 14,963 executed, 506 explicitly skipped)
at C2SP/wycheproof commit `cb2308fa39a7451e03405ef4796d62dc9924d82d` (including DER SPKI ECDH and
`RSASSA-PSS-params` suites plus `publicKeyDer` cross-checks via `tls.Cert.parse` across all 35
asymmetric files), plus the built-in `blake3_test_vectors.json` suite (105 checks across 35 input
lengths `0..=102400` B at commit `ae3e8e6b3a5ae3190ca5d62820789b17886a0038`; 15,068 executed total
across 53 suites).

```sh
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM
mkdir -p "$tmp/pkg" "$tmp/tools"
cp -R -P std "$tmp/std"
cp -R -P pkg/verify "$tmp/pkg/verify"
cp -R -P pkg/tls "$tmp/pkg/tls"
cp -R -P tools/wycheproof "$tmp/tools/wycheproof"
printf 'Workspace { members: ["std", "pkg/verify", "pkg/tls", "tools/wycheproof"] }\n' > "$tmp/workspace.blood"

(
  cd "$tmp"
  export BLOOD_STD_STORE=0
  export BLOOD_OBJ_CACHE=0
  blood load --db .db .
  blood check --db .db --all-errors tools/wycheproof/
  blood lint --db .db tools/wycheproof/
  BLOOD_RT_SCRUB=1 blood test --db .db tools/wycheproof/
  blood build --db .db wycheproof.main -o wycheproof
)

git init -q "$tmp/wycheproof-vectors"
git -C "$tmp/wycheproof-vectors" remote add origin https://github.com/C2SP/wycheproof.git
git -C "$tmp/wycheproof-vectors" fetch --depth 1 --no-tags origin cb2308fa39a7451e03405ef4796d62dc9924d82d
git -C "$tmp/wycheproof-vectors" checkout -q --detach cb2308fa39a7451e03405ef4796d62dc9924d82d
"$tmp/wycheproof" --vectors-dir "$tmp/wycheproof-vectors/testvectors_v1"
```

### 4.3 BINSEC/Rel (`tools/binsec`, Linux x86-64)

Matches `.github/workflows/crypto-binsec.yml` and `tools/binsec/README.md`.
`tools/binsec/targets.tsv` is the catalog of `secure` targets (covering `std.crypto` and `pkg/tls`,
including secret-erasure checks) and `insecure` negative controls (unwiped erasure controls plus
branch/memory/bit self-tests). Both PR/push CI and `.github/workflows/compiler-release.yml` (which
shards targets 6 ways across `crypto-binsec-shard`) run only `BLOOD_CPU=x86-64` with
`BLOOD_LTO=off` (`thin` and `full` are manual `workflow_dispatch` options only).

Copy `"$tmp/out"` before the shell exits if you want to retain the logs and `summary.md`:

```sh
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM
mkdir -p "$tmp/bin" "$tmp/out"
(
  cd tools/binsec
  BLOOD_LTO=off blood --db "$tmp/db" test
  BLOOD_LTO=off blood --db "$tmp/db" build blood_binsec.main -o "$tmp/bin/blood-binsec"
)
"$tmp/bin/blood-binsec" check-spec
BLOOD_CPU=x86-64 BLOOD_LTO=off "$tmp/bin/blood-binsec" build \
  --blood "$(command -v blood)" --bin "$tmp/bin/harness"

docker run --rm --network none --user "$(id -u):$(id -g)" --group-add 1001 \
  -e BLOOD_CPU=x86-64 -e BLOOD_LTO=off \
  -v "$PWD:/src:ro" -v "$tmp/bin:/bin-in:ro" -v "$tmp/out:/out:rw" \
  -w /src --entrypoint /bin-in/blood-binsec \
  binsec/binsec@sha256:09b9e4387d108777ded752dbb6ba3887dff2126656563c03db8c464e55bcd819 \
  run --bin /bin-in/harness --out /out --summary-md /out/summary.md all
cat "$tmp/out/summary.md"
```

### 4.4 Valgrind `ctgrind` (`tools/ctgrind`, Linux x86-64)

Matches `.github/workflows/crypto-ctgrind.yml` and `tools/ctgrind/README.md`. Requires `valgrind`
(with `/usr/include/valgrind/memcheck.h`), `clang`, `ld.lld`, and `objdump`. PR/push CI runs
`x86-64-v3` with `lto=off` (`generic`, `thin`, and `full` are manual `workflow_dispatch` options
only); `.github/workflows/compiler-release.yml` runs the 2×3 matrix `cpu: [x86-64-v3, generic]` ×
`lto: [off, thin, full]`.

The driver runs 33 fail-closed suites (in which `aes_gcm_open`, `chacha20_poly1305_open`, and
`HalfConn.open` run with unpoisoned keys for functional checks only, while key setup and `*_seal`
run with poisoned secrets), 2 negative controls, a zero-tolerance `objdump -d` integer `div`/`idiv`
gate on `x86-64` (plus `udiv`/`sdiv` on `aarch64-unknown-linux-gnu` with `--arm64-div`) across
`std.crypto`, `std.Redacted`, `tls`, and `ctgrind_harness`, and (with `--include-known-leaks`) 4
tracked capped suites. Because `ctgrind` does not latch
`__blood_cpuid_*`, it executes whichever AES-NI/PCLMULQDQ path Valgrind exposes on the runner CPU
rather than forcing both software and hardware paths independently.

| Suite | Cap (errors / contexts) | Primary documented causes |
| --- | --- | --- |
| `tls-ec-mul` | 3 / 3 | `ec_scalar_accepted` (`requires valid` for `1 <= d < n`) inlined into `ec_p256_mul`, `ec_p256_mul_gen`, `ec_p384_mul` |
| `tls-ecdsa-sign` | 16 / 16 | Scalar/nonce range checks, RFC 6979 `r == 0 \|\| s == 0` retry, `sign_der_integer` on public `(r, s)` |
| `tls-rsa-pss` | 56 / 46 | Load-time `rsa_private_validate` and `mont_n0inv` `requires`; sign-time cached Montgomery inverse and Bellcore CRT fault check |
| `tls-record-open` | 1590 / 81 | Poisoned `HalfConn.open` for all three suites (`Aes128GcmSha256`, `Aes256GcmSha384`, `ChaCha20Poly1305Sha256`, plus a 1,420 B stitched ChaCha20-Poly1305 record): single-bit AEAD tag checks, post-auth padding-index decode/truncation, `copy_open_output` reads |

Inspect the raw Valgrind logs directly for all 4 capped suites: even alongside per-rule context and
symbol/file baseline checks, error-count caps can mask a newly introduced leak if an unrelated
finding drops. Copy `"$tmp/logs"` before the shell exits to retain those logs:

```sh
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM
(
  cd tools/ctgrind
  BLOOD_LTO=off BLOOD_OBJ_CACHE=0 blood --db "$tmp/db" build ctgrind.main -o "$tmp/ctgrind"
)
"$tmp/ctgrind" --root . --out "$tmp/logs" --cpu x86-64-v3 --lto off --include-known-leaks --arm64-div
cat "$tmp/logs/summary.md"
```

### 4.5 Dumping Reproducible LLVM IR and Assembly (`tools/tls-audit-dump.sh`)

`tools/tls-audit-dump.sh` stages `package.blood`, `std/`, `pkg/verify/`, `pkg/tls/`, and a
pure-Blood verification harness into a temporary workspace with `BLOOD_STD_STORE=0`,
`BLOOD_OBJ_CACHE=0`, and a fresh `--db` store (leaving the repository untouched). The default
`binsec` harness (`tools/binsec/harness`, entry `binsec_harness.main`) has zero C sources and
anchors the `@export("ct_*")` entry points over `std.crypto` and `pkg/tls` so they remain visible
for IR and disassembly inspection. Pass
`--harness wycheproof` (`tools/wycheproof`, entry `wycheproof.main`) to dump the broader Wycheproof
verifier covering RSA, ECDSA, and X.509-adjacent parsing.

```sh
# Default: release IR + binary + disassembly for binsec_harness
./tools/tls-audit-dump.sh audit-dump/binsec-default

# Specific CPU profile and full LTO (Linux x86-64 example)
./tools/tls-audit-dump.sh --cpu x86-64 --lto full audit-dump/binsec-x64-lto

# Wycheproof verifier harness
./tools/tls-audit-dump.sh --harness wycheproof audit-dump/wycheproof

# Cross-target LLVM IR only (no cross-linker required)
./tools/tls-audit-dump.sh --ir-only --target aarch64-unknown-linux-gnu audit-dump/ir-arm64

# Print resolved flags and exact commands without executing builds
./tools/tls-audit-dump.sh --dry-run audit-dump/preview
```

Generated output layout:

```text
<out-dir>/
├── .tls-audit-dump-marker  ownership marker (`blood-tls-audit-dump-v1`; excluded from SHA256SUMS.txt)
├── metadata.txt            git HEAD, cleanliness, blood/cc/objdump versions, target triple, flags
├── ir/
│   ├── 0000-*.ll           sorted textual LLVM IR shards
│   ├── MANIFEST.txt        entry, target, cc metadata, cflags, shard lengths and digests
│   └── bootstrap.sh        standalone script to compile the exported IR shards
├── bin/<harness>           release binary built with --release --symbols (and --export-rt for binsec)
├── asm/
│   ├── <harness>.s         output of `llvm-objdump -d` (or `objdump -d`)
│   └── <harness>.nm.txt    output of `nm -n` (when `nm` is installed)
└── SHA256SUMS.txt          sorted SHA-256 digests of all generated dump outputs
```

The script writes `.tls-audit-dump-marker` (containing `blood-tls-audit-dump-v1`, excluded from
`SHA256SUMS.txt`) when creating or populating `<out-dir>`. Passing `--force` refuses any non-empty
directory that lacks a valid regular `.tls-audit-dump-marker`, and the script rejects symlink
`<out-dir>` paths (including dangling symlinks), `/`, the repository root, and `$HOME`. Disassembly
(`objdump -d` and `nm -n`) executes from inside `<out-dir>` on relative `bin/<harness>` so `asm/`
files and `SHA256SUMS.txt` do not embed the output directory path. Note that `blood build --emit-ir`
writes `cc-path` into `ir/MANIFEST.txt` using the compiler's path on disk, whereas `metadata.txt`
omits wall-clock timestamps and absolute local paths so it remains reproducible across runs. Because
`compiler/drive/cli_parse.blood` forbids combining `--lto` or `--opt` with `--emit-ir`, those flags
are applied only to the linked binary build.

Quick inspection queries after running the dump:

```sh
# Confirm black_box inline-asm barriers and volatile memset calls in IR
grep -rnE 'asm sideeffect|llvm\.memset\.p0\.i64.*i1 true' audit-dump/binsec-default/ir/

# Check for integer division instructions in disassembly
grep -En '(^|[[:space:]])i?div[bwlq]?([[:space:]]|$)' audit-dump/binsec-default/asm/binsec_harness.s
grep -En '(^|[[:space:]])[us]div([[:space:]]|$)' audit-dump/binsec-default/asm/binsec_harness.s

# Locate exported constant-time entry points
grep -E ' T _?ct_' audit-dump/binsec-default/asm/binsec_harness.nm.txt
```

---

## 5. Reproducible Build and Commit-Freeze Checklist

Run these steps once the audit target commit is selected and record the outputs in the kickoff
packet.

1. **Pin and verify a clean commit:**

```sh
set -eu
git fetch origin dev
git checkout --detach <AUDIT_COMMIT_SHA>
git rev-parse HEAD
git status --porcelain
```

2. **Record compiler, toolchain, and seed versions:**

```sh
set -eu
cat .github/release/seed.json
blood --version
export BLOOD_CC="${BLOOD_CC:?set it to the Clang to audit with}"
"$BLOOD_CC" --version
"$BLOOD_CC" -dumpmachine
uname -srm
```

3. **Confirm `pkg/tls` isolation and manifest:**

```sh
set -eu
cat pkg/tls/package.blood
git grep -n -E '\b(unsafe|extern)\b' -- pkg/tls/ | grep -v '_tests\.blood:' || true
```

4. **Re-confirm file counts for the frozen commit:**

```sh
set -eu
git ls-tree -r --name-only HEAD -- pkg/tls | grep '\.blood$' | grep -v '^pkg/tls/io/' | grep -v '_tests\.blood$' | grep -v 'package\.blood$' | wc -l
git ls-tree -r --name-only HEAD -- pkg/tls/io | grep '\.blood$' | grep -v '_tests\.blood$' | grep -v 'package\.blood$' | wc -l
```

5. **Run checks, lint, and unit tests:**

```sh
set -eu
blood check pkg/tls/ pkg/tls/io/ std/crypto/
blood lint pkg/tls/ pkg/tls/io/ std/crypto/
BLOOD_RT_SCRUB=1 BLOOD_RT_NOCACHE=1 blood test pkg/tls/ pkg/tls/io/ std/crypto/
```

6. **Run cryptographic verification suites (Sections 4.2–4.4):**
   - Wycheproof (`tools/wycheproof`, pinned at `cb2308fa39a7451e03405ef4796d62dc9924d82d`).
   - x509-limbo (`tools/tls-limbo`, pinned at `5a527272010712a5f27ba70eaacb3cc3e72f30cd`).
   - BINSEC/Rel (`tools/binsec`, Linux `x86-64`, `BLOOD_CPU=x86-64`, `BLOOD_LTO=off`).
   - Valgrind `ctgrind` (`tools/ctgrind`, Linux `x86-64`, `x86-64-v3` and `generic`, `lto=off`, `lto=thin`,
     and `lto=full`).

7. **Generate IR and assembly dump bundles (Section 4.5) and verify their manifests:**

   Use a fresh per-run directory so an aborted build cannot leave partial outputs behind (replace
   `audit-freeze` with your desired archive destination before exit):

```sh
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM
./tools/tls-audit-dump.sh --cpu x86-64 --lto off "$tmp/binsec-x64-lto-off"
./tools/tls-audit-dump.sh --cpu x86-64-v3 --lto full "$tmp/binsec-x64v3-lto-full"
./tools/tls-audit-dump.sh --harness wycheproof "$tmp/wycheproof"
for bundle in binsec-x64-lto-off binsec-x64v3-lto-full wycheproof; do
  (cd "$tmp/$bundle" && { sha256sum -c SHA256SUMS.txt || shasum -a 256 -c SHA256SUMS.txt; })
done
test ! -e ./audit-freeze && cp -R -P "$tmp" ./audit-freeze
```
