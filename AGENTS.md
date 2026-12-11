# frameworks/morf-next — MORF 2 Framework Guide

Native GPU-first UI framework (`morf`, `morf-core`, `morf-geometry`, `morf-theme`, `morf-layout`, `morf-text`, `morf-font`, `morf-gpu`, `morf-hal-*`, `morf-os`, `morf-interact`, `morf-widgets`, `morf-weld`, `morf-native-dialog`, `moose-morf`).

## Public Mirror Boundary
- Exported via Copybara (`morf2`) to `Matari-Audio/MORF` (`branch = "v2"`), alongside `frameworks/morf-kits` (`kits/`) and `frameworks/morf-shade` (`shade/`).
- Never reference private plugin names, proprietary DSP, competitor trademarks, or local workstation paths in source, tests, comments, or commit messages touching `frameworks/morf-next/`, `frameworks/morf-kits/`, or `frameworks/morf-shade/`.

## Key Architecture & Invariants
- **Strict `#![forbid(unsafe_code)]`** in high-level crates (`morf`, `morf-core`, `morf-layout`, `morf-widgets`, `morf-native-dialog`, `morf-kits`). Unsafe FFI stays isolated inside `morf-hal-*` and `morf-os`.
- **Zero per-frame heap allocations** in hot diff/tile-damage/render loops — reuse scratch buffers (`DiffScratch`, `RasterScratch`) and bound lookahead scans.
- **Keyboard passthrough:** Editors consume only keys they handle; unhandled keys propagate to the host window.
- **Design-system split:** Reusable primitives and kit tokens belong in `morf-kit*`; plugin-specific tokens live in `<plugin>-design/src/tokens.rs`.

## Verification
```sh
matari fast morf-next [--check-only]
cargo test --manifest-path frameworks/morf-next/Cargo.toml -p morf --lib
cargo test --manifest-path frameworks/morf-next/Cargo.toml -p moose-morf --test runtime_fixes
cargo test --manifest-path frameworks/morf-next/Cargo.toml -p morf-native-dialog --features xdg-portal
```
