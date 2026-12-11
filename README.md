# MORF 2 (`v2.0.0`) — Native GPU UI Engine & Design-System Kits for Rust

A first-principles, zero-external-UI-dependency Rust `1.100+` (Edition 2024) UI engine built for real-time audio plugins and desktop applications, featuring true native Vulkan, Metal, and Direct3D 12 backends, a 0 Hz idle event loop, OKLCH/APCA perceptual theming, and a 3-family component kit.

## Workspace Layout

### Core Engine (`/`)
- **`morf`** — Ergonomic declarative element DSL (`row`, `col`, `stack`, `grid`, `canvas_keyed`, `El::nudge`, nested memoization).
- **`morf-core`** — Scale-free geometry (`Rect`, `Size`), compile-time `WidgetId` hashing, wait-free `AtomicParam` & `TripleBuffer<N>` audio telemetry, `WakeFlag` 0 Hz idle latch, and pure hexagonal ports.
- **`morf-theme`** — Exact OKLCH / OKLab / linear sRGB math with chroma gamut clamping, APCA-W3 perceptual contrast enforcement, concentric corner radii, and depth-aware self-theming.
- **`morf-geometry`** & **`morf-weld`** — Vector paths, Bézier curves, and smooth-min SDF plate welding (`weld_n.wgsl`).
- **`morf-layout`** — Incremental subtree layout caching, flex/grid/pin/wrap/container-query helpers, analytical spring/tween motion, and device-pixel snapping.
- **`morf-interact`** — Hit-testing, pointer drag/wheel/focus routing, gesture capture, and keyboard navigation.
- **`morf-text`** & **`morf-font`** — GPU outline & R16F glyph rendering, HarfBuzz-compatible shaping, SMuFL music glyph origins, and 4096×4096 LRU atlas packing.
- **`morf-gpu`** — Linear-light/OKLab primitive, clip, shadow, gradient, arc, path, and custom shader-fill encoding plus bit-exact CPU software compositor oracle.
- **`morf-hal-core`**, **`morf-hal-native`** (Vulkan 1.3), **`morf-hal-metal`** (Metal), **`morf-hal-d3d12`** (Direct3D 12) — Native 3-slot pipelined GPU backends with L-shape damage tracking, dynamic staging, pipeline caching, generic GPU compute hooks, and fallback breaker.
- **`morf-os`** — Native Wayland (fractional scaling + `wp_viewport` + layer-shell), X11, macOS AppKit, and Windows Win32 windowing, 4-OS desktop edge docking (`DockOptions`), translucent/frosted backdrops, HiDPI scaling algebra, and cross-platform outbound file drag-and-drop.
- **`morf-widgets`**, **`morf-access`**, **`morf-native-dialog`**, **`morf-headless`**, **`morf-web`** — Core input/scroll primitives, incremental accessibility tree diffs, native OS file dialogs, deterministic headless render bench, and WebAssembly surface target.
- **`moose-morf`** — Audio plugin editor host bridge with event-driven 0 Hz idle wakeups and display-refresh pointer coalescing.

### Component Kits (`kits/`)
- **`morf-kit`** — Token architecture (`Tokens`, `Palette`, `Chrome`, `Radii`, `Strokes`) and three built-in studio families: `Family::Studio`, `Family::Graphite`, and `Family::Obsidian`.
- **`morf-kit-controls`** — Rotary knobs (`KnobBody::Solid`, `Outline`, `Floating`, `Donut`), horizontal/vertical sliders, faders, wedges, pan wedges, integrated fader-meters, buttons, toggles, segmented controls, and modulation arcs (`ModReach`).
- **`morf-kit-data`** — Bilinear spectral heatmaps (`heat_ramp_magma`, `heat_ramp_viridis`, `heat_ramp_obsidian`), waveforms, vector response curves, stereo/dB meters, and drafting canvases.
- **`morf-kit-entry`** & **`morf-kit-overlay`** — Inline scrub-and-type `param_field`, text entry, anchored `select` dropdowns, popups, and menus.
- **`morf-kit-classic`** & **`morf-kit-classic-compat`** — Compatibility bridge for migrating MORF 1 (`v1`) editors to MORF 2.

### Shader Compiler (`shade/`)
- **`morf-shade`** & **`morf-shade-compiler`** — Build-time WGSL-subset compiler targeting SPIR-V, MSL/HLSL, and native Rust CPU evaluation for custom `shader!` fills and effects.

## Quick Start

```sh
cargo test --workspace
```

For GPU oracle suites (requires a Vulkan 1.3 adapter):

```sh
MORF_REQUIRE_GPU=1 cargo test --workspace --features moose-morf/vulkan-ffi,morf-hal-native/vulkan-ffi
```
