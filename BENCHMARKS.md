# Benchmarks -- 2026-09-23

What a frame of MORF costs, before and after the overhaul (`d75b234` ->
`HEAD` of `t3code/53b2a817`, stages A to C: fonts as a type, the deleted
caches and shims, the scene and runtime split, `morf-widgets` folded into
`morf`). Every number is a median. No row is a sum of per-phase medians and
there is no FPS column (see `docs/rendering-investigation.md`).

**History note.** Every row labelled `vello_hybrid` or `vello (classic)`, and
the `--features cpu,bench-classic` table, is history: measured while the GPU
canvas was `vello_hybrid` or compute-shader Vello. `vello_hybrid` is gone.
Compute-shader Vello is gone too: `effects::VelloRenderer` and the
`vello-classic` feature were removed, so any command below that names them is
history and no longer builds. The GPU
path every consumer gets is the instanced SDF quad pass behind
`effects::GpuRenderer`; `bench` runs `vello_cpu` plus the `gpu-quad` rows. The
old rows stay as measured, not re-run.

## Quad pass against classic Vello, the last head-to-head (2026-11-11)

Measured on **one Linux machine** (Ryzen 7 7800X3D, AMD Radeon RX 6600 / RADV
NAVI23, Vulkan, Mesa 26.2.6) **under load**: load average 7.7 to 9.5 on 16
threads while it ran (other builds), one run, no repeats. Treat differences
under about 10% as noise. Nothing here was measured on Windows, macOS, an
integrated GPU or a GLES/WebGL2 device.

`cargo run -p morf-vello --profile perf --features vello-classic --example
quad_bench` at `c8e10904`, the last tree that still had `VelloRenderer`; the
full output is kept at
`/data/dev/workspace/PluginArtifacts/morf-quad-final-headtohead/quad_bench.txt`.
Medians per frame at 1280x800, milliseconds; `cpu` is the `render` call (Vello's
includes its own wait on the device), `span` is GPU time between timestamps
around `render` (an upper bound).

| scene / frame | quad cpu | quad span | Vello cpu | Vello span |
|---|---:|---:|---:|---:|
| editor (652 entries), cold | 5.184 | 7.919 | 5.627 | **6.387** |
| editor, static | 0.009 | 0.029 | 0.012 | 0.033 |
| editor, one knob turning | 0.187 | 0.293 | 0.595 | 0.895 |
| editor, scroll | 0.654 | 1.605 | 1.769 | 2.474 |
| dense polyline changing each frame | 0.366 | 0.651 | 0.652 | 0.824 |
| 1249 shapes, one change | 0.209 | 0.269 | 0.723 | 0.875 |
| labelled cards (576 glyph runs), cold | 3.054 | 5.564 | 5.017 | 6.825 |
| labelled cards, label change | 0.310 | 0.470 | 0.792 | 1.011 |
| labelled cards, scroll | 0.930 | 2.349 | 2.267 | 3.771 |
| blurred modal fading in | 0.650 | 0.874 | 1.962 | 2.387 |

The quad pass is 2 to 4 times cheaper on interactive frames, equal on a static
frame (both skip it), and slower on the editor's cold frame by span (7.9 against
6.4 ms: first-use glyph atlas and path uploads, one frame at open). The quad
pass's own render pass is 0.04 ms for a knob turning and 0.84 ms for a full
scroll redraw. Both use one draw call for the editor; the modal costs 3 draws
in 5 passes on the frames that blur. No compute shader and no storage buffer
is involved.

## Automatic retention (2026-11-17)

Same bench, `--profile perf`, load average ~15 on 16 threads, so minimums
of 60 (medians swing 30%). `AUTO=0` turns automatic retention off.

| frame | `AUTO=0` | automatic | automatic + `MEMO=1` |
|---|---:|---:|---:|
| steady | 1.72 ms | 0.91 ms | 0.88 ms |
| hover (new target every frame) | 1.76 ms | 1.22 ms | 1.23 ms |
| hover10 | 1.72 ms | 1.19 ms | 0.99 ms |
| resize | 4.15 ms | 4.21 ms | 4.37 ms |
| tooltip | 1.86 ms | 1.06 ms | 0.96 ms |

Steady frame: 2284 of 2319 nodes replay their layout, 8092 -> 6243
allocations. What it says: with no `Ui::memo` in the app, every frame gets
almost all of what hand-placed memos gave; the rest of the steady frame is
the walk copying spans (~0.3 ms), which splicing them in place would
remove. Resize is unchanged: every frame size is new, and layout is
re-solved whatever is retained.

## Retained memos and layout replay (2026-11-12)

`cargo run -p morf --profile perf --example frame_bench` (2319 nodes, thread
CPU time of `Ui::frame`; `TOTAL=1` adds the build). Load average ~9 on 16
threads. `MEMO=1` wraps each track, the toolbar and the ruler in `Ui::memo`;
`hover10` moves the pointer to a new target every tenth frame instead of
every frame.

| frame | no memo | `MEMO=1` | `MEMO=1`, before layout replay |
|---|---:|---:|---:|
| steady | 1.60 ms | 0.48-0.58 ms | 0.62 ms |
| hover (new target every frame) | 1.59 ms | 1.06 ms | 1.07 ms |
| hover10 | 1.57 ms | 0.65 ms | -- |
| resize | 4.37 ms | 3.90 ms | 3.77 ms |

Steady `MEMO=1` frame by phase before the replay: layout 227 us (every node
re-validated), walk 245 us (spans copied), everything else ~60 us. A reused
memo now replays its layout stamps: layout 57 us. The build itself costs
~0.3 ms without memos and nothing with them.

What this says: memos are the lever (2.5-3x on steady and realistic hover
frames); per-frame hover targets keep several springs in flight, and a memo
holding one rebuilds until it settles. Resize is layout-bound (bare solve of
every node, ~1.2 us each) and the walk, neither touched by memos.

## morf-weld CPU bake (2026-09-26)

`cargo run -p morf-weld --profile perf --example bake_timing`, median of 15, 16
threads, load average ~20 (other builders). Row-parallel bake, distance-only
lattice pass, one sqrt per contour/boundary query. Output checksums unchanged.

| weld (2x scale) | before | after | after, 1 core |
|---|---:|---:|---:|
| blend, 2 rects, 468x260 | 48.0 ms | 6.0 ms | 34.5 ms |
| crisp, 3 rects, 516x196 | 193.4 ms | 21.0 ms | 163.4 ms |
| blend, rect + 40-gon, 488x308 | 133.1 ms | 10.6 ms | 62.7 ms |

## v0.4 cleanup (2026-09-26)

After the per-key state table, fewer per-frame allocations, memos keyed by
id and `Ui` settings as accessors (`bb1f7f8`..`53eb014`). Load average ~15
on 16 threads, so treat the times as upper bounds; allocation counts are exact.

`cargo run -p morf --profile perf --example frame_bench` (2191 nodes, thread
CPU time of `Ui::frame` alone):

| frame | median | min | allocations |
|---|---:|---:|---:|
| steady | 1.159 ms | 1.101 ms | 7087 |
| hover | 1.154 ms | 1.111 ms | 7107 |
| resize | 2.002 ms | 1.856 ms | 18606 |
| tooltip | 1.450 ms | 1.137 ms | 7102 |

`cargo test -p morf --test frame_alloc -- --nocapture --ignored` (fifty
widgets): build 353 + frame 60 = 413 allocations per frame.

No baseline: `frame_bench` existed at `bb916f1` but no numbers from it were
recorded here or in its PR, and old trees are not re-run.

## Since `780c3f4`: render-perf, scene-copies, interaction-access, daw-host

Base `780c3f4` against the merge of the four branches, run alternately
(base, head, base, head ...) 6 times each under `--profile perf`, same
machine. **Load average 58 to 68 on 16 threads** the whole time (other
agents building), so every absolute number here is 2 to 5 times the idle
figures below and only the before -> after column means anything; under 10%
is noise, and some rows moved more than that both ways between runs.

Each tree ran its own `bench.rs`. At `780c3f4` the bench built a new image
`Arc` every frame, which defeated every retained cache; head keeps one and adds
a `fresh image` row for that case. The `static` and `one knob turning` encode
rows below include that bench fix as well as the library change (the CPU
glyph atlas from a font's second frame).

| measurement (median ms) | 780c3f4 | head | change |
|---|---:|---:|---:|
| bench, morf (resolve only), static: total | 3.773 | 3.161 | -16% |
| bench, vello_cpu, cold: total | 26.115 | 20.586 | -21% |
| bench, vello_cpu, static: encode | 14.131 | 6.992 | -51% |
| bench, vello_cpu, static: total | 29.481 | 24.024 | -19% |
| bench, vello_cpu, one knob turning: encode | 12.898 | 7.582 | -41% |
| bench, vello_cpu, one knob turning: total | 24.419 | 21.284 | -13% |
| bench, vello_cpu, static: render | 0.833 | 1.162 | **+40%, slower** |
| bench, vello_hybrid, cold: total | 20.084 | 18.425 | -8% (noise) |
| bench, vello_hybrid, static: total | 15.131 | 12.941 | -14% |
| bench, vello_hybrid, one knob turning: total | 13.527 | 12.713 | -6% (noise) |
| bench, arc-to-cubic conversion per frame | 0.152 | 0.160 | same |
| bench, peak RSS | 96.1 MiB | 110.7 MiB | **+15%, larger** |
| stress 1280x800: warm resolve | 1.892 | 1.075 | -43% |
| stress 240x2400: warm resolve | 1.365 | 1.079 | -21% |
| stress 2000x300: warm resolve | 1.146 | 1.058 | -8% (noise) |
| stress 1280x800: cold resolve | 7.409 | 9.172 | +24% (noise: runs spread 5.2 to 10.4 at base, 5.6 to 18.9 at head) |
| stress 240x2400 / 2000x300: cold resolve | 5.346 / 5.827 | 4.197 / 4.482 | -21% / -23% |
| stress: bare layout solve (3 shapes) | 0.322 / 0.324 / 0.324 | 0.340 / 0.330 / 0.328 | same |
| stress: allocations per warm resolve | 5924, 3161 KiB | 5310, 2737 KiB | -10%, -13% (exact) |
| frame_cost: pill resolve (cold) | 0.163 | 0.156 | same |
| frame_cost: `Ui::frame`, sliders + knob | 0.059 | 0.029 | -51% (base spread 0.029 to 0.174) |
| frame_cost: morf paint walk | 0.014 | 0.015 | same |

**What did not improve.** The paint walk in `frame_cost` is unchanged: the
free `paint()` still converts every path every frame (only the retained
renderers keep conversions now), so the 0.001 ms of the old `PathCache` is
not back. Arc-to-cubic conversion in the bench is the same. `vello_cpu`
render reads 40% higher, since glyphs now come from atlas bitmaps that the
render stage composites; the encode saving is about twenty times that. Peak RSS
grew by the CPU glyph atlas pages. `vello_hybrid` encode is unchanged in
kind (no glyph atlas on the GPU canvas, see ROADMAP). The retained
renderers' skipped render pass (`hybrid retained static`, 1 -> 0 renders
over 55 frames) is behind the `gpu-effects` rows, which this run did not
take; the render-perf builder measured 3.253 -> 1.558 ms at load 27 to 38.

## Machine and conditions

| | |
|---|---|
| CPU | AMD Ryzen 7 7800X3D, 16 logical |
| GPU | AMD Radeon RX 6600 (RADV NAVI23), Vulkan, discrete |
| OS | Linux 7.3.0-rc3 (CachyOS), rustc 1.98.1 |
| Profile | `perf`: `release` with `opt-level = 3`, LTO, 1 codegen unit, `debug = 1` |

The machine was shared while these ran: other builds and a DAW were running,
and the load average was 6 to 19. The after-numbers are medians over 3 to 6
runs of each command; the before column is a single run of `d75b234`, under
unrecorded load, so its deltas are indicative, not medians against medians.
Treat a difference under about 10% as noise. The GPU render column on `vello_hybrid` was the noisiest (0.56 to 1.6 ms
for the same binary across runs), because the GPU was shared too.

## Commands

```
cargo run -p morf-scene --profile perf --example stress
cargo run -p morf-vello --profile perf --features cpu,gpu-quad --example bench
cargo run -p morf-vello --profile perf --features cpu-threads,gpu-quad --example bench
cargo test -p morf-preview --profile perf --test frame_cost -- --nocapture
```

`bench` is a synth-sized editor: 40 knobs, 8 sliders, 200 labels, a clipped
60-row list, two 50-cubic curves, three floats, 20 wrapped paragraphs, 4 image
pills and 6 animated cards. At 1280x800 it resolves to 717 surfaces, 632 paint
ops and 472 glyph runs, the same scene before and after. Each row is the median
of 50 frames after 5 warm-ups. `total` is the median of the measured per-frame
total, and `p95` is its 95th percentile. Build is the tree, resolve is
`Ui::frame`, encode is `morf_vello::paint` onto the canvas, and render is
rasterise-and-wait. **cold** uses a fresh `Ui` every frame, **static** hands in
the same tree again, and **one knob turning** changes one value per frame.

`stress` resolves an 873-node tree at three window shapes and counts
allocations. `frame_cost` prints the mean of 50 iterations per line; the
figure below is the median of 8 runs of the test.

## Before -> after

Milliseconds. Before is `d75b234`, after is this commit.

| measurement | before | after | change |
|---|---:|---:|---:|
| bench, morf (resolve only), static: total | 2.156 | 1.418 | -34% |
| bench, vello_cpu, cold: total | 12.865 | 10.819 | -16% |
| bench, vello_cpu, static: total | 5.921 | 5.125 | -13% |
| bench, vello_cpu, one knob turning: total | 5.849 | 5.037 | -14% |
| bench, vello_hybrid, cold: total | 13.334 | 11.932 | -11% |
| bench, vello_hybrid, static: total | 6.262 | 5.938 | -5% (noise) |
| bench, vello_hybrid, one knob turning: total | 6.167 | 5.809 | -6% (noise) |
| bench, static resolve (`Ui::frame`), vello_cpu row | 2.175 | 1.347 | -38% |
| bench, cold resolve, vello_cpu row | 8.243 | 5.928 | -28% |
| bench, static encode, vello_cpu | 3.212 | 3.270 | +2% (noise) |
| bench, static encode, vello_cpu with the old `PathCache` | 2.984 | -- | cache deleted |
| bench, static render, vello_hybrid | 0.575 | 0.725 | +26%, GPU contention |
| bench, arc-to-cubic conversion per frame | 0.102 | 0.106 | same |
| bench, peak RSS | 164.0 MiB | 105 MiB | -36% |
| stress 1280x800: warm resolve | 0.975 | 0.870 | -11% |
| stress 240x2400: warm resolve | 1.566 | 0.678 | -57% |
| stress 2000x300: warm resolve | 1.525 | 0.645 | -58% |
| stress 1280x800: cold resolve | 4.851 | 4.424 | -9% |
| stress 240x2400: cold resolve | 4.473 | 2.318 | -48% |
| stress 2000x300: cold resolve | 3.433 | 2.061 | -40% |
| stress: bare layout solve (3 shapes) | 0.190 / 0.220 / 0.323 | 0.194 / 0.195 / 0.195 | same / -11% / -40% |
| stress: allocations per warm resolve | 14257 | 5924 | -58% |
| stress: bytes allocated per warm resolve | 4631 KiB | 3177 KiB | -31% |
| frame_cost: pill resolve (union + shell + text, cold) | 0.096 | 0.098 | same |
| frame_cost: `Ui::frame`, sliders + knob | 0.025 | 0.020 | -20% |
| frame_cost: morf paint walk | 0.001 | 0.011 | **+10 us, slower** |

**What got slower.** The paint walk in `frame_cost` went from 1 to 11
microseconds, because stage B deleted `PathCache`. The walk now converts every
arc to cubics every frame. In the full bench the conversion alone measures
0.106 ms a frame, against 0.026 ms from the old warm cache. In the baseline run
the `vello_cpu cached` static row beat the uncached one by 0.23 ms of encode
(2.984 against 3.212). Since these numbers the walk refills one reused
`BezPath` instead of allocating one per entry; that is not re-measured here.
The `vello_hybrid` render column
reads higher, but the same binary spread from 0.56 to 1.6 ms across runs, so
that change is load on a shared GPU, not a regression.

**What got faster.** Resolve, warm and cold, and the allocation count behind
it: 14257 -> 5924 allocations per warm resolve. This file does not attribute
the win to individual stage A/B commits. Stage C (the scene and runtime split, the widget fold,
`preset`/`base` by move) did not move these numbers. The C1 builder measured
stress warm resolve before and after its refactor (0.894 -> 0.878 ms at
1280x800) and got identical allocation counts, and it claimed no speedup.

## Numbers at the 2026-09-23 overhaul (hybrid rows are history)

### bench, `--features cpu` (median of 6 runs)

| backend | case | build | resolve | encode | render | total | p95 |
|---|---|---:|---:|---:|---:|---:|---:|
| morf (resolve only) | static | 0.070 | 1.335 | -- | -- | 1.418 | 2.146 |
| vello_cpu | cold | 0.088 | 5.928 | 4.378 | 0.365 | 10.819 | 12.619 |
| vello_cpu | static | 0.075 | 1.347 | 3.270 | 0.361 | 5.125 | 5.909 |
| vello_cpu | one knob turning | 0.071 | 1.220 | 3.289 | 0.350 | 5.037 | 6.188 |
| vello_hybrid | cold | 0.097 | 6.080 | 4.488 | 0.762 | 11.932 | 13.560 |
| vello_hybrid | static | 0.082 | 1.433 | 3.371 | 0.725 | 5.938 | 6.704 |
| vello_hybrid | one knob turning | 0.077 | 1.315 | 3.359 | 0.649 | 5.809 | 6.627 |

### bench, `--features cpu,bench-classic` (history: median of 4 runs)

| backend | case | resolve | encode | render | total | p95 |
|---|---|---:|---:|---:|---:|---:|
| vello_hybrid | static | 1.409 | 3.252 | 1.332 | 6.261 | 6.878 |
| vello (classic) | cold | 6.016 | 0.253 | 2.908 | 9.525 | 11.826 |
| vello (classic) | static | 1.552 | 0.262 | 4.055 | 5.957 | 6.626 |
| vello (classic) | one knob turning | 1.377 | 0.260 | 3.516 | 5.722 | 6.595 |

The trade is the same as it has always been. Classic's encode is buffer
appends, and the GPU flattens and tiles in compute. Hybrid builds its sparse
strips on the CPU during the walk and then renders one ordinary pass. Totals
are a wash (5.9 to 6.3 ms either way under this load), so the choice is made on
what the table does not show: classic needs compute shaders, and MORF has to
render inside a plugin host's device. `vello_cpu` shares hybrid's pipeline, so
the no-GPU path is a real renderer and not a fallback. (That was the call at
the time; MORF later moved its GPU path to classic, which renders into the
host's device through `GpuRenderer`. See MIGRATION.md.) Classic reported a
2.5 MiB peak GPU buffer estimate.

### bench, `--features cpu-threads` (median of 3 runs)

| backend | case | resolve | encode | render | total | p95 |
|---|---|---:|---:|---:|---:|---:|
| vello_cpu | cold | 5.944 | 4.085 | 0.201 | 10.421 | 11.987 |
| vello_cpu | static | 1.372 | 2.910 | 0.200 | 4.675 | 5.891 |
| vello_cpu | one knob turning | 1.250 | 2.943 | 0.185 | 4.517 | 5.722 |

With the rayon pool, strip generation and rasterisation both leave the main
thread: static `vello_cpu` goes from 5.125 to 4.675 ms. The pool stays off by
default. A snapshot-sized pixmap loses more to thread hand-off than it gains,
and a plugin host may not want MORF spawning threads.

### stress (median of 6 runs)

| window | cold | warm resolve | bare solve | allocations / warm resolve |
|---|---:|---:|---:|---:|
| 1280x800 | 4.424 | 0.870 | 0.194 | 5924, 3177 KiB |
| 240x2400 | 2.318 | 0.678 | 0.195 | 5932, 3178 KiB |
| 2000x300 | 2.061 | 0.645 | 0.195 | 5924, 3177 KiB |

A bare solve is 2907 allocations and 329 KiB, the same as before.

## Where the frame goes

In a static `vello_cpu` frame (5.1 ms), MORF's own resolve is 1.35 ms and the
paint walk plus Vello's strip generation (encode) is 3.3 ms. MORF's
arc-to-cubic conversion is 0.106 ms of that encode, and most of the rest is
Vello. The next
real win is on Vello's side of that seam, not in the walk.
