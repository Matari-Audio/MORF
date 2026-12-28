# Changelog

All notable changes to MORF 2 (`v2` branch of `Matari-Audio/MORF`) are documented here.

## Unreleased

## 2.3.2 (2026-12-28)

- fix: macOS Logic Pro: render plugin dialogs (License, Settings, About, Diagnostics) reliably inside the plugin window under out-of-process Audio Unit hosting; persist resized window dimensions once resizing settles so newly added plugin instances inherit the current size.

## 2.3.1 (2026-12-28)

- improvement: Bind the owning plugin instance's active diagnostics session across main editor and native popup window view builds, event dispatch, and late session rebinding.
- improvement: Automatically enrich the Diagnostics modal with live runtime audio, graphics, display, and diagnostic upload status, merged lifecycle activity, combined Copy Diagnostics export, and a one-click Open Logs button.
- improvement: Upgraded BandFocusOverlay handles to sleek Gullfoss-style full-length acoustic boundary bars with flush inward wedges and mid-line grip beads, refined Guided Tour typography with native inline keycap chips and semantic term highlights, and offloaded first-run tour persistence off the UI thread.
- fix: Fix inline link button underlines stretching across parent width and refine About modal spacing and footer layout.
- fix: Fix macOS 15 Metal glyph-atlas recovery, AppKit layer hosting, occlusion wake, and wire Diagnostics v2 visibility and GPU error reporting.
- fix: Restored S2Icon::Settings to the plain Spectrum 2 cog glyph (U+E000) framework-wide and strengthened BandFocusOverlay outside-range curtain dimming.
- fix: Fix Linux Vulkan swapchain resize and fence-timeout teardown stability, cap software-adapter acquire timeouts, fix macOS Metal async error recovery, drawable exhaustion backoff, and duplicate error reporting, propagate Windows D3D11 live backdrop errors, fix idle caret/tooltip clock stalls and popup wake scheduling, and preserve GPU backend error attribution in diagnostics.
- fix: Fix Win32 popup wakeup preservation and non-client frame clamping, X11 XSETTINGS numeric byte-order DPI detection, Wayland multi-output tracking and hotplug, macOS wake retargeting on pump reopen, and macOS command-key tests.

## 2.3.0 (2026-12-27)

- feat: Added `morf_kit_data::poly_fill` keyed closed-polygon primitive for vertical spectrometers and filled data regions.
- improvement: Map Settings icon to the cog glyph, reserve scrollbar gutter padding in Settings, tighten About sizing with Accent links and clickable changelog URLs, and default level meters to the theme-matched Accent palette.
- improvement: Upgraded BandFocusOverlay with horizontal and vertical orientations, full-length draggable boundary hit strips with knot hit-testing priority, prominent Studio/Spectrum-2 resting bracket grip tabs, hover/drag thickening, and optional boundary readout pills.
- fix: Prevent out-of-bounds memo_spans slice panic when splicing retained slots across memo boundaries
- fix: Replace blocky gated scope envelope in Shape::Body and Shape::Level with dual-polarity zero-crossing PCHIP pseudo-waveforms for smooth, full-bodied, high-resolution traces at all zooms.

## 2.2.1 (2026-12-27)

- fix: Fix live window resize tracking and jitter on Linux X11 and Windows, fix invisible standalone windows on KDE Wayland, and improve Metal/D3D11 GPU fallback reliability.
- fix: Fix macOS performKeyEquivalent special-key routing with keyDown deduplication, explicit sRGB colorspace on CAMetalLayer, IME insertText replacementRange and Dictation/Text Replacement commits, live-resize CATransaction synchronization, window occlusion pacer pause/resume, and trackpad scroll momentum/natural-direction metadata.
- fix: Linux X11 checked parent open/destroy, embedded DPI discovery, XInput2 smooth scroll, override-redirect popups, Wayland server/client window decorations, and runtime fontconfig fallback
- fix: Reject off-platform Ctrl/Meta on Plain/Shift/AltShift chords and align kit shortcut tests with OS-appropriate Mods::command
- fix: Replace low-resolution polygonal envelope chords in SignalScope Level and Body modes with a smooth, pixel-resolution peak-preserving envelope across all zoom levels.
- fix: Win32 PMv1 cross-monitor DPI re-polling and non-client titlebar DPI scaling, PhysicalKey and repeat plumbing through KeyEvent, Win32 AltGr synthetic LCtrl stripping, OS-appropriate Mods::command, audio unit suffixes in numeric fields, and AltGr/NumLock modifier key classification

## 2.2.0 (2026-12-27)

- feat: Add owned ShaderData constructor, live popup window resizing in PopupWindowHost, public pointer-pos consumer inspection on Ui, and hardened X11 focus acquisition in host interaction tests.
- fix: Size procedural audio glyphs from t.size.icon, span MeterBox dock buttons cleanly across rail widths, scale and live-resize floating ShellWindows popups with UI scale, cache signal_plot waveform payloads, replace SignalScope sliding extrema with an O(N) monotonic deque and tighter shader search bounds, and avoid breaking hover-skip in keyframe_filmstrip_warped.

## 2.1.0 (2026-12-27)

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
- feat: Add Secondary theme tone, curve_glow, SpectrumView::set_fall, Polarity/Mono/Stereo audio glyphs, and reusable top-bar preset_bar
- feat: Add unified visual/functional Meter (vertical/horizontal, mono/stereo, token palettes), MeterBox with optional gain/polarity/single-button mono-stereo dock, glyph_toggle, generic ParamMenu, PluginShell::footer, and upgraded ShellBar with measured centering.
- feat: Added world-locked scrolling oscilloscope reduction helpers and a unified single-canvas dual-trace scope primitive in morf-kit-data
- feat: Added a Paste button for license key entry, right-click Cut/Copy/Paste/Select All menus and standard keyboard clipboard shortcuts in text fields and inline parameter editors, and right-click cancel while dragging knobs and sliders.
- feat: Added KnobArc::Split quadpolar knob arc with lifted flat track rail and direct 2D horizontal skew dragging on curve segments.
- feat: Added SignalScope and Trace: one oscilloscope and waveform display with a smooth line at every zoom, true peaks, Wave, Level and Body shapes, several looks and an optional glow. It replaces DualScope and the aligned reducers.
- feat: Add NativeEvent::ModifiersChanged for modifier-key state updates across macOS, Windows, X11, and Wayland; unify hardware-keycode release, IME composition, Win32 UTF-16 surrogate assembly, and live Wayland repeat modifiers in cross-platform keyboard gating; forward unclaimed hosted releases on Windows; and streamline native window dispatch and pointer/focus helpers.
- improvement: Removed deprecated two-button mono_stereo_pair helper in favor of stereo_mono_toggle and requested a redraw frame when ParamMenu queues inline value entry.
- improvement: The license card shows its status beside the title, takes a logo, and underlines its links.
- improvement: License modal: align header with logo separator, add green success banner, inline Devices refresh icon, fix single-row scrollbar overflow, deduplicate deactivate button, and format ISO timestamps.
- improvement: Compress and deduplicate the native GPU HAL across Vulkan, Metal, and Direct3D 11: share GpuDevice forwarding, compute range/dispatch validation and batch partitioning, frame blend pipeline selection, and Direct3D 11 HLSL compiler ownership; defer CPU staging ring allocation on hardware GPU paths; and retire unused simulated HAL and redundant command stream types.
- improvement: Consolidate plugin editor window opening, activation, and GPU recovery fallback paths while reducing child-window stack footprint.
- improvement: Consolidate Linux X11/Wayland dynamic symbol loading, fix nested Wayland socket descriptor cleanup on early open errors, and align Vulkan pending-compute scheduling and GPU HAL internals.
- fix: Fixed pasting into plugin text fields in Windows VST3 hosts (including Ctrl+V, Shift+Insert, and host paste commands), prevented mouse wheel scrolling from simultaneously turning controls inside scrollable panels, and avoided blocking the macOS host UI thread when the GPU is still finishing a prior frame.
- fix: Add a compiled-bundle VST3 host-contract test gate and manifest covering clipboard paste chords, Win32 WM_PASTE, unfocused Space transport pass-through, host UI-thread liveness, and multi-step live resize verification across Linux X11 and Windows; route host keyboard callbacks cleanly to threaded Linux X11 editors; and add post-invoke wake latching, overload cooldown, and host-input yielding to Windows embedded windows to prevent host UI-thread starvation.
- fix: Fix macOS Metal warm binary archive validation trap, CRLF-safe built-in shader fingerprints, safe Xvfb display-slot selection, and expand cross-OS CI test coverage across Linux, Windows, and macOS.
- fix: Eliminate GPU live-resize stretching, black strips on exposed areas, and stalled swapchain convergence across Vulkan, Metal, and D3D11
- fix: Harden Vulkan staging ring synchronization, tiled swapchain copy layout transitions, and post descriptor rebinding; bound keyed drawing cache entries, include layer gradient masks in color-ramp fallback fingerprints, guard subnormal near-horizontal fill edges, and isolate Linux X11 host tests in a private Xvfb display.
- fix: Harden Linux Wayland/X11 windowing, keyboard composition, and low-end Vulkan safety: triple-buffered non-fatal Wayland SHM backpressure, lazy SHM allocation, viewport-free buffer scale validation, XKB dead-key composition, X11 embedded lifecycle/focus/clipboard/30-bit visual fixes, physical keycode tracking in hosted windows, and Vulkan swapchain retry, image-limit validation, smaller on-demand staging, strict LDR format checks, and integrated GPU VRAM reporting.
- fix: Unify live-resize scheduling, atomic Wayland surface updates, cross-OS canvas background colors, and resize layout convergence
- fix: Harden macOS AppKit input, Retina scale synchronization, and Metal HAL recovery: track stationary left/right modifiers via flagsChanged:, fix dead-key and IME candidate handling, accept first-click focus and live drag cursor updates in embedded DAW views, classify Metal command-buffer errors for transient vs OOM vs device-lost recovery, guard occluded frames before nextDrawable(), add RAII encoder drop guards, prefer integrated GPUs on dual-GPU Intel Macs, reduce initial atlas staging memory to 2 MiB with row-band chunking, and include macOS build version in driver fingerprints.
- fix: Make 2D curve segment drag track the cursor 1:1 across segment width and height instead of overshooting at steep curve shapes.
- fix: Matched ShellBar settings button sizing with the help button and widened default vertical MeterBox width so dual dock buttons fit without squeezing.
- fix: Pin ColorRampAtlas rows per frame with LRU eviction and fall back cleanly on single-frame overflow to prevent mid-frame gradient corruption.
- fix: Preserve active keyboard modifiers across idle/animation frames and deliver stationary modifier key transitions (Linux X11/Wayland, Win32) and focus-loss resets to views without requiring pointer motion.
- fix: Render Meter levels with a static gradient over a clipped fill rect and skip transparent or uniform StaticBackdrop gradients.
- fix: Replace untyped pointer button u8 with exhaustive NativeButton, remove dead legacy morf-os driver/scheduler/policy types and out-of-order poll_ime_events/poll_file_drops drains, unify reasoned input resets across X11/Wayland/Win32/macOS (preserving X11 mid-click FocusOut), and fix X11 diagonal cursors, X11/Wayland outbound-drag release, Wayland host scale override, macOS child set_visible/Retina floating geometry/a11y wake/off-main-thread destroy, and Win32 UIA range increment/decrement advertisement
- fix: Harden GPU fallback and recovery across macOS, Windows, and Linux: generalize per-frame CPU fallback surface detach (preventing macOS CAMetalLayer draws and Wayland freezes), reset reattach counters after successful reattach, bound DeviceLost rebuild attempts instead of permanent CPU lockout, remove periodic UI-thread driver probes after retirement, size the default image atlas lazily with VRAM-aware growth and OOM stepdown, prefer integrated GPUs with shared-memory budget support, require two strikes with live-process protection and 7-day expiry for crash sentinels co-located with Unix locks, classify backend OOM errors cleanly, preserve AltGr text in VST3 hosts, detach Wayland GPU surfaces on hide, prefer Wayland in Linux standalone windows, and match macOS utility panel backing scale.
- fix: Stretch and clamp single-row Grid layouts to bounded parent height, key clipped GPU canvas draws for draw-cache reuse, and cull off-screen ClipPath geometry before path flattening
- fix: Stretch sidebar settings panes cleanly on tonal Canvas/Surface planes without empty bottom voids or overflow clipping, and split signal_plot hover/selection HUD overlays out of the cached trace canvas
- fix: Tighten resting detent capture with non-overlapping neighbor caps, allow Shift fine-drag to bypass detents (while preserving Ctrl+Shift coarse snap), replace knob radial rim strokes with inlaid inverted micro-dots and unified bipolar center marks, and pixel-snap bar snap notches with clean spacing and hover reveal.
- fix: Detect Alt, compound-modifier, digit, and punctuation view shortcuts when retaining host keyboard focus, extend physical key scancode tables for Insert and numpad keys, and unify core keyboard-gate release and composition tracking.
- fix: Unify native GPU HAL presentation outcomes, atomic pipeline cache persistence, typed Metal error classification, adapter software detection, and upfront 2D texture dimension validation across Vulkan, Metal, and Direct3D 11.
- fix: Harden Windows D3D11 swapchain fallback (DirectComposition to FlipSequential/BitBlt with GDI compatibility), hybrid GPU preference and dual-WARP deduplication, failed custom shader isolation, versioned DXBC cache filenames, and Win32 modifier wake, Alt/SC_KEYMENU handling, owned floating popup focus, OEM/numpad/F1-F24/dead-key input, GWLP_USERDATA reentrancy safety, standalone CW_USEDEFAULT placement, StretchDIBits error checks, and cross-monitor refresh rate tracking.
- optimization: Large path clips, such as waveform outlines, now cost each pixel only the edges near it instead of every edge. This removes multi-second stalls on software and weak GPUs.
- optimization: Read pointer coordinates lazily in kit behaviors and text entry controls so idle hover preserves Driver skip_hover frame skipping across all plugins
- optimization: Reads from a data grid are faster in the software renderer when a shader aims at the middle of a value.
- optimization: The signal plot's waveform draws its edge sheen as fills instead of clipped wide strokes, which is far lighter on software and weak GPUs.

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
