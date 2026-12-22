# Pipeline Module

## Purpose

Image processing pipeline: JPEG decode → DDS generation, memory budget management, compression, caching.

## Ownership

- `decode.rs` — JPEG/image decoding (image crate)
- `dds.rs` — DDS header generation, BC3 compression, file assembly
- `cache.rs` — Tile image LRU cache (memory + disk)
- `budget.rs` — Memory budget enforcement for tile cache
- `compress.rs` — Image compression utilities
- `image.rs` — Shared image types and conversions

## Local Contracts

- All DDS output is 4096×4096 BC3 format
- DDS size contract is `dds_file_size_4096_bc3()` in `dds.rs` (4096×4096 BC3
  + mipmap chain); consumers must match it
- Cache entries keyed by `(row, col, maptype, zoom)` — `DdsCache::tile_key` is
  the single source of that shape (canonical since bead-ntj). Legacy
  `{col}_{row}_{map}_z{zoom}` keys are read-compat only (FallbackSystem,
  `healer::parse_tile_key`); never write them
- Budget limits: `dds_memory_cache_mb`, `chunk_memory_cache_mb`
- `DdsCacheMetadata` v3 JSON sidecar (.ddm); additive fields need `#[serde(default)]`
  so pre-existing sidecars still load (`attempts` is one)

## Work Guidance

- Keep `tests.rs` for integration-style pipeline tests
- Unit tests live in each module file
- When modifying DDS format, verify against `DdsPathParser` in
  `src/tiles/dds_path.rs` and `validate_dds` in `src/scenery/materialize.rs`

## Verification

- `cargo test --lib pipeline` runs all pipeline unit tests
- DDS output validated by `validate_dds` tests in `scenery/materialize.rs`

## Child DOX Index

None — flat module.
