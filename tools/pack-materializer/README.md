# pack-materializer (PROTOTYPE, bead-ayx)

Phase 2 of `docs/adr/plugin-real-files-backend.md`: materialize real DDS
tiles into installed AutoOrtho scenery packs so X-Plane reads real files —
no FUSE/Dokan mount. Proves the delivery layer swap; graduates into the
phase-4 streamer daemon.

## Usage (live proof, bead-ayx req 2)

```sh
cargo run -p pack-materializer --bin materialize -- \
  --lat -33.86 --lon 151.21 --zoom 16 --provider arcgis --pack ~/tmp/ao_pack
```

Verified 2026-12-13 (this Mac, real network):

```
tile: lat -33.86 lon 151.21 zoom 16 -> row 39325 col 60294
materialized: /Users/frode/tmp/ao_pack/textures/39325_60294_BI16.dds (22369776 bytes, 149.4s)
dds valid: 4096x4096 fourCC=DXT5 linear_size=16777216
```

Production pipeline unchanged: `TileResolution` (memory cache → fallback →
`TileGenerator`/`TileFetcher` → arcgis) produced the bytes; `materialize_tile`
wrote them atomically at the real pack path. 149 s for one uncached tile is
arcgis soft-throttling + 256-chunk assembly at ZL16 — known behavior, not a
materializer defect (bead-br5 measured ~4 s/tile warm on ao-pc).

## Path contract — validated against real packs (bead-ayx req 1)

Surveyed ao-pc (`D:\Steam\steamapps\common\X-Plane 12\Custom Scenery`,
2026-12-13, user asleep, X-Plane not running):

- Python-AutoOrtho packs (`D:\AutoOrtho\z_autoortho\scenery\z_ao_*`, per
  region: `z_ao_na`, `z_ao_eur`, …) each have `textures/` + `terrain/` +
  `Earth nav data/<±lat±lon>/`.
- The `.ter` files reference **exactly our contract**:
  `100000_42224_BI18.ter` → `BASE_TEX_NOWRAP ../textures/100000_42224_BI18.dds`
  i.e. `<pack>/textures/<row>_<col>_BI<zoom:02>.dds` — byte-identical to
  `dds_file_name` + `materialize_path` output. No code change needed.
- The `textures/<row>_<col>_ZL<zoom>.png` files present in real packs are
  python-AutoOrtho's streaming *source* images; X-Plane reads the DDS the
  `.ter` points at.
- Third-party packs (Aerosoft `Orthophoto/LPFR_ORTO_01.dds` + `.pol`) use a
  different, unrelated layout — out of scope; our backend serves AutoOrtho
  packs we install ourselves.
- No `yAutoOrtho_*` packs installed on ao-pc yet: the phase-2 cold-start
  flight needs one installed pack (scenery download step) before the live
  X-Plane verification.

## Status

- Slice 1: tile→real-path mapping, roundtrip-locked to `src/fuse`
  `DdsPathParser` (survives phase-5 fuse deletion).
- Slice 2: atomic write (tmp + rename in the target dir).
- Slice 3: `materialize_tile` over the `TileSource` trait
  (`TileResolution` prod impl + counting fake).
- Live proof: `src/bin/materialize.rs` + `validate_dds` header check.
- Next: cold-start flight on ao-pc (needs installed pack + X-Plane session).
