# MORF 2 — Framework Guide

Native GPU-first UI framework (`v2` branch of `Matari-Audio/MORF`):
- **Core engine (`/`, `crates/`):** `morf`, `morf-core`, `morf-geometry`, `morf-theme`, `morf-layout`, `morf-text`, `morf-font`, `morf-gpu`, `morf-hal-{core,native,metal,d3d11}`, `morf-os`, `morf-interact`, `morf-native-dialog`, `morf-metaplugin`, `moose-morf`.
- **Component kits (`kits/`):** `morf-kit`, `morf-kit-controls`, `morf-kit-curve`, `morf-kit-data`, `morf-kit-entry`, `morf-kit-mod`, `morf-kit-overlay`, `morf-kit-presets`, `morf-kit-shell`.
- **Build-time shaders (`shade/`):** `morf-shade`, `morf-shade-compiler`.

## Public Boundary
- This repository (`Matari-Audio/MORF`, `v2` branch) is public open source covering the core engine, component kits (`kits/`), and shader compiler (`shade/`).
- Never reference private plugin names, proprietary DSP, competitor trademarks, secrets, or local workstation paths in source, tests, comments, docs, or commit messages.

## Key Architecture & Invariants
- **Strict `#![forbid(unsafe_code)]`** in high-level core crates (`morf`, `morf-geometry`, `morf-theme`, `morf-layout`, `morf-interact`, `morf-text`, `morf-hal-core`, `morf-native-dialog`, `moose-morf`), all kit crates (`kits/`), and all shader crates (`shade/`), with zero non-test `unsafe` in `morf-core`. Unsafe FFI stays isolated inside `morf-hal-*` and `morf-os` (plus targeted low-level internals such as system font lookup and the CPU raster pool).
- **Zero per-frame heap allocations** in hot diff/tile-damage/render loops — reuse scratch buffers (`DiffScratch`, `RasterScratch`) and bound lookahead scans.
- **Keyboard passthrough:** Editors consume only keys they handle (`View::claims_key`); unhandled keys propagate to the host window.
- **Design-system split:** Reusable primitives and kit tokens belong in `morf-kit*`; application-specific tokens live in `<plugin>-design/src/tokens.rs` (keeping raw drawing and colour literals out of editors).

## Design Language
Applications built on MORF share one look: flat tonal planes, no boxes, space as the separator. The framework and kits own it; an application supplies a theme seed, accents, and domain displays.

1. **Fixed regions share seams. Objects have space around them.** Use one neutral hairline at a shared boundary between flush, square workspace regions (toolbar bottom, dock side). A recessed plot has no surrounding frame. Rounded panels have internal padding and gutters. Reserve a single subtle perimeter for dense movable modules that otherwise merge. Preserve focus, high contrast, and data lines. Menus and settings use the overlay plane, raised options, and recessed inputs. Surface planes (`Well` = parent − 1.2, `Page` = 0, `Panel` = 1.25, `Raised` = 2.5, `Overlay` = 3.85; ~`0.04 L` per neighbouring step) resolve top-down at emit; do not pick lighter fills by hand or nest a well in a well.
2. **One theme pipeline:** `ThemeSpec -> derive -> Tokens`. Text reaches 4.5:1 (WCAG AA) on its plane and accent marks reach 3:1; accent stroke and accent text are separate roles. Status hues (`Success`, `Warning`, `Danger`) are fixed and do not rotate with the theme. Accents are inherited scopes. A `0.04 L` plane step alone is below 3:1, so controls also need a label, value, or icon; high-contrast mode restores edges.
3. **Containers own spacing:** Views compose `section`, `card`, `group` (spacing only: no fill, no edge), `strip`, `bar`, `inspector`, `rack`, `header_body`, `field_row`, and `form_pair`; they do not call `.gap()` or `.pad()`. Spacing follows the Spectrum 2 two-track geometric scale on the 8 px grid (`Space::spectrum2()`: `xs = 4`, `s = 6`, `m = 8`, `l = 12`, `xl = 16`, `xxl() = 24`, with Gestalt `Rhythm` `pair / peer / group / section` at `4 / 8 / 16 / 24`). Keep labels snug beside their controls (`field_row` / `form_pair`) — never insert full-width spacer chasms between paired labels and inputs.
4. **Radii nest:** `outer = inner + pad`. The theme sets the outer radius and children derive theirs with `morf_kit::concentric(parent_radius, pad)`. Square edges are reserved for flush workspace seams and sharp precision data fills (slider fills, progress bars, meters, waveform baselines).
5. **State order is fixed:** hover is an ink wash, press a stronger wash, focus a ring. In dense panels and navigation, selection defaults to a calm neutral high-contrast fill (`Segmented::neutral()`, `Choice::neutral()`, `ToggleStyle::neutral()`, and `Tone::Ink` active sidebar tabs); reserve `Tone::Accent` for primary actions and live signals. Disabled and bypassed differ. Icon toggles use paired thin and filled glyphs with a constant hit area (`Button::toggle_icon`). Active ink carries the state without a persistent backplate. State shows in ink and weight before it shows in shape.
6. **One primary action per region.** Every other action is quiet or tonal.
7. **Two kinds of motion:** springs for position and size, short fades without overshoot for colour and opacity. A direct drag never animates behind the pointer.
8. **No raw pixels in editors:** intrinsic size first, then `Compact`, `Regular`, or `Hero`. Resizing reflows; it does not zoom.

Rules for framework and kit work:
- These primitives are live at `HEAD`: `morf_theme::{ThemeSpec, derive, ColorTokens, Plane, PlaneRole, AccentScope}`, `morf_kit::{Skin, Space, Rhythm, concentric, container::*, behavior::*, AxisScale, format_seconds, format_samples, format_beats}`, `morf_kit_shell::{shell_bar, plugin_shell, PluginShellOverlay}`, `morf_kit_data::{SpectrumView, Ballistics, Trigger, studio_fonts}`, `morf_kit_curve`, and `morf_kit_mod`. Extend them rather than adding a second system beside them.
- Unified studio typography (`morf_kit_data::studio_fonts`): use Google Sans Flex (`Body`, `Head`, `Brand`) in sentence case for chrome, Geist Mono for tabular numeric readouts/meters/timestamps, and Geist Pixel Square for compact pixel badges (`register_studio_fonts(ui, &mut tokens)`). The default look is `studio_fonts::spectrum2_dark()`.
- Interaction goes through one `Behavior` engine (`morf_kit::behavior`). Every gesture ends in exactly one commit or cancel, and Escape restores the exact prior state. Shared editors (`CurveSurface`, `morf_kit_mod`), `History`, `PresetLibrary`, and `PluginShellOverlay` are generic: they take data, IDs, and closures, never an option named after one application.
- Promote a component to a kit when two applications need it.
- `Family`, `Chrome`, `SurfaceStyle`, and the per-widget `*Style` families are legacy — add no new uses.
- `morf-kit-classic`, `morf-kit-classic-compat`, `morf-kit-rack`, and `morf-kit-timeline` are deleted. Add no imports or dependencies.

## Verification
```sh
cargo test --workspace
cargo test -p morf --lib
cargo test -p moose-morf --test runtime_fixes
cargo test -p morf-native-dialog --features xdg-portal
```

GPU oracle suites (requires a Vulkan 1.3 adapter) and sibling workspaces:
```sh
MORF_REQUIRE_GPU=1 cargo test --workspace --features moose-morf/vulkan-ffi,morf-hal-native/vulkan-ffi,morf-hal-native/scene3d
cargo test --manifest-path kits/Cargo.toml --workspace --features morf-kit-shell/moose
cargo test --manifest-path shade/Cargo.toml --workspace
```
