# Material welding

A weld makes several plates read as one object: their outlines join with a
soft fillet and their fills and borders blend across the seam. Each child
keeps its layout slot, id, text, descendants and accessible role. Only the
plates' own fill and border paint are replaced. Every `rust` block here is
compiled and run by `cargo test -p morf --doc`.

## One verb: `.weld()`

| you want | write |
|---|---|
| one outline, each child keeps its own paint | `.weld()` |
| the same, painted with one fill | `.weld().fill(Role::Surface)` |
| controls butted into a strip with square inner seams | `.segmented()` |
| one outline and one blended material | `.melt(32.)` |
| blend only the fills / only the borders | `.melt_fill(32.)` / `.melt_border(32.)` |
| join plates across a gap | `.bridge(16.)` (with or without `.melt`) |
| animate the join | `.weld_progress(t)` |
| keep one child out | `.apart()` on that child |

`.weld()` is exact geometry: a boolean union filleted with the child radius
outside and `theme.corners.concave` inside. `.melt(..)`, `.bridge(..)` and
`.weld_progress(..)` switch the group to the field weld, which also joins the
shape and blends paint across the seam. Every call configures the same weld.

```rust
use morf::prelude::*;

let plate = |id: &str, role: Role| block(80.0, 56.0).radius(16).fill(role).stroke(Role::Ink).id(id);

// One shape, each plate keeps its paint.
let a = row![plate("a", Role::Primary), plate("b", Role::Secondary)].weld();
// Blend fills, keep each plate's own border.
let b = row![plate("c", Role::Primary), plate("d", Role::Secondary)].melt_fill(32.);
// Joined across a gap and half formed.
let c = row![plate("e", Role::Primary), plate("f", Role::Secondary)]
    .gap(20)
    .melt(72.)
    .bridge(24.)
    .weld_progress(0.5)
    .id("join");

let scene = resolve(&SceneSpec::new(col![a, b, c].gap(M))).unwrap();
assert!(scene.surface("e").is_some(), "plates keep their ids");
```

## Policy

The field weld has two channels, each `WeldChannel::Blend`, `Keep` or `Omit`.
`.melt` blends both, `.melt_fill` and `.melt_border` one. `Keep` paints the
original; `Omit` paints nothing for that channel and the plates still take
input. For a channel policy the verbs do not cover, use
`.welding(|w| w.fill = WeldChannel::Omit)`.

Three numbers, all in logical units except progress:

- `bridge(units)`: the widest gap two facing plates bridge at full progress.
  Default 0 (crisp): plates join only where they touch, with no blob before
  contact.
- `melt(units)`: how wide the material transition is. It can be wider than
  the bridge.
- `weld_progress(t)`: from 0 (separate plates) to 1 (fully welded), eased
  with smoothstep. Drive it from a spring, a parameter or pointer distance.
  Out-of-range or non-finite values are an error.

## What a weld rejects

A weld fails with `SceneError::UnsupportedWeld` instead of drawing something
else. These cases are rejected:

<!-- coderabbit-ai-generated:v1 -->

<!-- coderabbit-ai-generated-section:v1:9707a2f75d73ec3e1ed7217661ea1dea7201ade1055e1e37f0cd5ac368c1a9ca -->

- a shell, shadow or mask on a welded plate; put the effect on a wrapper
  marked `.apart()`, or on the group. Keep plates that should join the
  weld outside that wrapper: plates inside it are excluded from the weld;

<!-- /coderabbit-ai-generated:v1 -->
- a nested weld among the members; mark the inner group `.apart()`;
- a rotation or opacity layer on one member; apply it to the whole group;
- a custom `.outline(..)` or carve on the weld container;
  carve a plate instead.

Text, floats, sticky children, zero-area children and children marked
`.apart()` are not plates. An unpainted spacer is not a plate unless the
group supplies a fill.

## Backends

`SceneSpec::weld_backend` picks how a weld is drawn.

- `WeldBackend::Reference` (default): a bounded CPU bake into an image, with
  a contour traced from the same field for hit testing and clipping. It
  supports solid, gradient and image paints, any closed outline and up to
  64 plates. Resolves through a `Ui` or `Resolver` reuse bakes from a
  per-`Ui` `WeldCache` (`Ui::weld_cache_stats`, `Ui::clear_weld_cache`).
- `WeldBackend::AnalyticGpu`: an analytic shader in `GpuRenderer`, with no
  bake. It takes one to three plates that are plain rounded rectangles.
  The group itself must not `.clip()`; put a clipping container above it.

A `Ui` opts in with `Ui::default().gpu_welding()`. `morf-baseview` switches a
`Ui` back to the reference backend while it presents on the CPU, so the same
tree works on both. A tree the GPU backend rejects makes `Ui::frame` return the
error, so keep GPU welds within its limits.

On the GPU backend, a resolved weld can be changed without a relayout:

```rust
use morf::prelude::*;

let mut ui = Ui::default().gpu_welding();
let tree = || {
    row![
        block(80.0, 56.0).radius(16).fill(Role::Primary).id("a"),
        block(80.0, 56.0).radius(16).fill(Role::Secondary).id("b"),
    ]
    .gap(20)
    .melt(32.).bridge(30.)
    .id("join")
};
ui.frame(tree(), None, Input::default(), 1.0 / 60.0).unwrap();
ui.set_weld_morph("join", 0.25).unwrap();
ui.set_weld_material_blend("join", 48.0).unwrap();
ui.set_weld_solid_material("join", 0, Some(Color::oklch(0.7, 0.2, 30.0)), None, 2.0).unwrap();
```

These calls change only the live scene. The next `Ui::frame` resolves the
declared tree again, so keep the same values in your model and in the tree.
`cargo run -p morf-preview --example gpu_welding` is an interactive lab.

## Algorithm notes

Plates are signed-distance fields. The union and the material ownership use
one n-way compact smooth minimum, so the result does not depend on child
order (except for `Keep` channels and partial morphs, which composite in
painter order). Colours blend in premultiplied Oklab. Rounded rectangles use
their exact distance; other outlines are flattened. A blended border is a
field-based width near the join, not an exact parallel offset.
`morf_weld::Sample::scalar` exposes the same ownership weights for your own
numeric properties.
