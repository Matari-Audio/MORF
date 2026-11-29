<!-- graft:start -->
## Graft — repo context graph

This repo is indexed in `graft/`: small linked markdown nodes that explain each
system and carry exact file:line spans, kept in sync with the code through git.

For ANY task here — understanding how something works, finding where code lives,
or scoping a change — get context from the graph before grepping or opening
source files. Re-ask freely (it's cheap) and reuse literal identifiers you
already have (symbol, error string, file name) as the query. New to this repo?
Run `graft map` first — a token-budgeted orientation (dir clusters, hubs,
hotspots), no LLM, no key.

- Run `graft ask "<your question>" --source` → ranked nodes with the relevant
  code spans inlined (each hit's ≤8-line crux by default; `--full` for whole
  definitions when the crux isn't enough). Match the tool to the task shape:
  for understanding or editing, the top node IS the answer — cite its
  `covers:` file:line spans and edit straight from `--source`. For
  exhaustive tasks ("every occurrence / every caller of this pattern"), ranked
  results are top-N, not complete — run `graft grep "<literal>"` instead
  (exhaustive over indexed files, grouped by enclosing symbol), falling back
  to raw `grep -rn` only for unindexed files.
- `graft skeleton <file>` → every definition's signature + span, ~10× cheaper
  than reading the file; use it to skim an API surface.
- `graft callers <symbol>` gives precomputed, exact edges — who calls this.
  Add `--direction out` for what it calls, or `--depth N` to walk
  transitively for the full blast radius. For structural questions, skip
  ranking and use this directly.
- Or browse: `graft/INDEX.md` lists every node; follow the links.
- Monorepos and folders of multiple repos rank fairly across sub-projects —
  hits carry `[scope/]` labels naming which one they're from. Narrow with
  `graft ask "<task>" --in <scope>/` once you know where you're working.

If a returned span is truncated ("+N more lines"), open the file at that exact
range before finalizing. Only open source files when a node genuinely lacks a
needed detail, and then at the exact file:line the node points to — never
re-read whole files.

After big code changes, refresh the graph with `graft build` (deterministic,
no API key, $0).
<!-- graft:end -->

## Writing MORF UI

Load the `morf-ui` skill (`/.claude/skills/morf-ui/SKILL.md` at the monorepo
root) before writing or editing UI. The long form is
[docs/GUIDE.md](docs/GUIDE.md); welding is in
[docs/MATERIAL-WELDING.md](docs/MATERIAL-WELDING.md). Both are doctests:
`build-slot cargo test -p morf --doc` compiles every `rust` block.

## Checking your UI work headlessly

`morf-headless` runs any editor with no window and no GPU, on the CPU renderer and
a fixed virtual clock (step `k` is `k/fps` seconds; no wall time is read), so the
same command gives byte-identical PNGs and JSON. Look at pixels and trees instead
of guessing. Flags follow Rune's agent tooling.

```sh
cargo run -p morf-preview -- --list-scenes
cargo run -p morf-preview -- --scene widgets --snap w.png --scale 2 --theme light   # pixels
cargo run -p morf-preview -- --scene widgets --tree tree.json                        # ids, roles, rects, state
```

Scripts are `[{"t": 0.4, "type": "click", "key": "bypass"}, ...]` (`move down up click
double-click drag wheel key text mark wait`; target by `"key"` = element id or `x`/`y`
in logical units). One hand: a press may not start before the previous gesture
releases, and every time and duration stays within an hour. The JSON report on stdout lists the begin/end parameter gestures and
value changes the script caused. The trace has one line per frame: ids whose frame,
paint or state changed, springs in flight, `animating`. Add it to your own editor with
`Scene::new(name, size, ui, |ui| build(ui))` and `std::process::exit(morf_headless::main(vec![scene]))`;
see `crates/morf-headless/src/lib.rs`.

