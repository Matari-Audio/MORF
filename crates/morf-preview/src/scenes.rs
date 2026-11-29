//! The gallery contents: one `PreviewScene` per thing worth looking at.
//! Adding one is a struct and a line in [`all`].

use std::sync::Arc;

use morf::geometry::Path;
use morf::prelude::*;

pub trait PreviewScene {
    fn name(&self) -> &'static str;
    /// One line on what the scene is supposed to prove.
    fn about(&self) -> &'static str;
    /// The specimen. Built every frame like everything else, so a control
    /// that moved is simply visible next frame.
    fn specimen(&mut self, ui: &mut Ui) -> El;
    /// Sidebar rows under the description.
    fn controls(&mut self, _ui: &mut Ui) -> Vec<El> {
        Vec::new()
    }
    /// What the host just put on the clipboard, for a scene that shows it.
    fn clipboard(&mut self, _s: &str) {}
    /// A typed character; `true` if the scene used it.
    fn key(&mut self, _c: char) -> bool {
        false
    }
    /// Geometry drawn over the surface named `key`, in its local space.
    fn overlay(&self) -> Option<(&'static str, Path)> {
        None
    }
}

pub fn all() -> Vec<Box<dyn PreviewScene>> {
    vec![
        Box::new(PillTab),
        Box::new(ConstantThickness),
        Box::new(SegmentedRow),
        Box::new(Widgets::default()),
        Box::new(GlyphAxes::new()),
        Box::new(Scrolling::default()),
        Box::new(Fields::default()),
        Box::new(Picker::default()),
        Box::new(OklchScene::default()),
        Box::new(Tips::default()),
        Box::new(Curve::default()),
        Box::new(CurveEditor::default()),
        Box::new(BinSpectrum::default()),
        Box::new(Hits::default()),
        Box::new(Swap::default()),
        Box::new(Images::new()),
        Box::new(Wrapping::default()),
        Box::new(Aligned),
        Box::new(Motion::default()),
        Box::new(Cells),
        Box::new(Select::default()),
        Box::new(Gestures::default()),
        Box::new(Switched::default()),
        Box::new(Editor),
        Box::new(Effects),
        Box::new(CanvasPaint),
        Box::new(Frosted),
        Box::new(Rails),
    ]
}

/// Words up a rail and tick labels at data shares of a plot, all intrinsic.
pub struct Rails;
impl PreviewScene for Rails {
    fn name(&self) -> &'static str {
        "Rails and ticks"
    }
    fn about(&self) -> &'static str {
        "caption(..).turn(Turn::Ccw) reads bottom to top and its rail is as wide as the line is tall. Tick labels sit at a share of the plot with .at_pct(x, y); the plot is padded per axis in tokens, .pad((S, Xs))."
    }
    fn specimen(&mut self, _: &mut Ui) -> El {
        rails()
    }
}

/// The tree [`Rails`] shows, shared with its test.
pub fn rails() -> El {
    let rail = col(
        ["stereo", "tilt", "scale"].map(|w| caption(w).turn(Turn::Ccw).id(format!("rail.{w}")))
    )
    .gap(M)
    .pad((Xs, S))
    .radius(8.0)
    .fill(Role::Raised)
    .id("rail");
    let mut plot = vec![block(320.0, 160.0).radius(6.0).fill(Role::Field)];
    for (i, pct) in [0, 25, 50, 75, 100].into_iter().enumerate() {
        // Under the plot's bottom edge, centred on the share; the ends
        // overhang, as a tick label should.
        plot.push(
            caption(format!("{pct}%"))
                .anchor(Align::Center, Align::End)
                .at_pct(pct, 100)
                .offset(0, -2)
                .id(format!("tick.x{i}")),
        );
        plot.push(
            block(1.0, 160.0)
                .fill(Role::Dim)
                .anchor(Align::Center, Align::Start)
                .at_pct(pct, 0),
        );
    }
    plot.push(
        caption("37%")
            .fill(Role::Primary)
            .anchor(Align::Center, Align::Start)
            .at_pct(37, 0)
            .offset(0, 4)
            .id("tick.mark"),
    );
    let plot = stack(plot).pad((S, Xs)).id("plot");
    row![rail, plot]
        .gap(L)
        .pad(L)
        .align(Align::Start)
        .fill(Role::Surface)
        .id("rails")
}

/// A modal over a busy panel. The dim is `.backdrop_blur`, so the panel goes
/// soft under it instead of staying sharp behind the scrim.
pub struct Frosted;
impl PreviewScene for Frosted {
    fn name(&self) -> &'static str {
        "Frosted modal"
    }
    fn about(&self) -> &'static str {
        "A translucent dim with .backdrop_blur(8.): what was painted under it paints again through a Gaussian, clipped to the dim. The dialog on top stays sharp."
    }
    fn specimen(&mut self, _: &mut Ui) -> El {
        let tile = |i: usize| {
            row([text(format!("ch {i}"))])
                .size(96.0, 56.0)
                .center()
                .radius(10.0)
                .fill(Color::oklch(0.72, 0.16, (i * 47 % 360) as f32))
                .stroke(Role::Ink)
        };
        let busy = grid(6, (0..24).map(tile)).gap(S).pad(S).id("busy");
        let button = |label: &str, fill: Role| {
            row([text(label.to_owned())])
                .pad(10.0)
                .radius(8.0)
                .fill(fill)
        };
        let dialog = col([
            text("Discard this take?"),
            text("Everything since the last save is lost.").fill(Role::Dim),
            row([
                button("Keep", Role::Raised),
                button("Discard", Role::Primary),
            ])
            .gap(S),
        ])
        .gap(S)
        .pad(24.0)
        .radius(16.0)
        .fill(Role::Surface)
        .elevation(Elevation::Floating)
        .id("dialog");
        let dim = stack([dialog])
            .full()
            .center()
            .fill(Color::oklcha(0.0, 0.0, 0.0, 0.45))
            .backdrop_blur(8.0)
            .id("dim");
        stack([busy, dim]).id("frosted")
    }
}

/// A tab welded to a panel: unioned sharp, filleted after, with a shell
/// derived from the merged outline.
pub struct PillTab;
impl PreviewScene for PillTab {
    fn name(&self) -> &'static str {
        "Pill tab + panel"
    }
    fn about(&self) -> &'static str {
        "Boolean union first, fillets second. The inner shell is a parallel offset of the merged outline."
    }
    fn specimen(&mut self, _: &mut Ui) -> El {
        let control = |id: &str| block(28.0, 28.0).pill().fill(Role::Primary).id(id);
        let tab = col([control("plus"), control("phase"), control("warp")])
            .gap(10.0)
            .pad(22.0)
            .min_w(92.0)
            .align(Align::Center)
            .id("tab")
            .shell(12.0, Role::Raised);
        col([tab, block(520.0, 230.0).id("panel")])
            .align(Align::Start)
            .id("pill")
            .weld()
            .fill(Role::Surface)
    }
}

/// Three shells off one card. Every gap measures the same all the way round:
/// radius 28 − 12 = 16, exactly, not "child radius = parent radius".
pub struct ConstantThickness;
impl PreviewScene for ConstantThickness {
    fn name(&self) -> &'static str {
        "Constant thickness"
    }
    fn about(&self) -> &'static str {
        "Each ring is a parallel offset of the ring outside it."
    }
    fn specimen(&mut self, _: &mut Ui) -> El {
        block(320.0, 220.0)
            .radius(28.0)
            .fill(Role::Raised)
            .shell(12.0, Role::Field)
            .shell(12.0, Role::Raised)
            .shell(12.0, Role::Field)
            .id("card")
    }
}

/// Four flush cells welded into one outline: interior edges vanish, the
/// junctions go concave instead of pinching.
pub struct SegmentedRow;
impl PreviewScene for SegmentedRow {
    fn name(&self) -> &'static str {
        "Segmented row"
    }
    fn about(&self) -> &'static str {
        "One .segmented(): the gap closes, every seam goes square, and the strip's own corner rounds the two ends."
    }
    fn specimen(&mut self, _: &mut Ui) -> El {
        row((0..4).map(|i| {
            block(70.0, 44.0)
                .fill(if i == 1 { Role::Primary } else { Role::Raised })
                .id(format!("cell-{i}"))
        }))
        .radius(22.0)
        .segmented()
        .id("strip")
    }
}

/// The controls a plugin is made of, each a composition of flex shares.
pub struct Widgets {
    cutoff: f64,
    res: f64,
    gain: f64,
    bypass: bool,
    clicks: usize,
    depth: f64,
    mix: f64,
    freq: f64,
}
impl Default for Widgets {
    fn default() -> Self {
        Self {
            cutoff: 0.0,
            res: 0.0,
            gain: 0.0,
            bypass: false,
            clicks: 0,
            depth: 0.6,
            mix: 0.4,
            freq: 1000.0,
        }
    }
}

/// A frequency read and typed in its units (`1.2k`, `440 Hz`). Built once;
/// each frame clones it, sharing the closures.
static HZ: std::sync::LazyLock<Domain> = std::sync::LazyLock::new(|| {
    Domain::new(20.0..=20_000.0)
        .default(1000.0)
        .format(|v| {
            if v >= 1000.0 {
                format!("{:.1} kHz", v / 1000.0)
            } else {
                format!("{v:.0} Hz")
            }
        })
        .parse(|s| {
            let s = s.trim();
            let s = s.strip_suffix("Hz").unwrap_or(s).trim();
            match s.strip_suffix(['k', 'K']) {
                Some(k) => k.trim().parse::<f64>().ok().map(|k| k * 1000.0),
                None => s.parse().ok(),
            }
        })
});
impl PreviewScene for Widgets {
    fn name(&self) -> &'static str {
        "Widgets"
    }
    fn about(&self) -> &'static str {
        "Knob, slider, toggle, button. No thumb is placed: it sits where two flex weights put it."
    }
    fn specimen(&mut self, ui: &mut Ui) -> El {
        let Response {
            el: go,
            changed: clicked,
        } = button(ui, "go", "Trigger");
        self.clicks += usize::from(clicked);
        col([
            row([
                knob(ui, "cutoff", "Cutoff", &mut self.cutoff, 0.0..=1.0)
                    .el
                    .into_el(),
                knob(ui, "res", "Res", &mut self.res, 0.0..=1.0)
                    .el
                    .variant(Variant::Soft)
                    .el(),
            ])
            .gap(L)
            .justify(Justify::Center),
            slider(ui, "gain", "Gain", &mut self.gain, -24.0..=6.0)
                .el
                .into_el(),
            row([
                text("Bypass").fill(Role::Dim),
                toggle(ui, "bypass", "Bypass", &mut self.bypass)
                    .el
                    .into_el(),
                spacer(),
                text(format!("{}×", self.clicks)).fill(Role::Dim),
                go.variant(Variant::Solid).el(),
            ])
            .gap(S)
            .align(Align::Center),
            // Icons on buttons, and a frequency typed in its own units
            // (focus it and press Enter, or double-click it).
            row([
                button(ui, "save", "Save")
                    .icon(sym::SAVE)
                    .variant(Variant::Soft)
                    .size(S)
                    .into_el(),
                icon_button(ui, "lock", "Keep on preset load", sym::LOCK)
                    .variant(Variant::Ghost)
                    .size(S)
                    .into_el(),
                spacer(),
                drag_value(ui, "freq", "Frequency", &mut self.freq, HZ.clone()).into_el(),
            ])
            .gap(S)
            .align(Align::Center),
            // Dials that fill their cells: weights 2 and 1 give a hero dial
            // twice the small one: the clean look and the gradient ring.
            row([
                knob(ui, "depth", "Depth", &mut self.depth, 0.0..=1.0)
                    .look(Knob::clean())
                    .fill_cell()
                    .flex(2)
                    .into_el(),
                knob(ui, "mix", "Mix", &mut self.mix, 0.0..=1.0)
                    .look(Knob::gradient_ring())
                    .fill_cell()
                    .flex(1)
                    .into_el(),
            ])
            .gap(S)
            .align(Align::End)
            .h(200),
        ])
        .gap(M)
        .pad(L)
        .w(300.0)
        .radius(20.0)
        .fill(Role::Surface)
        .id("widgets")
    }
}

/// A glyph as geometry, re-derived from the font at whatever axis position
/// the sliders are at. Point `MORF_PREVIEW_FONT` at a variable font for axes.
type Axis = (String, f64, f64, f64);

pub struct GlyphAxes {
    font: Font,
    source: String,
    glyph: char,
    size: f64,
    /// `(tag, min, max, value)` per axis the face declares.
    axes: Vec<Axis>,
}
impl GlyphAxes {
    const CARD: f64 = 320.0;

    fn axes(font: &Font) -> Vec<Axis> {
        morf_text::axes(font)
            .into_iter()
            // A hidden axis is the designer's internal knob, not a slider.
            .filter(|a| !a.hidden)
            .map(|a| (a.tag, a.min.into(), a.max.into(), a.default.into()))
            .collect()
    }
    fn load_font(
        requested: Option<(String, std::io::Result<Vec<u8>>)>,
    ) -> (Font, String, Vec<Axis>) {
        let fallback = |source| {
            let font = Font::new(epaint_default_fonts::HACK_REGULAR)
                .expect("bundled Hack font must be valid");
            let axes = Self::axes(&font);
            (font, source, axes)
        };
        match requested {
            Some((path, Ok(bytes))) => match Font::new(bytes) {
                Ok(font) => {
                    let axes = Self::axes(&font);
                    (font, path, axes)
                }
                Err(e) => fallback(format!("{path}: {e} — using Hack")),
            },
            Some((path, Err(e))) => fallback(format!("{path}: {e} — using Hack")),
            None => fallback("Hack (static) — set MORF_PREVIEW_FONT for axes".to_owned()),
        }
    }
    pub fn new() -> Self {
        let requested = std::env::var_os("MORF_PREVIEW_FONT")
            .map(|p| (p.to_string_lossy().into_owned(), std::fs::read(&p)));
        let (font, source, axes) = Self::load_font(requested);
        Self {
            font,
            source,
            glyph: 'a',
            size: 220.0,
            axes,
        }
    }
}
impl PreviewScene for GlyphAxes {
    fn name(&self) -> &'static str {
        "Glyph axes"
    }
    fn about(&self) -> &'static str {
        "A variable-font outline rebuilt as geometry at every axis position. Type to change the glyph."
    }
    fn specimen(&mut self, _: &mut Ui) -> El {
        block(Self::CARD, Self::CARD)
            .radius(24.0)
            .fill(Role::Raised)
            .id("glyph-card")
    }
    fn controls(&mut self, ui: &mut Ui) -> Vec<El> {
        let mut rows = vec![
            text(self.source.clone()).fill(Role::Dim),
            slider(ui, "size", "size", &mut self.size, 24.0..=400.0)
                .el
                .into_el(),
        ];
        if self.axes.is_empty() {
            rows.push(text("no variation axes").fill(Role::Dim));
        }
        for (tag, min, max, value) in &mut self.axes {
            rows.push(slider(ui, &**tag, tag, value, *min..=*max).el.into_el());
        }
        rows
    }
    fn key(&mut self, c: char) -> bool {
        let printable = !c.is_control();
        if printable {
            self.glyph = c;
        }
        printable
    }
    fn overlay(&self) -> Option<(&'static str, Path)> {
        let settings: Vec<(&str, f32)> = self
            .axes
            .iter()
            .map(|(t, _, _, v)| (t.as_str(), *v as f32))
            .collect();
        let path =
            morf_text::glyph_path(&self.font, self.glyph, self.size, &settings, 0.05).ok()?;
        let b = morf::geometry::bounds(path.flatten(0.05, 250_000).ok()?.concat())?;
        let centre = morf::geometry::Vec2::new(
            Self::CARD / 2.0 - (b.x0 + b.x1) / 2.0,
            Self::CARD / 2.0 - (b.y0 + b.y1) / 2.0,
        );
        Some(("glyph-card", path.rigid_transform(centre, 0.0).ok()?))
    }
}

/// Forty rows in a fixed box: the wheel moves the innermost surface whose
/// content overflows, and the clip keeps hits off the rows it hides.
pub struct Scrolling {
    gains: Vec<f64>,
}
impl Default for Scrolling {
    fn default() -> Self {
        Self {
            gains: vec![0.0; 40],
        }
    }
}
impl PreviewScene for Scrolling {
    fn name(&self) -> &'static str {
        "Scroll"
    }
    fn about(&self) -> &'static str {
        "A .scroll() column taller than its box, with a .mask() fade over the last rows and .sticky() section headers that hold the top edge until their section ends. The wheel picks the surface under the pointer; a hit outside the clip is not a hit."
    }
    fn specimen(&mut self, ui: &mut Ui) -> El {
        // Eight bands to a section, each behind a header that rides the top
        // edge of the viewport while its own bands are still in it.
        let sections: Vec<El> = self
            .gains
            .chunks_mut(8)
            .enumerate()
            .map(|(s, bands)| {
                let rows = bands.iter_mut().enumerate().map(|(j, g)| {
                    let i = s * 8 + j;
                    slider(
                        ui,
                        format!("band-{i}"),
                        &format!("band {i}"),
                        g,
                        -24.0..=6.0,
                    )
                    .el
                    .into_el()
                });
                let head = body(format!("octave {s}"))
                    .w(Len::Pct(100.))
                    .pad((0., 4.))
                    .fill(Role::Surface)
                    .sticky();
                col(std::iter::once(head).chain(rows)).gap(S)
            })
            .collect();
        // Source-atop, so the ramp paints the surface colour back over the
        // rows at the bottom edge: the list reads as fading out under it.
        let fade = Gradient::linear(
            180.0,
            [
                (0.82, Role::Surface.alpha(0.0)),
                (1.0, Role::Surface.into()),
            ],
        );
        let bands = col(sections)
            .gap(M)
            .pad(M)
            .scroll()
            .size(320.0, 340.0)
            .radius(16.0)
            .fill(Role::Surface)
            .mask(fade)
            .id("scroll");
        // No fade here, so the bar reads the whole way down; and a row, whose
        // bar runs along the bottom edge.
        let presets = col((0..30).map(|i| text(format!("preset {i:02}")).pad((8.0, 4.0))))
            .pad(S)
            .scroll()
            .size(160.0, 340.0)
            .radius(16.0)
            .fill(Role::Surface)
            .id("presets");
        let tags = row((0..24).map(|i| {
            // A text node's fill is its ink, so the chip is a box around it.
            row([text(format!("tag {i}"))])
                .pad(S)
                .radius(8.0)
                .fill(Role::Raised)
        }))
        .gap(S)
        .pad(S)
        .scroll()
        .size(496.0, 56.0)
        .radius(12.0)
        .fill(Role::Surface)
        .id("tags");
        col([row([bands, presets]).gap(M), tags]).gap(M)
    }
}

/// Two fields and a label reading the first one back.
#[derive(Default)]
pub struct Fields {
    name: String,
    note: String,
    notes: Option<String>,
    submits: usize,
}
impl PreviewScene for Fields {
    fn name(&self) -> &'static str {
        "Text"
    }
    fn about(&self) -> &'static str {
        "Type, select, edit. Notes wrap; ctrl+Enter submits."
    }
    fn specimen(&mut self, ui: &mut Ui) -> El {
        let name = text_input(ui, "field-name", &mut self.name).el;
        let note = text_input(ui, "field-note", &mut self.note).el;
        let notes = self.notes.get_or_insert_with(|| {
            "A take recorded at 120 BPM, trimmed to the second chorus.\n\nWrapped lines, Up and Down between them, and the wheel scrolls past the fourth row once there is more to read than fits.".to_owned()
        });
        let opts = TextOpts {
            newline: Newline::Enter,
            rows: 4,
            ..TextOpts::default()
        };
        let Response {
            el: notes,
            changed: edit,
        } = text_edit(ui, "field-notes", notes, opts);
        self.submits += usize::from(edit.submitted);
        col([
            body("name"),
            name,
            body("note"),
            note,
            body("notes"),
            notes,
            text(format!("name = {}, submitted {}x", self.name, self.submits)).fill(Role::Dim),
        ])
        .gap(S)
        .pad(L)
        .w(320.0)
        .radius(16.0)
        .fill(Role::Surface)
        .id("fields")
    }
}

/// A colour picker and two drag values reading back what they hold.
pub struct Picker {
    tint: Color,
    bpm: f64,
    gain: f64,
}
impl Default for Picker {
    fn default() -> Self {
        Self {
            tint: Color::srgba(0.25, 0.55, 0.95, 0.8),
            bpm: 120.0,
            gain: -6.0,
        }
    }
}
#[derive(Default)]
pub struct OklchScene {
    picker: OklchPicker,
}
impl PreviewScene for OklchScene {
    fn name(&self) -> &'static str {
        "OKLCH picker"
    }
    fn about(&self) -> &'static str {
        "Four layouts, four formats, one OKLCH color."
    }
    fn specimen(&mut self, ui: &mut Ui) -> El {
        oklch_picker(ui, "oklch", &mut self.picker).el
    }
}

impl PreviewScene for Picker {
    fn name(&self) -> &'static str {
        "Picker"
    }
    fn about(&self) -> &'static str {
        "Drag the square and strips. Drag a number, double-click to type."
    }
    fn specimen(&mut self, ui: &mut Ui) -> El {
        let picker = color_picker(ui, "pick-tint", &mut self.tint, ColorOpts { alpha: true }).el;
        let bpm = drag_value(ui, "pick-bpm", "Tempo", &mut self.bpm, 20.0..=300.0).el;
        let bpm = bpm.value_text(format!("{:.1} BPM", self.bpm));
        let gain = drag_value(ui, "pick-gain", "Gain", &mut self.gain, -60.0..=12.0).el;
        col([
            picker,
            row([body("tempo"), bpm.el(), body("gain"), gain.el()])
                .gap(S)
                .align(Align::Center),
        ])
        .gap(M)
        .pad(L)
        .radius(16.0)
        .fill(Role::Surface)
        .id("picker")
    }
}

/// Tips come due after a rest the user picks, or never; the third button
/// holds a float open instead: an ordinary child of the card, so it reflows
/// with it. The delay select wears the card's own plate chrome.
#[derive(Default)]
pub struct Tips {
    /// 0 is off; then quick, normal, slow.
    delay: usize,
}
impl PreviewScene for Tips {
    fn name(&self) -> &'static str {
        "Tooltip"
    }
    fn about(&self) -> &'static str {
        "Rest on a button for a tip, after the delay picked below (or never). Hold the last one and the menu drops in under it -- nothing is placed."
    }
    fn specimen(&mut self, ui: &mut Ui) -> El {
        const DELAYS: [&str; 4] = ["Normal tips", "Quick tips", "Slow tips", "No tips"];
        let delay = select(ui, "tip-delay", &DELAYS, &mut self.delay)
            .variant(Variant::Outline)
            .size(S)
            .radius(12.0);
        ui.set_tips(match self.delay {
            1 => TipPolicy::After(0.15),
            2 => TipPolicy::After(1.2),
            3 => TipPolicy::Off,
            _ => TipPolicy::default(),
        });
        let save = button(ui, "tip-save", "Save").el;
        let revert = button(ui, "tip-revert", "Revert").el;
        let more = button(ui, "tip-more", "Hold for more").el;
        let (save, revert, more) = (
            save.el(),
            revert.variant(Variant::Outline).el(),
            more.variant(Variant::Ghost).el(),
        );
        let held = ui.get("tip-more").held;
        // The menu is an ordinary child under the button that opened it, not a
        // float at a hand-measured offset: .gap(M) supplies the distance, so a
        // fourth button or a different spacing scale reflows it.
        let card = col([
            save.tip("Write the preset to disk"),
            revert.tip("Throw away every edit since the last save"),
            more,
            delay.into_el(),
        ])
        .when(held, |c| {
            c.push(
                col([text("Rename"), text("Duplicate"), text("Delete")])
                    .gap(S)
                    .pad(M)
                    .radius(12.0)
                    .fill(Role::Raised)
                    .id("tips-menu"),
            )
        })
        .gap(M)
        .pad(L)
        .w(260.0)
        .radius(16.0)
        .fill(Role::Surface)
        .id("tips-card");
        stack([card]).id("tips")
    }
}

/// A response curve drawn as cubics inside a canvas, re-derived every frame
/// from the cutoff below it.
pub struct Curve {
    cutoff: f64,
}
impl Default for Curve {
    fn default() -> Self {
        Self { cutoff: 0.45 }
    }
}
impl PreviewScene for Curve {
    fn name(&self) -> &'static str {
        "Canvas"
    }
    fn about(&self) -> &'static str {
        "canvas(|size| ..) hands the renderer raw Draws. The knee follows the slider; nothing is cached."
    }
    fn specimen(&mut self, ui: &mut Ui) -> El {
        let t = self.cutoff.clamp(0.08, 0.92);
        let plot = canvas(move |size| {
            let (w, h) = (size.width, size.height);
            let x = w * t;
            let path = Path::default()
                .move_to(Point::new(0.0, h * 0.55))
                .cubic_to(
                    Point::new(x * 0.5, h * 0.55),
                    Point::new(x * 0.7, h * 0.14),
                    Point::new(x, h * 0.22),
                )
                .cubic_to(
                    Point::new(x + (w - x) * 0.18, h * 0.30),
                    Point::new(x + (w - x) * 0.35, h * 0.96),
                    Point::new(w, h * 0.98),
                );
            vec![Draw::stroke(path, Role::Primary, 2.5)]
        })
        .size(320.0, 160.0)
        .radius(12.0)
        .fill(Role::Field);
        col([
            plot,
            slider(ui, "knee", "Cutoff", &mut self.cutoff, 0.0..=1.0)
                .el
                .into_el(),
        ])
        .gap(M)
        .pad(L)
        .radius(16.0)
        .fill(Role::Surface)
        .id("curve")
    }
}

/// The curve editor over `morf_motion::Curve`: knots and tension handles are
/// the canvas's own hit shapes, and the drag lands on the model.
#[derive(Default)]
pub struct CurveEditor {
    env: morf::scene::curve::Curve,
    last: Option<CurveEdit>,
}
impl PreviewScene for CurveEditor {
    fn name(&self) -> &'static str {
        "Curve"
    }
    fn about(&self) -> &'static str {
        "curve(ui, id, &mut Curve): drag a knot or a tension handle. Shift is the fine drag, Alt at the press locks an axis, and a knot clamps between its neighbours."
    }
    fn specimen(&mut self, ui: &mut Ui) -> El {
        let Response {
            el: plot,
            changed: edit,
        } = curve(ui, "env", &mut self.env);
        self.last = edit.or(self.last);
        let over = ui.tag("env").map(str::to_owned);
        let readout = match (&over, self.last) {
            (Some(t), _) => format!("over {t}"),
            (None, Some(CurveEdit::Point(i))) => format!("last moved knot {i}"),
            (None, Some(CurveEdit::Tension(j, h))) => format!("last bent segment {j} ({h:?})"),
            (None, None) => "drag a knot".to_owned(),
        };
        col([
            plot.size(320.0, 180.0).radius(12.0).fill(Role::Field),
            row([
                text(readout).fill(Role::Dim),
                spacer(),
                text(format!("f(0.5) = {:.2}", self.env.evaluate(0.5))).fill(Role::Dim),
            ]),
        ])
        .gap(M)
        .pad(L)
        .w(360.0)
        .radius(16.0)
        .fill(Role::Surface)
        .id("curve-editor")
    }
}

/// The bin display over a 64-partial saw: paint the bars, and watch a live
/// overlay ride over what was authored.
pub struct BinSpectrum {
    authored: Vec<f32>,
    selected: usize,
    /// The ping-pong target the ripple's tween chases, so the scene keeps
    /// asking for another frame.
    target: f64,
    log: bool,
}
impl Default for BinSpectrum {
    fn default() -> Self {
        Self {
            authored: (1..=64).map(|h| 1.0 / h as f32).collect(),
            selected: 0,
            target: 1.0,
            log: false,
        }
    }
}
impl PreviewScene for BinSpectrum {
    fn name(&self) -> &'static str {
        "Bins"
    }
    fn about(&self) -> &'static str {
        "bins(ui, id, &mut Bins): draw across the bars to paint an additive spectrum. Shift is fine, a secondary click resets one, and with the focus here the arrows select and nudge. The cap line is the live level an operator chain would produce."
    }
    fn controls(&mut self, ui: &mut Ui) -> Vec<El> {
        vec![
            row![
                caption("Log axis"),
                spacer(),
                toggle(ui, "bins-log", "Log axis", &mut self.log)
                    .el
                    .size(S)
                    .el(),
            ]
            .align(Align::Center),
        ]
    }
    fn specimen(&mut self, ui: &mut Ui) -> El {
        // A tween that flips its target on arrival: the ripple never settles,
        // so `frame.animating` stays true without a clock of its own.
        let phase = ui.tween("bins-ripple", self.target);
        if (phase - self.target).abs() < 0.02 {
            self.target = 1.0 - self.target;
        }
        let live: Vec<f32> = self
            .authored
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let w = (phase * std::f64::consts::TAU + i as f64 * 0.4).sin() * 0.5 + 0.5;
                (f64::from(*v) * (0.2 + 0.8 * w)) as f32
            })
            .collect();
        let mut model = Bins {
            authored: &mut self.authored,
            live: Some(&live),
            x: if self.log {
                BinAxis::Log
            } else {
                BinAxis::Linear
            },
            selected: Some(self.selected),
            ..Bins::default()
        };
        let hovered = bins_hover(ui, "spectrum", &model);
        // The widget paints, resets and selects in `model`; the selection
        // comes back out for the readout.
        let plot = bins(ui, "spectrum", &mut model).el;
        self.selected = model.selected.unwrap_or(self.selected);
        // The readout is the caller's: the widget hands back an index and
        // this scene knows the partials are harmonics of 110 Hz.
        let shown = hovered.unwrap_or(self.selected);
        let level = self.authored.get(shown).copied().unwrap_or(0.0);
        let readout = format!(
            "partial {} — {:.0} Hz — {level:.2}",
            shown + 1,
            110.0 * (shown + 1) as f64
        );
        col([
            plot.size(360.0, 150.0).radius(12.0).fill(Role::Field),
            row([
                text(readout).fill(Role::Dim),
                spacer(),
                text(if hovered.is_some() {
                    "hovering"
                } else {
                    "selected"
                })
                .fill(Role::Dim),
            ]),
        ])
        .gap(M)
        .pad(L)
        .w(400.0)
        .radius(16.0)
        .fill(Role::Surface)
        .id("bin-spectrum")
    }
}

/// A canvas whose drawn geometry is its hit geometry: the ring responds
/// inside the ring, and the hole it leaves does not.
#[derive(Default)]
pub struct Hits {
    held: Option<usize>,
}
fn circle(c: Point, r: f64, rev: bool) -> impl Iterator<Item = Point> {
    (0..64).map(move |i| {
        let k = if rev { 64 - i } else { i };
        let a = std::f64::consts::TAU * f64::from(k) / 64.0;
        Point::new(c.x + r * a.cos(), c.y + r * a.sin())
    })
}
/// Outer circle one way round, inner the other, so the hole is outside
/// under the non-zero rule the renderer fills by -- and the hit test that
/// reads the same path agrees with what you can see.
fn ring(c: Point, outer: f64, inner: f64) -> Path {
    let mut p = Path::polyline(circle(c, outer, false), true);
    for (i, q) in circle(c, inner, true).enumerate() {
        p = if i == 0 { p.move_to(q) } else { p.line_to(q) };
    }
    p.close()
}
impl PreviewScene for Hits {
    fn name(&self) -> &'static str {
        "Canvas hits"
    }
    fn about(&self) -> &'static str {
        "Draw::tag makes a drawn shape a hit shape. The ring lights only inside the ring; each knot answers for itself; the hole is not the dial."
    }
    fn specimen(&mut self, ui: &mut Ui) -> El {
        let tag = ui.tag("dial").map(str::to_owned);
        if ui.get("dial").pressed {
            self.held = tag
                .as_deref()
                .and_then(|t| t.strip_prefix("knot-"))
                .and_then(|n| n.parse().ok());
        }
        let (lit, held) = (tag.clone(), self.held);
        let dial = canvas(move |size| {
            let c = Point::new(size.width / 2.0, size.height / 2.0);
            let band = ring(c, 70.0, 44.0);
            let mut draws = vec![
                Draw::fill(
                    band,
                    if lit.as_deref() == Some("band") {
                        Role::Primary
                    } else {
                        Role::Field
                    },
                )
                .tag("band"),
            ];
            for i in 0..3usize {
                let a = std::f64::consts::TAU * i as f64 / 3.0;
                let at = Point::new(c.x + 57.0 * a.cos(), c.y + 57.0 * a.sin());
                let knot = format!("knot-{i}");
                let on = held == Some(i) || lit.as_deref() == Some(&*knot);
                draws.push(
                    Draw::fill(
                        Path::polyline(circle(at, 9.0, false), true),
                        if on { Role::Ink } else { Role::Dim },
                    )
                    .tag(knot),
                );
            }
            draws
        })
        .square(200.0)
        .radius(100.0)
        .id("dial");
        col([
            dial,
            text(match (&tag, self.held) {
                (Some(t), _) => format!("over {t}"),
                (None, Some(i)) => format!("last grabbed knot-{i}"),
                (None, None) => "over nothing".to_owned(),
            })
            .fill(Role::Dim),
        ])
        .gap(M)
        .pad(L)
        .align(Align::Center)
        .radius(20.0)
        .fill(Role::Surface)
        .id("hits")
    }
}

/// Three pills. Drag one onto another and they trade labels.
pub struct Swap {
    labels: [String; 3],
}
impl Default for Swap {
    fn default() -> Self {
        Self {
            labels: ["Osc".into(), "Filter".into(), "Amp".into()],
        }
    }
}
impl Swap {
    fn slot(id: &str) -> Option<usize> {
        id.strip_prefix("pill-")?.parse().ok()
    }
}
impl PreviewScene for Swap {
    fn name(&self) -> &'static str {
        "Drag"
    }
    fn about(&self) -> &'static str {
        "A press captures, a release over another target is a drop. The pill under the drag lights up."
    }
    fn specimen(&mut self, ui: &mut Ui) -> El {
        let swap = ui
            .dropped()
            .and_then(|(a, b)| Some((Self::slot(a)?, Self::slot(b)?)));
        if let Some((a, b)) = swap {
            self.labels.swap(a, b);
        }
        let pills = (0..3).map(|i| {
            let id = format!("pill-{i}");
            let target = ui.get(&id).drop_target;
            let pill = button(ui, &id, &self.labels[i]).el;
            pill.variant(if target {
                Variant::Solid
            } else {
                Variant::Soft
            })
            .size(L)
            .el()
            .cursor(Cursor::Grab)
        });
        row(pills)
            .gap(M)
            .pad(L)
            .radius(16.0)
            .fill(Role::Surface)
            .id("swap")
    }
}

/// A generated image as a fill, twice, and an icon that arrived as a `d`
/// string. Nothing here decodes a file: `Image::rgba` takes the bytes a
/// decoder would have produced, which is the seam a plugin actually has.
pub struct Images {
    image: Arc<Image>,
}
impl Images {
    /// 64x64 straight RGBA, red across, green down, a blue diagonal.
    fn gradient() -> Arc<Image> {
        const N: u32 = 64;
        let mut rgba = Vec::with_capacity((N * N * 4) as usize);
        for y in 0..N {
            for x in 0..N {
                let (x, y) = (x * 255 / (N - 1), y * 255 / (N - 1));
                rgba.extend([x as u8, y as u8, 255 - (x / 2 + y / 2) as u8, 255]);
            }
        }
        Arc::new(Image::rgba(N, N, rgba).expect("64x64x4 bytes"))
    }
    /// An icon exactly as it arrives in an icon set's `d` attribute, drawn
    /// in the 72 px box it is sized for: arcs, relative commands, a close.
    const ICON: &'static str = "M12 12 h48 v40 a8 8 0 0 1 -8 8 h-32 a8 8 0 0 1 -8 -8 Z";
    pub fn new() -> Self {
        Self {
            image: Self::gradient(),
        }
    }
}
impl PreviewScene for Images {
    fn name(&self) -> &'static str {
        "Image"
    }
    fn about(&self) -> &'static str {
        "The icon is a parsed SVG path. The two pills are Fill::Image, uploaded once into Vello's image atlas."
    }
    fn specimen(&mut self, _: &mut Ui) -> El {
        let icon = Path::from_svg_data(Self::ICON).ok();
        let glyph = canvas(move |_| match &icon {
            Some(p) => vec![Draw::fill(p.clone(), Role::Ink)],
            None => Vec::new(),
        })
        .square(72)
        .radius(16.0)
        .fill(Role::Field);
        col([
            row([text("from_svg_data").fill(Role::Dim), spacer(), glyph])
                .gap(M)
                .align(Align::Center),
            block(260.0, 64.0)
                .pill()
                .fill(Fill::Image(self.image.clone(), Fit::Cover))
                .id("img-pill"),
            block(260.0, 120.0)
                .radius(16.0)
                .fill(Fill::Image(self.image.clone(), Fit::Contain))
                .id("img-card"),
            caption("Cover crops, Contain letterboxes; the same buffer on vello_cpu is the snapshot test").fill(Role::Dim),
        ])
        .gap(M)
        .pad(L)
        .radius(20.0)
        .fill(Role::Surface)
        .id("images")
    }
}

/// A paragraph re-wrapped at whatever width the slider says, and a row that
/// breaks into lines instead of overflowing.
/// The same short value in a box reserved for a longer one, and a short
/// paragraph, at each [`TextAlign`].
pub struct Aligned;
impl PreviewScene for Aligned {
    fn name(&self) -> &'static str {
        "Text align"
    }
    fn about(&self) -> &'static str {
        ".text_align places each line across the room its box has: a .reserve(\"10.0\") plate showing 5.0, and every line of a wrapped paragraph."
    }
    fn specimen(&mut self, _: &mut Ui) -> El {
        const PARA: &str = "Each line of a wrapped paragraph is placed on its own.";
        let column = |align: TextAlign, name: &str| {
            col([
                caption(name.to_owned()).fill(Role::Dim),
                row([text("5.0")
                    .reserve("10.0")
                    .text_size(20.0)
                    .text_align(align)])
                .pad((10.0, 4.0))
                .radius(6.0)
                .fill(Role::Field),
                text(PARA).text_align(align).w(130.0),
            ])
            .gap(S)
            .align(Align::Stretch)
            .id(format!("align-{name}"))
        };
        row([
            column(TextAlign::Start, "Start"),
            column(TextAlign::Center, "Center"),
            column(TextAlign::End, "End"),
        ])
        .gap(L)
        .pad(L)
        .radius(20.0)
        .fill(Role::Surface)
        .id("aligned")
    }
}

pub struct Wrapping {
    width: f64,
    lines: f64,
}
impl Default for Wrapping {
    fn default() -> Self {
        Self {
            width: 320.0,
            lines: 0.0,
        }
    }
}
impl PreviewScene for Wrapping {
    fn name(&self) -> &'static str {
        "Wrap"
    }
    fn about(&self) -> &'static str {
        "Text wraps to the room its parent has; .lines(n) caps it. A .wrap() row breaks into lines."
    }
    fn specimen(&mut self, _: &mut Ui) -> El {
        const PARA: &str = "A shell is a parallel inset of the outline before it, so every ring \
            measures the same all the way round, and a weld unions sharp frames before it fillets \
            them. Nothing here is placed absolutely.";
        let cap = self.lines.round() as usize;
        let para = text(PARA).when(cap > 0, |t| t.lines(cap));
        let pills = (0..12).map(|i| {
            row([text(format!("band {i}"))])
                .pad((12.0, 6.0))
                .pill()
                .fill(Role::Raised)
        });
        col([
            para,
            row(pills).gap(S).wrap().id("wrap-row"),
            row([caption("12 px").fill(Role::Dim), title("24 px")])
                .gap(S)
                .baseline()
                .id("wrap-baseline"),
        ])
        .gap(M)
        .pad(L)
        .w(self.width)
        .radius(20.0)
        .fill(Role::Surface)
        .id("wrap")
    }
    fn controls(&mut self, ui: &mut Ui) -> Vec<El> {
        vec![
            slider(ui, "wrap-w", "width", &mut self.width, 160.0..=520.0)
                .el
                .into_el(),
            slider(ui, "wrap-n", "lines (0 = all)", &mut self.lines, 0.0..=6.0)
                .el
                .into_el(),
        ]
    }
}

/// Everything that moves without being told a frame number: a fill that
/// springs to its new role, a frame that glides to where layout moved it, a
/// card that enters and leaves, a shape that morphs when it is renamed, a
/// rack that reorders by identity, and keyframes that land on a time.
#[derive(Default)]
pub struct Motion {
    on: [bool; 4],
    sweep: f64,
    gain: f64,
    last: String,
    wide: bool,
    toast: bool,
    playing: bool,
    rack: Vec<u64>,
}
impl PreviewScene for Motion {
    fn name(&self) -> &'static str {
        "Motion"
    }
    fn about(&self) -> &'static str {
        "Cards spring their fill; the panel glides its frame; Toast enters and leaves; the transport morphs play to pause; the rack reorders by identity; the dots play keyframes."
    }
    fn specimen(&mut self, ui: &mut Ui) -> El {
        if self.rack.is_empty() {
            self.rack = vec![1, 2, 3];
        }
        let cards: Vec<El> = (0..4)
            .map(|i| {
                let id = format!("card-{i}");
                self.on[i] ^= ui.get(&id).clicked;
                block(64.0, 64.0)
                    .radius(14.0)
                    .fill(if self.on[i] {
                        Role::Primary
                    } else {
                        Role::Raised
                    })
                    .animate()
                    .cursor(Cursor::Hand)
                    .id(id)
            })
            .collect();
        // The tween is the whole point: the slider jumps, the sweep glides.
        let t = ui.tween("sweep", self.sweep);
        let pie = canvas(move |size| {
            let r = size.width.min(size.height) / 2.0 - 4.0;
            let c = Point::new(size.width / 2.0, size.height / 2.0);
            let arc = (0..=64).map(|i| {
                let a =
                    -std::f64::consts::FRAC_PI_2 + t * std::f64::consts::TAU * f64::from(i) / 64.0;
                Point::new(c.x + r * a.cos(), c.y + r * a.sin())
            });
            let pts: Vec<Point> = std::iter::once(c).chain(arc).collect();
            vec![Draw::fill(Path::polyline(pts, true), Role::Primary)]
        })
        .square(96)
        .radius(48.0)
        .fill(Role::Field);
        if let Some(e) = ui.edit("mot-gain") {
            self.last = match e {
                Edit::Begin => "begin edit",
                Edit::End => "end edit",
            }
            .to_owned();
        }

        // A panel whose solved frame changes size: it grows, rounded, rather
        // than cutting to the new rectangle.
        self.wide ^= ui.get("mot-panel").clicked;
        let panel = block(if self.wide { 260.0 } else { 120.0 }, 44.0)
            .radius(22.0)
            .fill(Role::Raised)
            .animate_layout()
            .cursor(Cursor::Hand)
            .id("mot-panel");

        // Play and pause are two shapes under one name each; the node
        // morphs between them.
        self.playing ^= ui.get("mot-transport").clicked;
        let playing = self.playing;
        let transport = block(36.0, 36.0)
            .outline(move |s| {
                let (w, h) = (s.width, s.height);
                let p = |x: f64, y: f64| Point::new(x * w, y * h);
                if playing {
                    let bar = |x0: f64| {
                        Path::polyline(
                            [p(x0, 0.), p(x0 + 0.3, 0.), p(x0 + 0.3, 1.), p(x0, 1.)],
                            true,
                        )
                    };
                    Path {
                        commands: [bar(0.1).commands, bar(0.6).commands].concat(),
                    }
                } else {
                    Path::polyline([p(0.15, 0.), p(1., 0.5), p(0.15, 1.)], true)
                }
            })
            .fill(Role::Primary)
            .morph(if playing { "pause" } else { "play" })
            .cursor(Cursor::Hand)
            .id("mot-transport");

        // A toast that enters from below and fades out where it stood.
        self.toast ^= ui.get("mot-toast-btn").clicked;
        let toast_btn = button(
            ui,
            "mot-toast-btn",
            if self.toast {
                "Hide toast"
            } else {
                "Show toast"
            },
        )
        .el;
        let toast = if self.toast {
            text("Saved to preset A")
                .pad(S)
                .radius(10.0)
                .fill(Role::Primary)
                .appear(Appear::Slide(0.0, 16.0))
                .id("mot-toast")
        } else {
            block(0.0, 0.0)
        };

        // A rack named by slot index, reordered on click: each module keeps
        // its identity, so it glides to its new slot.
        if ui.get("mot-rack-shuffle").clicked {
            self.rack.rotate_left(1);
        }
        let shuffle = button(ui, "mot-rack-shuffle", "Rotate rack").el;
        let rack = row(self.rack.iter().enumerate().map(|(slot, &module)| {
            text(format!("M{module}"))
                .pad(S)
                .radius(8.0)
                .fill(if module == 1 {
                    Role::Primary
                } else {
                    Role::Raised
                })
                .animate_layout()
                .identity(module)
                .id(format!("mot-slot/{slot}"))
        }))
        .gap(S);

        // Keyframes on the runtime clock, staggered per dot.
        let dots = row((0..5).map(|i| {
            let k = Keys::new(0.3)
                .to(0.35, 1.0, Ease::EMPHASIZED)
                .to(1.1, 0.3, Ease::IN_OUT)
                .delay(f64::from(i) * 0.08);
            let v = ui.play(format!("mot-dot-{i}"), &k);
            block(14.0, 14.0)
                .pill()
                .fill(Role::Primary)
                .opacity(v as f32)
        }))
        .gap(S);
        if ui.get("mot-dots").clicked {
            for i in 0..5 {
                ui.replay(format!("mot-dot-{i}"));
            }
        }

        col([
            row(cards).gap(M).justify(Justify::Center),
            row([
                pie,
                knob(ui, "mot-gain", "Gain", &mut self.gain, 0.0..=1.0)
                    .el
                    .into_el(),
                transport,
            ])
            .gap(L)
            .align(Align::Center),
            panel,
            row([toast_btn.el(), toast]).gap(M).align(Align::Center),
            row([shuffle.el(), rack]).gap(M).align(Align::Center),
            dots.cursor(Cursor::Hand).id("mot-dots"),
            text(if self.last.is_empty() {
                "drag the knob".to_owned()
            } else {
                self.last.clone()
            })
            .fill(Role::Dim),
        ])
        .gap(M)
        .pad(L)
        .align(Align::Center)
        .radius(20.0)
        .fill(Role::Surface)
        .id("motion")
    }
    fn controls(&mut self, ui: &mut Ui) -> Vec<El> {
        vec![
            slider(ui, "sweep", "sweep", &mut self.sweep, 0.0..=1.0)
                .el
                .into_el(),
        ]
    }
}

/// The three things a grid gained: a cell wider than one column, a cell that
/// jumps the queue, and a row that spaces itself.
pub struct Cells;
impl PreviewScene for Cells {
    fn name(&self) -> &'static str {
        "Grid"
    }
    fn about(&self) -> &'static str {
        ".span(n) makes a cell n columns wide, .order(n) moves it without moving its declaration, SpaceEvenly splits the slack, and the hugging card widens to its min_col instead of squeezing a column."
    }
    fn specimen(&mut self, _: &mut Ui) -> El {
        let cell = |n: &str, fill: Role| {
            row([text(n.to_owned())])
                .size(90.0, 54.0)
                .align(Align::Center)
                .justify(Justify::Center)
                .radius(12.0)
                .fill(fill)
        };
        let cells = vec![
            cell("wide", Role::Primary).span(2),
            cell("b", Role::Raised),
            cell("c", Role::Raised),
            cell("first", Role::Field).order(-1),
            cell("e", Role::Raised),
        ];
        col([
            // min_col makes the declared 3 a ceiling: the same tree is three
            // columns on a wide window and one at 240.
            grid(3, cells).gap(S).min_col(120.0).id("grid"),
            row((0..3).map(|i| {
                block(44.0, 24.0)
                    .pill()
                    .fill(Role::Raised)
                    .id(format!("ev-{i}"))
            }))
            .justify(Justify::SpaceEvenly)
            .w(320.0)
            .id("evenly"),
            // A modal: nothing offers it a width, so it hugs. Its cells are
            // 90 px wide and its columns are 140, because `min_col` is a
            // minimum whether or not there is a window to drop columns
            // against -- the card grows, the cells do not shrink.
            col([
                caption("hugging card, min_col(140)"),
                grid(
                    2,
                    ["one", "two", "three", "four"].map(|n| cell(n, Role::Field)),
                )
                .gap(S)
                .min_col(140.0)
                .id("hug-grid"),
            ])
            .gap(S)
            .preset(card())
            .id("hug"),
        ])
        .gap(M)
        .pad(L)
        .radius(20.0)
        .fill(Role::Surface)
        .id("cells")
    }
}

/// Selection, copy and paste. The preview is its own clipboard: what a copy
/// hands back on `Frame::clipboard` is what the next paste gets.
pub struct Select {
    value: String,
    clipboard: String,
}
impl Default for Select {
    // Seeded here, not in `specimen`: seeding per frame means emptying the
    // field silently refills it, and the field is the thing under test.
    fn default() -> Self {
        Self {
            value: "select me".to_owned(),
            clipboard: String::new(),
        }
    }
}
impl PreviewScene for Select {
    fn name(&self) -> &'static str {
        "Select"
    }
    fn about(&self) -> &'static str {
        "Shift+arrows or a double click selects, ctrl+C/X/V move it through Frame.clipboard. The label is that clipboard."
    }
    fn clipboard(&mut self, s: &str) {
        self.clipboard = s.to_owned();
    }
    fn specimen(&mut self, ui: &mut Ui) -> El {
        let field = text_input(ui, "sel-field", &mut self.value).el;
        col([
            body("field"),
            field,
            text(format!("clipboard = {}", self.clipboard)).fill(Role::Dim),
        ])
        .gap(S)
        .pad(L)
        .w(320.0)
        .radius(16.0)
        .fill(Role::Surface)
        .id("select")
    }
}

/// Modifiers and the second button, which is what a parameter gesture is
/// actually made of: Shift is the fine drag, secondary resets to default.
#[derive(Default)]
pub struct Gestures {
    cutoff: f64,
    gain: f64,
    /// What has been dropped into each of the two slots.
    slots: [Option<&'static str>; 2],
}

/// The payload one of the waveform chips carries while it is dragged. A
/// caller's own type: MORF never looks inside it.
struct Wave(&'static str);

impl Gestures {
    const DEFAULTS: [f64; 2] = [0.5, -6.0];
    const WAVES: [&'static str; 3] = ["sine", "saw", "noise"];

    /// A secondary click on `id` resets `value`. The button is on the same
    /// `Response` the drag came from, so nothing else has to be tracked.
    fn reset(ui: &Ui, id: &str, value: &mut f64, default: f64) {
        if ui.get(id).clicked_with(Button::Secondary) {
            *value = default;
        }
    }
}
impl PreviewScene for Gestures {
    fn name(&self) -> &'static str {
        "Pointer gestures"
    }
    fn about(&self) -> &'static str {
        "Drag with Shift held for a tenth of the travel; right-click a control to reset it. Drag a wave onto a slot: the payload is typed and lands once."
    }
    fn specimen(&mut self, ui: &mut Ui) -> El {
        Self::reset(ui, "g-cutoff", &mut self.cutoff, Self::DEFAULTS[0]);
        Self::reset(ui, "g-gain", &mut self.gain, Self::DEFAULTS[1]);
        let r = ui.get("g-cutoff");
        let said = |on: bool, s: &str| if on { s } else { "-" }.to_owned();

        // A list of chips, each of which starts a typed drag, and two slots
        // that take one. Ids are composed, not formatted: `Id::of("g-wave")
        // .slot(i)` allocates nothing per frame.
        let chips: Vec<El> = Self::WAVES
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let id = Id::of("g-wave").slot(i);
                if ui.get(&id).dragged {
                    ui.start_drag(&id, Wave(w));
                }
                chip(w).cursor(Cursor::Grab).id(id)
            })
            .collect();
        let slots: Vec<El> = (0..self.slots.len())
            .map(|i| {
                let id = Id::of("g-slot").slot(i);
                if let Some(Wave(w)) = ui.dropped_on(&id) {
                    self.slots[i] = Some(w);
                }
                // Only a slot the pointer is over lights up, and only while
                // a wave is what is being carried.
                let armed = ui.get(&id).drop_target && ui.dragging::<Wave>().is_some();
                text(self.slots[i].unwrap_or("drop here"))
                    .pad(S)
                    .grow(1.0)
                    .center()
                    .radius(8.0)
                    .fill(if armed { Role::Primary } else { Role::Field })
                    .id(id)
            })
            .collect();

        col([
            knob(ui, "g-cutoff", "Cutoff", &mut self.cutoff, 0.0..=1.0)
                .el
                .into_el(),
            slider(ui, "g-gain", "Gain", &mut self.gain, -24.0..=6.0)
                .el
                .into_el(),
            row(chips).gap(S),
            row(slots).gap(S),
            row([
                text(said(r.mods.shift, "shift")).fill(Role::Dim),
                text(said(r.mods.alt, "alt")).fill(Role::Dim),
                text(said(r.mods.ctrl, "ctrl")).fill(Role::Dim),
                spacer(),
                text(match r.button {
                    Some(Button::Primary) => "primary",
                    Some(Button::Secondary) => "secondary",
                    Some(Button::Middle) => "middle",
                    None => "-",
                })
                .fill(Role::Dim),
            ])
            .gap(S)
            .align(Align::Center),
        ])
        .gap(M)
        .pad(L)
        .w(300.0)
        .radius(20.0)
        .fill(Role::Surface)
        .id("gestures")
    }
}

/// A bypassed rack and a key nobody owns: the two things a shortcut-driven
/// editor needs and the five widgets did not have.
#[derive(Default)]
pub struct Switched {
    bypassed: bool,
    cutoff: f64,
    fired: usize,
    query: String,
}
impl PreviewScene for Switched {
    fn name(&self) -> &'static str {
        "Disabled + shortcuts"
    }
    fn about(&self) -> &'static str {
        "Space or F1 counts wherever the pointer is -- until the field takes the focus. Bypass greys the rack and it stops responding."
    }
    fn specimen(&mut self, ui: &mut Ui) -> El {
        if ui
            .shortcuts()
            .iter()
            .any(|k| matches!(k.key, Key::Space | Key::Function(1)))
        {
            self.fired += 1;
        }
        let bypass = toggle(ui, "sw-bypass", "Bypass", &mut self.bypassed)
            .el
            .size(S)
            .el();
        let rack = row([knob(ui, "sw-cut", "Cutoff", &mut self.cutoff, 0.0..=1.0)
            .el
            .into_el()])
        .pad(M)
        .radius(12.0)
        .fill(Role::Field)
        // One call for both halves: the look and the gate.
        .on(State::Disabled, |s| s.fill(Role::Ink.alpha(0.04)))
        .when(self.bypassed, Styled::disabled)
        .opacity(if self.bypassed { 0.4 } else { 1.0 })
        .id("sw-rack");
        col([
            row([body("bypass"), spacer(), bypass])
                .gap(S)
                .align(Align::Center),
            rack,
            text_input(ui, "sw-query", &mut self.query).el,
            caption(format!("shortcut fired {} times", self.fired)),
        ])
        .gap(M)
        .pad(L)
        .w(300.0)
        .radius(20.0)
        .fill(Role::Surface)
        .id("switched")
    }
}

/// A plugin editor that survives every window shape a host can drag it to.
/// Nothing in it is placed: the rail is one `clamp()`, the knob bank is one
/// `min_col` grid, the chips wrap, and the root is `pct(100)` of the stage.
pub struct Editor;
impl PreviewScene for Editor {
    fn name(&self) -> &'static str {
        "Responsive editor"
    }
    fn about(&self) -> &'static str {
        "Resize the window thin and wide: clamp() sizes the rail, min_col drops grid columns, the chips wrap. No breakpoints."
    }
    fn specimen(&mut self, _: &mut Ui) -> El {
        editor()
    }
}

/// The tree [`Editor`] shows, built by a free function so the test below can
/// resolve the same one at the shapes a plugin window is dragged to.
pub fn editor() -> El {
    // A section tab is fluid between two stops: three of them fill a 240 px
    // window and stop growing at 120 in a 2000 px one.
    let tab = |n: &str| {
        chip(n)
            .justify(Justify::Center)
            .w(clamp(64.0, 18.0, 120.0))
            .pad((0.0, 8.0))
            .radius(8.0)
            .on(State::Hover, |s| s.stroke(Role::Ink.alpha(0.12)))
            .id(format!("tab-{n}"))
    };
    let knob = |i: usize| {
        tile(col![
            block(40.0, 40.0)
                .pill()
                .fill(Role::Primary)
                .id(format!("k{i}")),
            caption(["cut", "res", "drv", "mix"][i]),
        ])
    };
    // The header keeps the widest version of itself that still fits: no
    // width branch in the scene, and no second build pass.
    // No spacer in a candidate: a flex base of 0 measures small, so a row
    // holding one always "fits" and the widest would always win.
    let head = fits![
        row![title("Synth"), caption("v1.0 -- four operators")]
            .gap(M)
            .baseline(),
        row![title("Synth"), caption("v1.0")].gap(S).baseline(),
        title("Synth"),
    ]
    .id("head");
    col![
        head,
        row(["Osc", "Filter", "Env"].map(tab))
            .gap(S)
            .wrap()
            .id("tabs"),
        grid(4, (0..4).map(knob)).gap(S).min_col(120.0).id("bank"),
        row(["A", "B", "C", "D"].map(|n| chip(n).id(format!("chip-{n}"))))
            .gap(S)
            .wrap()
            .id("chips"),
    ]
    .gap(M)
    .pad(M)
    .full()
    .preset(panel())
    .clip()
    .id("editor")
}

/// Paint the renderer could always do and the DSL could not say: a conic
/// arc, a radial glow, stacked shadows, and glass without a backdrop blur.
pub struct Effects;
impl PreviewScene for Effects {
    fn name(&self) -> &'static str {
        "Gradients and shadows"
    }
    fn about(&self) -> &'static str {
        "Conic and radial ramps, a two-shadow key, and glass as a translucent fill plus a bright edge plus an inner floor. No filter layer anywhere."
    }
    fn specimen(&mut self, _: &mut Ui) -> El {
        effects()
    }
}

/// Stroke caps on a value arc, and a dial's soft shadow drawn by the
/// renderer instead of stacked discs.
pub struct CanvasPaint;
impl PreviewScene for CanvasPaint {
    fn name(&self) -> &'static str {
        "Canvas paint"
    }
    fn about(&self) -> &'static str {
        "Draw::stroke(..).cap(Cap::Butt | Round | Square) on the same value arc; a dial whose face casts Draw::shadow(circle, 12, (0, 0), ..), a centred halo; a disc outlined as a circle under .elevation(Elevation::Halo)."
    }
    fn specimen(&mut self, _: &mut Ui) -> El {
        canvas_paint()
    }
}

/// The tree [`CanvasPaint`] shows.
pub fn canvas_paint() -> El {
    use std::f64::consts::PI;
    let arc = |c: Point, r: f64, share: f64| {
        Path::polyline(
            (0..=64).map(|i| {
                let a = 0.75 * PI + 1.5 * PI * share * f64::from(i) / 64.;
                Point::new(c.x + a.cos() * r, c.y + a.sin() * r)
            }),
            false,
        )
    };
    let ends = |cap: Cap, name: &'static str| {
        let ring = canvas(move |s: Size| {
            let c = Point::new(s.width / 2., s.height / 2.);
            vec![
                Draw::stroke(arc(c, 30., 1.), Role::Field, 9.).cap(cap),
                Draw::stroke(arc(c, 30., 0.6), Role::Primary, 9.).cap(cap),
            ]
        })
        .square(84);
        col([ring, caption(name).fill(Role::Dim)])
            .gap(Xs)
            .align(Align::Center)
    };
    let dial = canvas(move |s: Size| {
        let c = Point::new(s.width / 2., s.height / 2.);
        let face = Path::circle(c, 34.).expect("a positive radius");
        let dome = Gradient::radial((0.5, 0.32), 0.55, [(0.0, Role::Raised), (1.0, Role::Field)]);
        vec![
            Draw::stroke(arc(c, 50., 1.), Role::Field, 8.).cap(Cap::Butt),
            Draw::stroke(arc(c, 50., 0.7), Role::Primary, 8.).cap(Cap::Butt),
            Draw::shadow(face.clone(), 12., (0., 0.), Color::oklcha(0., 0., 0., 0.6)),
            Draw::fill(face, dome),
        ]
    })
    .square(132)
    .id("dial");
    let puck = block(72, 72)
        .outline(|s| {
            Path::circle(Point::new(s.width / 2., s.height / 2.), 30.).expect("a positive radius")
        })
        .fill(Role::Raised)
        .elevation(Elevation::Halo)
        .id("puck");
    row([
        ends(Cap::Butt, "butt"),
        ends(Cap::Round, "round"),
        ends(Cap::Square, "square"),
        col([dial, caption("Draw::shadow").fill(Role::Dim)])
            .gap(Xs)
            .align(Align::Center),
        col([puck, caption("Elevation::Halo").fill(Role::Dim)])
            .gap(Xs)
            .align(Align::Center),
    ])
    .gap(L)
    .align(Align::Center)
    .pad(M)
    .id("canvas-paint")
}

/// The tree [`Effects`] shows, as a free function so the snapshot test below
/// paints the same one the gallery does.
pub fn effects() -> El {
    // A knob arc is a conic gradient and nothing else: no path, no per-frame
    // geometry, and the value is the stop position.
    let knob = block(96.0, 96.0)
        .pill()
        .fill(Gradient::conic(
            -135.0,
            [
                (0.0, Role::Primary),
                (0.7, Role::Primary),
                (0.7, Role::Field),
                (1.0, Role::Field),
            ],
        ))
        .id("knob");
    let glow = block(96.0, 96.0)
        .pill()
        .fill(Gradient::radial(
            (0.35, 0.3),
            0.7,
            [(0.0, Role::Primary), (1.0, Role::Surface)],
        ))
        .id("glow");
    let key = block(96.0, 96.0)
        .radius(12.0)
        .fill(Role::Field)
        .elevation(Elevation::Raised)
        .id("key");
    let pane = block(96.0, 96.0).preset(glass()).id("glass");
    row![knob, glow, key, pane]
        .gap(L)
        .pad(L)
        .fill(Role::Surface)
        .id("effects")
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "cpu")]
    use super::effects;
    use super::{GlyphAxes, editor, rails};
    use morf::prelude::*;
    use morf::scene::Frame as LayoutFrame;

    #[test]
    fn malformed_readable_font_falls_back_with_parse_diagnostic() {
        let (font, source, _) =
            GlyphAxes::load_font(Some(("broken.ttf".to_owned(), Ok(Vec::new()))));
        assert_eq!(font.as_ref(), epaint_default_fonts::HACK_REGULAR);
        assert!(source.starts_with("broken.ttf: ") && source.ends_with(" — using Hack"));
    }

    /// The effects scene on the CPU. Every claim here is one a flat fill
    /// cannot make: a ramp changes colour across a box, and a shadow darkens
    /// the surface outside one.
    #[cfg(feature = "cpu")]
    #[test]
    fn the_effects_scene_paints_ramps_and_shadows_a_flat_fill_cannot() {
        use morf::vello::vello_cpu::{Pixmap, RenderContext, Resources};
        let (w, h) = (620u16, 160u16);
        let scene =
            resolve(&SceneSpec::new(effects()).offered(Size::new(w.into(), h.into()))).unwrap();
        let mut ctx = RenderContext::new(w, h);
        let mut res = Resources::default();
        morf::vello::paint(
            &mut morf::vello::Cpu {
                ctx: &mut ctx,
                resources: &mut res,
                cache: &mut morf::vello::Cache::default(),
            },
            &scene,
            morf::vello::kurbo::Affine::IDENTITY,
        )
        .unwrap();
        ctx.flush();
        let mut pix = Pixmap::new(w, h);
        ctx.render(&mut pix, &mut res);
        let at = |x: f64, y: f64| {
            let p = pix.data()[(y as usize) * usize::from(w) + x as usize];
            (p.r, p.g, p.b)
        };
        let frame = |id: &str| scene.surface(id).unwrap().frame;
        // A 5x5 grid inside a box: one colour is a flat fill, several is a ramp.
        let shades = |id: &str| {
            let f = frame(id);
            let mut seen = Vec::new();
            for i in 1..6 {
                for j in 1..6 {
                    let c = at(
                        f.x + f.size.width * f64::from(i) / 6.0,
                        f.y + f.size.height * f64::from(j) / 6.0,
                    );
                    if !seen.contains(&c) {
                        seen.push(c);
                    }
                }
            }
            seen.len()
        };
        // The arc's stops are hard, so two colours is the whole ramp; the
        // glow's are not, so it has as many as the grid can find.
        assert!(shades("knob") > 1, "the conic arc painted flat");
        assert!(shades("glow") > 2, "the radial glow painted flat");
        // Glass is a fill plus an edge plus a floor: the edge is brighter
        // than the middle and the floor is darker, which no fill can be.
        let g = frame("glass");
        let (mx, my) = (g.x + g.size.width / 2.0, g.y + g.size.height / 2.0);
        let (edge, mid, floor) = (at(mx, g.y + 1.0), at(mx, my), at(mx, g.bottom() - 2.0));
        assert!(edge.0 > mid.0, "no bright top edge: {edge:?} vs {mid:?}");
        assert!(floor.0 < mid.0, "no inner floor: {floor:?} vs {mid:?}");
        // The key's contact and ambient shadows darken the surface under it.
        // The knob, the same box in the same row with no shadow, is the
        // control: same panel, same y, no darkening.
        let (k, n) = (frame("key"), frame("knob"));
        let under = at(k.x + k.size.width / 2.0, k.bottom() + 4.0);
        let bare = at(n.x + n.size.width / 2.0, n.bottom() + 4.0);
        assert!(
            under.0 < bare.0,
            "no shadow under the key: {under:?} vs {bare:?}"
        );
    }

    /// The turned words stand inside their rail once turned, and each tick
    /// is centred on its share of the plot.
    #[test]
    fn rail_words_turn_into_their_rail_and_ticks_sit_at_their_share() {
        let mut spec = SceneSpec::new(rails());
        spec.font = Some(Font::new(epaint_default_fonts::HACK_REGULAR).unwrap());
        let scene = resolve(&spec).unwrap();
        let rail = scene.layout.frame("rail").unwrap();
        let word = scene.surface("rail.stereo").unwrap();
        // Upright, the word is wider than tall; its rail is narrower than it.
        assert!(word.frame.size.width > word.frame.size.height);
        assert!(rail.size.width < word.frame.size.width);
        let shown = word.bounds.unwrap();
        assert!(
            shown.x0 >= rail.x - 1e-6 && shown.x1 <= rail.right() + 1e-6,
            "{shown:?} outside {rail:?}"
        );
        let plot = scene.layout.frame("plot").unwrap();
        let inner_x = plot.x + 8.0;
        let tick = scene.layout.frame("tick.mark").unwrap();
        let centre = tick.x + tick.size.width / 2.0;
        assert!((centre - (inner_x + 320.0 * 0.37)).abs() < 1e-6, "{centre}");
    }

    /// The three window shapes a plugin editor is actually dragged to. No
    /// child may leave the box its parent gave it, at any of them.
    #[test]
    fn the_editor_reflows_from_240x600_to_2000x300_without_overflowing() {
        fn walk(n: &El, frames: &[LayoutFrame], i: &mut usize, parent: Option<LayoutFrame>) {
            let f = frames[*i];
            *i += 1;
            assert!(
                [f.x, f.y, f.size.width, f.size.height]
                    .iter()
                    .all(|v| v.is_finite()),
                "non-finite frame {f:?}"
            );
            if let Some(p) = parent {
                assert!(
                    f.x >= p.x - 1e-6
                        && f.y >= p.y - 1e-6
                        && f.right() <= p.right() + 1e-6
                        && f.bottom() <= p.bottom() + 1e-6,
                    "{f:?} leaves its parent {p:?}"
                );
            }
            for c in n.children() {
                walk(c, frames, i, Some(f));
            }
        }
        let cols = |w: f64, h: f64| {
            let tree = editor();
            let mut spec = SceneSpec::new(editor()).offered(Size::new(w, h));
            spec.font = Some(Font::new(epaint_default_fonts::HACK_REGULAR).unwrap());
            let scene = resolve(&spec).unwrap();
            let frames = scene.layout.all();
            walk(&tree, frames, &mut 0, None);
            let top = scene.layout.frame("k0").unwrap().y;
            (0..4)
                .filter(|i| scene.layout.frame(&format!("k{i}")).unwrap().y == top)
                .count()
        };
        // One clamp and one min_col are the whole reflow: four knobs across a
        // wide window, stacked in a thin one.
        assert_eq!(
            (cols(240., 600.), cols(800., 500.), cols(2000., 300.)),
            (1, 4, 4)
        );
    }
}
