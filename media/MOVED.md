# Moved paths

The media crates left the root workspace for `media/`, their own workspace
(see docs/DSL-V2.md, "Structure changes"). One line per move, old → new, for
`morf-migrate` and anyone with an old checkout.

| Old path | New path |
| --- | --- |
| `crates/morf-stage` | `media/morf-stage` |
| `crates/morf-reel` | `media/morf-reel` |
| `crates/morf-motion-bridge` | `media/morf-motion-bridge` |
| `tools/morf-motion` | `tools/film` |

`tools/morf-motion` was renamed (not moved into media/) so it stops colliding
with the `morf-motion` spring crate. Build media crates with
`cargo build --manifest-path media/Cargo.toml -p <crate>`; their workspace
dependency keys (`morf-stage.workspace = true`, ...) are unchanged.
