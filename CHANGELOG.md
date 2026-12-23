# Changelog

All notable changes to MORF 2 (`v2` branch of `Matari-Audio/MORF`) are documented here.

## Unreleased

- feat: **Updates in every plugin editor (`moose_morf::update_prompt`)** — A signed release installs itself in the background; the card then says to restart the DAW. Where that needs permission or can't work, it offers Update or Download, with Later and Skip this version. The bridge draws it over the bottom-right corner from the plugin's own theme roles. Plugins need no code; without a configured `moose_core::updates` feed, or with nothing to announce, it adds no element and no frame.
- feat: **Declarative `HostBounds`, `ResizePolicy` (`Reflow`, `Proportional`, default 50/50 `Weighted`), `window_resize_grip`, and zoom-aware `min_host_size_for_floor`** — Unified viewport scaling and floor solving in `morf` (`#![forbid(unsafe_code)]`) plus `EditorBoundsHandle` dynamic host `min_size` / resize updates in `moose-morf`, preserving logical window dimensions on initial Retina/Win32 `2.0x` open and forwarding unsolicited OS DPI changes cleanly.
- feat: **Universal opt-in desktop edge-docking protocol (`moose_morf::dock`) & 4-OS `morf-os` ABI parity** — Added `EditorDock`, `DockSlot`, `DockConfig`, `dock_resize_edge`, `morf_os::dock_outputs()`, and 0 Hz AppKit `MainThreadPump` (`kCFRunLoopCommonModes`), with full multi-monitor Win32 `SHAppBarMessage` (`ABN_POSCHANGED`, `ABN_FULLSCREENAPP`, `TaskbarCreated`), macOS non-activating floating `NSPanel`, Wayland `wp_fractional_scale_v1` layer-shell + Mutter fallback, and X11 embedded `1.0` `os_dpi` + multi-monitor `_NET_WM_STRUT_PARTIAL`.

## 2.0.0 — 2026-12-11

### Native GPU Engine & Multi-Backend HAL
- feat: **Vulkan 1.3, Metal, and Direct3D 11 HAL parity** — 3-slot pipelined native GPU executors (`morf-hal-native`, `morf-hal-metal`, `morf-hal-d3d11`), R16F glyph baking, specialization constants, binary pipeline caches, L-shape damage rects, dynamic Vulkan staging, and automatic `GpuState` software fallback breaker.
- feat: **Full GPU vector & shader-fill pipeline** — GPU outline text, drop shadows, linear/radial/conical gradients, arcs/wedges, concave SDF plate welds (`morf-weld`), multi-rule vector fills, strokes, clip masks, HDR parity, and generic GPU compute hooks for external offscreen VRAM passes.
- feat: **`morf-shade` build-time shader compiler** — Compiles a WGSL subset at build time into SPIR-V and native Rust CPU evaluators for custom `shader!` fills.
- optimization: **Incremental subtree layout & 4096×4096 LRU atlas** — Incremental layout caching, nested memoization with `El::nudge` and outer opacity replay, `O(1)` surface flags, native scene snapshot caching, and display-refresh pointer move coalescing.
- optimization: **0 Hz idle event loop** — Event-driven `WakeFlag` and audio telemetry bridge (`moose-morf`) consume zero CPU/GPU cycles when nothing changes.

### Cross-Platform Windowing & OS Integration (`morf-os`)
- feat: **Native 4-OS desktop edge docking (`DockOptions`)** — Layer-shell docking on Wayland, strut/dock positioning on X11, AppKit edge docking on macOS, and AppBar/Win32 docking on Windows.
- feat: **Translucent & frosted native backdrops** — Platform backdrop capability negotiation (`Opaque`, `Translucent`, `Frosted`) with Wayland `wp_viewport` resize synchronization and Vulkan `composite_alpha` support.
- feat: **HiDPI & Wayland fractional scaling** — Initial HiDPI scale sync, X11 child scale propagation, and native Wayland fractional scale protocol support.
- feat: **Cross-platform outbound drag-and-drop** — Native file drag-out across Wayland, X11, macOS, and Windows.

### Design-System Component Kits (`kits/`)
- feat: **3-family token system (`Family::Studio`, `Family::Graphite`, `Family::Obsidian`)** — Unified OKLCH/APCA `Tokens`, `Chrome`, `Polarity`, and `ModReach` modulation indicators across all controls.
- feat: **Audio studio controls (`morf-kit-controls`, `morf-kit-data`, `morf-kit-entry`, `morf-kit-overlay`)** — Floating/outline/donut knobs, flat/gradient sliders, volume wedges, stereo pan wedges, integrated fader-meters, bilinear spectral heatmaps (`heat_ramp_magma`, `heat_ramp_viridis`, `heat_ramp_obsidian`), vector response plots, SMuFL music art glyphs, scrub-and-type `param_field`, and anchored popups/selects.
- feat: **MORF 1 compatibility bridge (`morf-kit-classic`)** — Drop-in colour role, curve, spring, and editor helpers to migrate `v1` plugins onto MORF 2.
