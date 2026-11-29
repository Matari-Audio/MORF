---
status: in-progress
project: morf
owner: morf-merge-verb
created: 2026-11-29
updated: 2026-11-29
proof_scope: internal
---

# One verb for shape merging: `.weld()`

## Why
MORF had two public ways to make children one shape. `.union(fill)` builds
one exact outline: a boolean union, then fillets. `.weld(Weld)` blends paint
across the seams through a distance field. They overlapped, they read like
two ideas, and `Weld` exposed an engine struct (`Channel`, presets, raw
fields) to every scene.

## Decision
One verb family on the container. Modifiers choose how much is shared, and
what is shared comes from what the container already says, not from a policy
enum.

| Write | Result |
|---|---|
| `.weld()` | The children become one outline: union, then fillets. Convex radius is each child's radius; concave radius is `theme.corners.concave`. Hit area, clip, shells and stroke follow the outline. |
| `.weld().fill(f)` | One fill for the whole shape. Without it, each child keeps its own fill on the shared outline. |
| `.weld().stroke(..)` | One border along the whole outline, with one thickness. |
| `.melt(s)` | The children's fills and borders blend across seams over `s` (field weld). |
| `.melt_fill(s)` / `.melt_border(s)` | Blend only that channel; the other keeps each child's own. |
| `.bridge(s)` | Also join children up to `s` apart. |
| `.weld_progress(p)` | How far the melt or bridge has progressed, 0 to 1. Use it for animation. |
| child `.apart()` | This child stays out of the weld. Its layout is unchanged. |

`.melt*`, `.bridge` and `.weld_progress` switch the group to the field weld,
which makes one shape by itself; the order of the calls does not matter.
`#[doc(hidden)] .welding(|w| ..)` reaches engine policy (`Omit`, quality)
for tests and labs.

## Hierarchy colouring
Three ways, one palette step:

| Method | Write | Use |
|---|---|---|
| Relative (automatic) | `Role::Lift(n)` | n steps above (negative: below) what it sits on. Give every card `Lift(1)` and nesting builds the hierarchy by itself |
| Tokenized, absolute | `Role::Level(n)`, `Surface`, `Raised` | a fixed elevation, whatever the parent |
| Explicit | `Color::..` | brand colours, data colours |

`Look` presets (`StudioDark`, `AnalogWarm`, `IceLab`, `HighContrast`,
`PaperLight`) set the palette the steps come from: `Ui::new(Look::StudioDark)`,
`ui.set_theme(Look::PaperLight)`.

## Removed
`Material::union`, `Styled::weld(Weld)`, `Styled::unwelded`, the `weld!`
macro, and `Weld`, `WeldChannel` from the prelude. `morf-weld` keeps `Weld` as
its engine type, re-exported at the crate root.

## Acceptance
1. No public `union`, `weld(Weld)`, `unwelded` or `weld!` is left; every
   caller in the monorepo uses the new verbs.
2. A welded pair painted at 50% opacity has no darker seam: the overlap is
   painted once.
3. A welded pair has one outline ring and one hit region.
4. Existing union and weld tests pass after the codemod.

## Verification Matrix

| Check | Tier | Target / OS | Exact Command | Pass Criterion | Status / Observed Evidence |
|---|---|---|---|---|---|
| Spec proof gate | Doc | any | `python3 tools/check-spec-proof.py frameworks/morf/docs/specs/merge-verb.md` | Exit 0, zero proof errors | PASS (2026-11-29, linux-x86_64) |
| MORF workspace tests | Compile/ABI | linux-x86_64 | `build-slot cargo test --workspace` (frameworks/morf) | Zero failures except the known `presents_to_an_x11_window` flake | PASS (2026-11-29, linux-x86_64) |
| Weld acceptance tests | Validator/Runtime | linux-x86_64 | `build-slot cargo test -p morf-scene --test material_welding` | `a_welded_pair_is_one_shape_painted_once`, `an_apart_child_stays_out_of_the_weld`, `lift_steps_from_what_it_sits_on` pass | PASS (2026-11-29, linux-x86_64) |
| Callers migrated | Compile/ABI | linux-x86_64 | `BUILD_SLOT_NO_BLAZE=1 build-slot cargo check -p kurv-editor` / `-p buffr-editor` / `-p kontra-ui` | Exit 0 | PASS (2026-11-29, linux-x86_64) |

## Unverified Boundaries & Promotion Gate

None — all verification tiers execute on the current host.

## Non-goals
Changing the union, fillet or weld engines. Renaming the `morf-weld` crate.
