# MORF Next (`v2.0.0`) — First-Principles Hexagonal Rust 1.100+ UI Engine

A complete, zero-external-dependency, 6-crate hexagonal overhaul of [Matari-Audio/MORF](https://github.com/Matari-Audio/MORF) targeting Rust `1.100+` (Edition 2024).

## Architecture (6 Strict Hexagonal Crates, Zero Circular Deps)

1. **`morf-core`** — Scale-free geometry (`Rect`, `Size`), compile-time `WidgetId` hashing, wait-free `AtomicParam` & `TripleBuffer<N>` audio telemetry, `WakeFlag` 0 Hz idle latch, and pure hexagonal ports (`RenderPort`, `SurfacePort`, `TextPort`, `AccessPort` using Rust 1.100's stabilized never type `!`).
2. **`morf-theme`** — Exact OKLCH / OKLab / linear sRGB math with chroma gamut clamping, APCA-W3 (`Lc`) perceptual contrast enforcement (`|Lc| >= 75` body, `>= 60` muted, `>= 35` disabled), concentric corner math (`max(0, r_parent - pad)`), and recursive depth-aware (`d = 0..=4`) self-theming.
3. **`morf-layout`** — Scale-free layout primitives, pin/wrap/container-query helpers, analytical spring/tween motion, and device-pixel snapping.
4. **`morf-gpu`** — Exact 32-byte `#[repr(C)]` `GpuPrimitive` + 48-byte `GpuStyle` + 32-byte `GpuClip` SSBO linear-light/OKLab WGSL pipeline (`shaders/morf_quad.wgsl`), OKLab color ramp atlas, glyph/path encoders, and linear-light `LinearFramebuffer` CPU compositor.

## Quick Start

```bash
cargo test --workspace --release -- --nocapture
```
