# frameworks/morf-next — MORF 2 Framework Guide

Native GPU-first UI framework (`morf`, `morf-core`, `morf-geometry`, `morf-theme`, `morf-layout`, `morf-text`, `morf-font`, `morf-gpu`, `morf-hal-*`, `morf-os`, `morf-interact`, `morf-weld`, `morf-native-dialog`, `moose-morf`).

## Public Mirror Boundary
- Exported via Copybara (`morf2`) to `Matari-Audio/MORF` (`branch = "v2"`), alongside `frameworks/morf-kits` (`kits/`) and `frameworks/morf-shade` (`shade/`).
- Never reference private plugin names, proprietary DSP, competitor trademarks, or local workstation paths in source, tests, comments, or commit messages touching `frameworks/morf-next/`, `frameworks/morf-kits/`, or `frameworks/morf-shade/`.

## Key Architecture & Invariants
- **Strict `#![forbid(unsafe_code)]`** in high-level crates (`morf`, `morf-core`, `morf-layout`, `morf-native-dialog`, `morf-kits`). Unsafe FFI stays isolated inside `morf-hal-*` and `morf-os`.
- **Zero per-frame heap allocations** in hot diff/tile-damage/render loops — reuse scratch buffers (`DiffScratch`, `RasterScratch`) and bound lookahead scans.
- **Keyboard passthrough:** Editors consume only keys they handle; unhandled keys propagate to the host window.
- **Design-system split:** Reusable primitives and kit tokens belong in `morf-kit*`; plugin-specific tokens live in `<plugin>-design/src/tokens.rs`.

## Design Language
Applications built on MORF share one look. The framework and kits own it; an application supplies a theme seed, accents and domain displays.

1. **Fixed regions share seams. Objects have space around them.** Use one neutral hairline at a shared boundary between flush, square workspace regions (toolbar bottom, dock side). A recessed plot has no surrounding frame. Rounded panels have internal padding and gutters. Reserve a single subtle perimeter for dense movable modules that otherwise merge. Preserve focus, high contrast and data lines. Menus and settings use the overlay plane, raised options and recessed inputs.
2. **One theme pipeline:** `ThemeSpec -> derive -> Tokens`. Text reaches 4.5:1 on its plane and accents 3:1. Status hues are fixed. Accents are inherited scopes. A plane step alone is below 3:1, so controls also need a label, value or icon.
3. **Containers own spacing:** `section`, `card`, `group` (spacing only), `strip`, `bar`, `inspector`, `rack`, on a 4/8/16/24 proximity rhythm.
4. **Radii nest:** `outer = inner + pad`.
5. **State order is fixed:** hover wash, press wash, selection wash plus weight, focus ring. Disabled and bypassed differ. Icon toggles use paired thin and filled glyphs with a constant hit area (`Button::toggle_icon`). Active ink carries the state without a persistent backplate.
6. **One primary action per region.**
7. **Two kinds of motion:** springs for position and size, short fades for colour and opacity. A direct drag never lags the pointer.
8. **No raw pixels in editors:** intrinsic size, then `Compact`, `Regular` or `Hero`. Resizing reflows.

Rules for framework and kit work:
- These primitives are live at `HEAD`: `morf_theme::{ThemeSpec, derive, ColorTokens, Plane, PlaneRole, AccentScope}`, `morf_kit::{Skin, Rhythm, concentric, container::*, behavior::*}`, `morf_kit_shell::{shell_bar, plugin_shell}`, `morf_kit_data::{SpectrumView, Ballistics, Trigger}`, `morf_kit::{AxisScale, format_seconds, format_samples, format_beats}`, `morf_kit_curve`, and `morf_kit_mod`. Extend them rather than adding a second system beside them.
- Interaction goes through one `Behavior` engine (`morf_kit::behavior`). Every gesture ends in exactly one commit or cancel. Shared editors (`CurveEditor`, `Timeline`, `ModGraphState`, `Rack`), `History`, `PresetLibrary`, and `PluginShellOverlay` are generic: they take data, IDs and closures, never an option named after one application.
- Promote a component to a kit when two applications need it.
- `morf-kit-classic` and `morf-kit-classic-compat` are deleted. Add no imports or dependencies.

## Verification
```sh
matari fast morf-next [--check-only]
cargo test --manifest-path frameworks/morf-next/Cargo.toml -p morf --lib
cargo test --manifest-path frameworks/morf-next/Cargo.toml -p moose-morf --test runtime_fixes
cargo test --manifest-path frameworks/morf-next/Cargo.toml -p morf-native-dialog --features xdg-portal
```
