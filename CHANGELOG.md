# Changelog

All notable changes to MORF 2 (`v2` branch of `Matari-Audio/MORF`) are documented here.

## Unreleased

- perf: **Path clips on the CPU renderer** — a path clip is drawn once into a coverage mask. Before, every pixel went through every edge, so a clip with thousands of points took seconds. `ClipMask::path` now takes the edges, the framebuffer size and the clip rectangle.
- feat: **`Params::transaction(label)`** — sets values and swaps saved state as one host gesture group and one undo step. `commit` keeps it; `cancel` or a drop puts the start values back.
- breaking: **`Params::cancel` restores** — it puts back the values from before the gesture. `Params::finish` ends the gesture and keeps them.
- feat: **`Mods::command()`** — Ctrl or Cmd without Alt. AltGr arrives as Ctrl+Alt and types text, so AltGr+V no longer pastes.
- feat: **`morf_kit_shell::Shortcuts`** — one table of keyboard commands for the handler and `claims_key`.
- feat(kits): `AxisScale`, `SpectrumView`, one waveform reducer and scope trigger, and fall and hold times in seconds for `Ballistics`.
- breaking(kits): `ScopePipeline`, `waveform_buckets` and the axis type of `morf-kit-curve` are gone; use `Trigger`, `reduce` and `morf_kit::AxisScale`.
- refactor!: **One drag engine, one curve surface, one menu** — `DragValue` replaces `drive_travel` and `Grip`. `CurveSurface`, `Knot<T>` and `CurveBank` replace `CurveEditor`, `curve_editor` and `curve_toolbar`. `action_menu_at` adds headings, columns, custom rows and opening at the pointer. `morf-kit-rack` and the unused parts of `morf-kit-mod` are gone; use `Reorder` and `DragDrop`.
- fix: Escape during a knob or slider drag puts the old value back.
- `WakeSlot::wake` and, on macOS, `WakeHandle::wake` take no blocking lock, so the audio thread can call them.
- feat: **Updates in every plugin editor (`moose_morf::update_prompt`)** — A signed release installs itself in the background; the card then says to restart the DAW. Where that needs permission or can't work, it offers Update or Download, with Later and Skip this version. The bridge draws it over the bottom-right corner from the plugin's own theme roles. Plugins need no code; without a configured `moose_core::updates` feed, or with nothing to announce, it adds no element and no frame.
- refactor!: **One window size rule** — a resize reflows the layout. `ResizePolicy`, `View::{zoom, resize_policy, base_size}` and the weighted and proportional zoom are gone. `HostBounds` holds `default`, `min`, `max` and `aspect_ratio`; `with_fit_scale(max)` opts into whole-editor scaling in 5 % steps for fixed designs.
- fix: **One owner of the window size** — once the host has set a size, late X11 `ConfigureNotify` events and the editor's own minimum no longer fight it.
- fix: **The last step of a resize is never lost** — a size, scale or title that arrived while the editor waited for its next frame stayed unread until the next input, so the editor could end up a step behind its window.
- fix: **A hidden window no longer freezes the host** — a window system that holds back every image of a hidden window could block the host's UI thread for five seconds per frame. The wait is now at most 100 ms once, then the editor draws nothing until it can be seen, and repaints by itself.
- fix: **No stretched frames while resizing** — D3D11 uses `DXGI_SCALING_NONE` and Metal pins the layer to its top-left corner.
- optimization: **Direct3D shaders ship compiled** — the first open no longer compiles ten built-in shaders at run time. A test fails when the committed bytecode and its source differ.
- fix: **Vulkan picks a GPU that can present to the window** — compute-only and headless adapters are skipped.
- fix: **Hang reports name the stage** — events, layout, render, GPU attach, GPU frame and present each report as themselves.
- feat: **Screen readers on Windows and macOS** — named controls reach Narrator, NVDA and VoiceOver with their name, role, value and place. Pressing, focusing and (on macOS) stepping a value work from the screen reader. Nothing is built until a screen reader asks. Linux is not connected.
- feat: **The system's "reduce motion" setting is respected** — `MotionPolicy::Full` then means `Reduced`. An editor's own setting can still ask for less.
- feat: **The system's high-contrast setting is respected** — on Windows, macOS, and Linux with a high-contrast GTK or KDE theme. Secondary text then reads as strongly as the main text, and every plane and faint line gets a solid edge. Plugins need no code.
- feat: **Names in any language** — a character that no bundled font has comes from the computer's own fonts: Chinese, Japanese, Korean, Hebrew, Arabic, Thai, Devanagari, Greek, Cyrillic and symbols. A font loads when the first character needs it. Pictures made without a window never use them. `FontFace::parse` now reads font collections.
- fix: **Hebrew and Arabic read in the right direction** — and Arabic letters join. Text fields still place the caret in typing order.
- feat: **Touch on Wayland and trackpad pinch on macOS** — the first finger acts as the pointer; a pinch zooms like Ctrl with the wheel.
- feat!: **Presses go to the control that listens** — a named child inside a button no longer swallows the button's press. Asking about an id's hover, press or drag makes it listen; `Ui::listen` does so by hand.
- refactor!: **Drawing has its own module** — `canvas`, `Draw`, `Path`, `Paint`, `Gradient`, SVG and morphs moved from `morf::prelude` to `morf::raw`. A view that draws by hand now says so.
- feat!: **Every control has a name** — `El::control(A11y)` sets focus and the screen-reader name together. `El::focusable()` is gone; `morf::raw::Focus` remains for widgets that build their name later.
- refactor!: **One set of kit containers** — `panel`, `section_group`, `heading_pair` and `dial_capsule` are gone. `plate`, `rim` and `focus_line` are the shared fill, edge and focus line.
- feat!: **Typed accessibility roles** — `A11y::role` is an `A11yRole`. ARIA names still convert; an unknown one fails in debug builds.
- refactor!: **Unused layers removed** — the `morf-widgets` crate, `morf::dsl::presets`, and the port traits in `morf-core` that nothing implemented.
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
