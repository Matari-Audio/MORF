<img src="docs/images/morf-hero.svg" alt="Matari Audio. MORF. The interface engine behind the Matari plugins." width="100%">

A native GPU interface engine and component kit in Rust (Edition 2024, zero external UI dependencies) for real-time audio plugins and desktop apps.

MORF renders on **Vulkan 1.3**, **Metal**, and **Direct3D 11** with a bit-exact CPU software fallback, stays at **0 Hz when idle**, uses OKLCH/APCA perceptual theming, and ships three studio widget families alongside a build-time WGSL shader compiler.

## Quick Start

```sh
cargo test --workspace
```

For GPU oracle suites (requires a Vulkan 1.3 adapter):

```sh
MORF_REQUIRE_GPU=1 cargo test --workspace --features moose-morf/vulkan-ffi,morf-hal-native/vulkan-ffi
```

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
- **`morf-hal-core`**, **`morf-hal-native`** (Vulkan 1.3), **`morf-hal-metal`** (Metal), **`morf-hal-d3d11`** (Direct3D 11) — Native 3-slot pipelined GPU backends with L-shape damage tracking, dynamic staging, pipeline caching, generic GPU compute hooks, and fallback breaker.
- **`morf-os`** — Native Wayland (fractional scaling + `wp_viewport` + layer-shell), X11, macOS AppKit, and Windows Win32 windowing, 4-OS desktop edge docking (`DockOptions`), translucent/frosted backdrops, HiDPI scaling algebra, cross-platform outbound file drag-and-drop, and screen reader support on Windows (UI Automation) and macOS (VoiceOver).
- **`morf-native-dialog`** — Native file and message dialogs.
- **`moose-morf`** — Audio plugin editor host bridge with event-driven 0 Hz idle wakeups and display-refresh pointer coalescing.

### Component Kits (`kits/`)
- **`morf-kit`** — Token architecture (`Tokens`, `Palette`, `Chrome`, `Radii`, `Strokes`) and three built-in studio families: `Family::Studio`, `Family::Graphite`, and `Family::Obsidian`.
- **`morf-kit-controls`** — Rotary knobs (`KnobBody::Solid`, `Outline`, `Floating`, `Donut`), horizontal/vertical sliders, faders, wedges, pan wedges, integrated fader-meters, buttons, toggles, segmented controls, and modulation arcs (`ModReach`).
- **`morf-kit-data`** — Bilinear spectral heatmaps (`heat_ramp_magma`, `heat_ramp_viridis`, `heat_ramp_obsidian`), waveforms, vector response curves, and stereo/dB meters.
- **`morf-kit-entry`** & **`morf-kit-overlay`** — Text entry, color pickers, anchored `select` dropdowns, popups, and menus.

### Shader Compiler (`shade/`)
- **`morf-shade`** & **`morf-shade-compiler`** — Build-time WGSL-subset compiler targeting SPIR-V, MSL/HLSL, and native Rust CPU evaluation for custom `shader!` fills and effects.
