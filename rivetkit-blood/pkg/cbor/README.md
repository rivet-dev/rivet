# `cbor`

Pure-Blood, zero-`unsafe` RFC 8949 Concise Binary Object Representation (CBOR) encoder, bounded
decoder, Core Deterministic Encoding (RFC 8949 §4.2) encoder/validator, flat-arena tape DOM
(`Doc`), owned `Value` tree, and incremental chunked `StreamDecoder` (`namespace cbor`,
`caps: []`, zero FFI, zero dependencies beyond `std`).

## Architecture & API

Four layers cover streaming, zero-copy DOM, and ergonomic tree workflows without duplicating wire
rules:

- **Pull / Zero-Copy Streaming Decoder (`decoder.blood`):** `Decoder` (`Copy`) iterates raw CBOR
  `Event`s via `next` or a block-expanded callback loop (`for_each`), plus typed readers (`u64`,
  `neg`, `i64`, `bool`, `null`, `f64`, `bytes_slice`, `bytes`, `str_slice`, `text`, `array`,
  `map`, `tag`, `break_code`, `peek_kind`, `skip`, `expect_end`) and single-pass
  `validate(data, options)` with zero heap allocations (verified via `@budget(max_heap_allocs: 0)`).
- **Flat-Arena Tape DOM (`doc.blood`):** `Doc` parses one complete CBOR item into a flat
  16-byte `TapeNode` buffer with zero-copy `(offset, len)` spans for definite byte/text strings,
  lazy `scratch` concatenation only when indefinite-length strings occur, `O(1)` container
  skipping (`subtree_end` / `next_sibling`), reusable capacity (`Doc.parse_into`), typed
  accessors (`as_u64`, `as_neg`, `as_i64`, `as_bool`, `as_f64`, `as_bytes`, `as_str_bytes`,
  `as_str`, `tag_number`, `tag_child`, `array_iter`, `map_iter`, `get_text`, `get_u64`),
  RFC 8742 sequence progress (`consumed_bytes`), and direct `Doc.encode` / `Doc.encode_deterministic`.
- **Incremental Chunked Stream (`stream.blood`):** `StreamDecoder` accepts arbitrarily split
  chunks via `push` / `try_push` (with non-poisoning `BufferTooLarge` backpressure) and `finish()`,
  yielding events via `next` or a register-hoisted block-expanded `drain` callback (`Step.NeedMore`
  / `Step.Eof`) while enforcing container/tag framing, indefinite chunk rules, UTF-8 validity, exact
  `max_bytes`/`max_items` limits, bounded key memory, semantic duplicate-key rejection, and
  deterministic key ordering across 1-byte boundaries.
- **Encoder & Owned Tree (`encoder.blood`, `value.blood`, `float16.blood`):**
  - `Encoder` writes minimal-width headers across all 8 major types, definite and indefinite
    containers/strings, explicit `f16_bits` / `f32` / `f64` or RFC 8949 §4.1/4.2.1
    `float_preferred` (exact binary16/32/64 reduction with canonical NaN `0xf9 0x7e 0x00`),
    standard `Encoder.value`, and deterministic `Encoder.value_deterministic`.
  - `Value` + top-level `decode`, `decode_with`, `decode_deterministic`, `encode`, and
    `encode_deterministic`.
  - Exact integer-bit `f16_to_f64`, `f16_to_f32`, `f64_to_f16_exact`, `f64_to_f32_exact`, and
    `f32_fits_f16` (exhaustively verified across all 65,536 `u16` patterns).

## Bounded Decoding & RFC 8949 Compliance

`Options` governs every decoder entry point:

| Field | Default (`Options.standard()`) | `Options.deterministic()` |
| --- | --- | --- |
| `max_bytes` | `16_777_216` (16 MiB) | `16_777_216` |
| `max_depth` | `64` | `64` |
| `max_items` | `1_048_576` | `1_048_576` |
| `max_string_bytes` | `16_777_216` (16 MiB) | `16_777_216` |
| `allow_indefinite` | `true` | `false` |
| `require_canonical` | `false` | `true` |
| `require_sorted_keys` | `false` | `true` |
| `reject_duplicate_keys` | `false` | `true` |
| `allow_trailing` | `false` (`true` in `Options.sequence()`) | `false` |

- Rejects hostile length/count allocation bombs (`9a ff ff ff ff`, `ba ff ff ff ff`, etc.) in
  `O(1)` before reserving memory.
- Enforces RFC 8949 well-formedness: rejects reserved additional info `28..=30`, indefinite major
  types `0`/`1`/`6`, simple values `0xf8 0x00..0x1f`, unexpected breaks, odd-length indefinite
  maps, invalid/nested chunks inside indefinite byte/text strings, and invalid RFC 3629 UTF-8
  (including multi-byte scalars split across indefinite text chunks).
- Enforces RFC 8949 §4.2.1 deterministic map key sorting (bytewise lexicographic order of
  deterministic key encodings) and duplicate-key rejection.

## Example

```blood
let enc = cbor.Encoder.new()
enc.map(2)
enc.text("id")
enc.u64(42)
enc.text("score")
enc.float_preferred(1.5)
let wire = enc.finish()

let doc = cbor.Doc.parse_deterministic(wire.view_of())?
let score_id = doc.get_text(doc.root(), wire.view_of(), "score")
if score_id is .Some(id) {
    assert doc.as_f64(id) == .Some(1.5)
}
```

## Verification

```sh
blood check pkg/cbor/
blood lint pkg/cbor/
blood test pkg/cbor/
blood test --release pkg/cbor/
```