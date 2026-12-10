//! The Classic tier against MORF 1: role colours against values MORF 1's `morf-style` printed,
//! the tree walk's MORF 1 placement rules, and a knob drag through the bridge.

use std::sync::{Arc, Mutex};

use moose::prelude::*;

use moose_core::editor::{ClosureBridge, PluginContext};
use morf::Color;
use morf::prelude::{
    Align, El, ElKind, Fill, IntoEl, Radius, Role, Ui, Vec2, block, col, row, stack, text,
};
use morf_kit::testing::{Bench, centre};
use morf_kit_classic::theme::{Corner, Palette, Pigment, Theme};
use morf_kit_classic::{
    Bridge, ColorExt, Draw, ElExt, IdExt, Path, Point, RoleExt, SemanticAction, UiExt, Variant,
    button, drag_value, icon_button, knob, meter, roles, scene, stepped, toggle, widget_id,
};

fn srgb8(c: Color) -> [u8; 3] {
    let l = c.to_linear_rgba();
    let enc = |x: f32| {
        let x = x.clamp(0.0, 1.0);
        let v = if x <= 0.003_130_8 {
            12.92 * x
        } else {
            1.055 * x.powf(1.0 / 2.4) - 0.055
        };
        (v * 255.0).round() as u8
    };
    [enc(l.r), enc(l.g), enc(l.b)]
}

/// MORF 1 (`morf-style` 0.4.2) printed these: each role over the palette's surface, as sRGB8.
/// The objekt palette is `NEUTRAL` with neutral `Pigment(65, 0.02)` and primary
/// `Pigment(65, 0.13)`.
const MORF1: &[(&str, Role, [u8; 3], [u8; 3])] = &[
    ("Level(-12)", Role::Level(-12), [0, 0, 0], [0, 0, 0]),
    ("Level(-2)", Role::Level(-2), [7, 7, 7], [13, 6, 2]),
    ("Level(-1)", Role::Level(-1), [16, 16, 16], [23, 15, 7]),
    ("Level(0)", Role::Level(0), [27, 27, 27], [33, 25, 17]),
    ("Level(1)", Role::Level(1), [37, 37, 37], [44, 35, 27]),
    ("Level(2)", Role::Level(2), [48, 48, 48], [56, 46, 38]),
    ("Level(4)", Role::Level(4), [72, 72, 72], [79, 70, 61]),
    ("Level(5)", Role::Level(5), [84, 84, 84], [92, 82, 73]),
    ("Level(8)", Role::Level(8), [99, 99, 99], [108, 97, 88]),
    ("Primary", Role::Primary, [174, 174, 174], [230, 155, 76]),
    ("Success", Role::Success, [113, 197, 117], [113, 197, 117]),
    ("Danger", Role::Danger, [255, 131, 123], [255, 131, 123]),
    ("Ink", Role::Ink, [232, 232, 232], [242, 229, 218]),
    ("Dim", Role::Dim, [147, 147, 147], [156, 145, 135]),
    ("Lift(2)", Role::Lift(2), [60, 60, 60], [67, 58, 49]),
];

#[test]
fn role_colours_match_morf1() {
    let mut objekt = Palette::NEUTRAL;
    objekt.neutral = Pigment::new(65.0, 0.02);
    objekt.primary = Pigment::new(65.0, 0.13);
    for (which, p) in [(0, Palette::NEUTRAL), (1, objekt)] {
        for &(name, role, neutral, obj) in MORF1 {
            let want = if which == 0 { neutral } else { obj };
            let got = srgb8(p.color(role, p.surface()));
            let off = got
                .iter()
                .zip(want)
                .map(|(g, w)| g.abs_diff(w))
                .max()
                .unwrap_or(0);
            // Out of gamut, MORF 1 also accepted a clipped colour within 0.02 Oklab of the
            // request, where morf-next keeps bisecting chroma: allow the look gate's flat
            // tolerance there, rounding elsewhere.
            let tol = if want.contains(&255) { 3 } else { 1 };
            assert!(
                off <= tol,
                "palette {which} {name}: {got:?}, MORF 1 painted {want:?}"
            );
        }
    }
}

#[test]
fn ink_reads_on_what_it_sits_on() {
    // MORF 1 printed ink over the objekt primary as the dark ground, [33, 25, 17].
    let mut p = Palette::NEUTRAL;
    p.neutral = Pigment::new(65.0, 0.02);
    p.primary = Pigment::new(65.0, 0.13);
    let el = roles::resolve(
        col([text("on primary")]).fill(Role::Primary),
        &Theme {
            palette: p,
            ..Theme::DEFAULT
        },
        p.background(),
    );
    let Some(morf::prelude::Fill::Color(c)) = el.children[0].style.fill else {
        panic!("text ink resolved to a colour")
    };
    let off = srgb8(c)
        .iter()
        .zip([33u8, 25, 17])
        .map(|(g, w)| g.abs_diff(w))
        .max()
        .unwrap_or(0);
    assert!(off <= 1, "ink on primary {:?}", srgb8(c));
}

#[test]
fn walk_applies_morf1_placement() {
    let t = Theme::DEFAULT;
    let (tall, short) = (200.0, 50.0);
    let tree = col([
        text("title").id("title"),
        block(Len100, tall).fill(Role::Raised).id("plot"),
        block(Len100, short).id("strip"),
    ]);
    let el = roles::resolve(tree, &t, t.palette.background());
    let [title, plot, strip] = &el.children[..] else {
        panic!("three children")
    };
    assert_eq!(
        title.align_self,
        Some(Align::Center),
        "content centres in a column"
    );
    assert_eq!(
        plot.style.radius,
        Some(Radius::Px(t.corners.box_ as f32)),
        "a filled box takes the box corner"
    );
    assert!(
        strip.style.radius.is_none(),
        "an unfilled box keeps square corners"
    );
    assert!(matches!(el.kind, ElKind::Col));

    // Layout oracle: in a tight column, text keeps its intrinsic height and flex shrink is
    // proportional to basis (tall loses ~4x as much height as short).
    let mut full = Ui::default();
    full.frame(
        el.clone(),
        Some(morf::prelude::Size::new(200.0, 400.0)),
        Default::default(),
        1.0 / 60.0,
    )
    .expect("full frame");
    let full_title_h = full.rect("title").expect("title rect").h;

    let mut tight = Ui::default();
    tight
        .frame(
            el,
            Some(morf::prelude::Size::new(200.0, 150.0)),
            Default::default(),
            1.0 / 60.0,
        )
        .expect("tight frame");
    let tight_title_h = tight.rect("title").expect("tight title rect").h;
    let plot_h = tight.rect("plot").expect("plot rect").h;
    let strip_h = tight.rect("strip").expect("strip rect").h;
    assert!(
        (tight_title_h - full_title_h).abs() < 0.5,
        "text never shrinks below its content: {tight_title_h} vs {full_title_h}"
    );
    let ratio = (tall - plot_h) / (short - strip_h);
    assert!(
        (ratio - tall / short).abs() < 0.1,
        "proportional shrink loss: plot={plot_h}, strip={strip_h}, ratio={ratio}"
    );
}

#[allow(non_upper_case_globals)]
const Len100: morf::prelude::Len = morf::prelude::Len::Pct(100.0);

/// One normalized param, declared as a plugin declares its params.
#[derive(Params)]
struct One {
    #[param(name = "Gain", range = "linear(0, 1)", default = 0.25)]
    gain: FloatParam,
}

#[derive(Debug, Clone, PartialEq)]
enum Call {
    Begin,
    Set(f64),
    End,
}

#[test]
fn knob_drag_reaches_the_host_bracketed() {
    let params = Arc::new(One::default());
    let gain: u32 = OneParamId::Gain.into();
    let log: Arc<Mutex<Vec<Call>>> = Arc::default();
    let (l1, l2, l3, store) = (
        Arc::clone(&log),
        Arc::clone(&log),
        Arc::clone(&log),
        Arc::clone(&params),
    );
    let ctx = PluginContext::from_closures(
        ClosureBridge {
            begin_edit: Box::new(move |_| l1.lock().expect("lock").push(Call::Begin)),
            set_param: Box::new(move |id, v| {
                l2.lock().expect("lock").push(Call::Set(v));
                moose_params::Params::set_normalized(&*store, id, v);
            }),
            end_edit: Box::new(move |_| l3.lock().expect("lock").push(Call::End)),
            request_resize: Box::new(|_, _| false),
            get_param: Box::new(|_| 0.0),
            get_param_plain: Box::new(|_| 0.0),
            format_param: Box::new(|_| String::new()),
            get_meter: Box::new(|_| 0.0),
            get_state: Box::new(Vec::new),
            set_state: Box::new(|_| {}),
            transport: Box::new(|| None),
        },
        Arc::clone(&params) as Arc<dyn moose_params::Params>,
    );
    let mut bridge = Bridge::new(Arc::clone(&params)).with_context(Some(ctx));
    let mut build = |ui: &mut Ui| -> El {
        let el = bridge.bind(ui, gain, |ui, id, v| knob(ui, id, "Gain", v, 0.0..=1.0));
        bridge.end_unbound();
        col([el])
    };
    let mut bench = Bench::new((200.0, 200.0));
    bench.frame(Default::default(), &mut build);
    let at = centre(bench.rect(widget_id(gain).as_str()));
    // MORF 1's knob: 120 px of upward drag sweeps the whole range.
    let rise = 30.0;
    bench.hover(at, &mut build);
    bench.press(at, &mut build);
    bench.move_held(Vec2::new(at.x, at.y - rise), false, &mut build);
    bench.release(Vec2::new(at.x, at.y - rise), &mut build);
    bench.frame(Default::default(), &mut build);
    let calls = log.lock().expect("lock").clone();
    let begins = calls.iter().filter(|c| **c == Call::Begin).count();
    let ends = calls.iter().filter(|c| **c == Call::End).count();
    assert_eq!((begins, ends), (1, 1), "one gesture: {calls:?}");
    assert_eq!(calls.first(), Some(&Call::Begin), "{calls:?}");
    assert_eq!(calls.last(), Some(&Call::End), "{calls:?}");
    let Some(Call::Set(last)) = calls.iter().rev().find(|c| matches!(c, Call::Set(_))) else {
        panic!("no value sent: {calls:?}")
    };
    let want = 0.25 + f64::from(rise) / 120.0;
    assert!((last - want).abs() < 0.02, "dragged to {last}, want {want}");
}

#[test]
fn variants_and_buttons_and_toggles_behave_like_morf1() {
    let mut ui = Ui::default();
    let solid = button(&mut ui, "b.solid", "Save")
        .variant(Variant::Solid)
        .role(Role::Primary)
        .el
        .el();
    let soft = button(&mut ui, "b.soft", "Save")
        .variant(Variant::Soft)
        .role(Role::Primary)
        .el
        .el();
    let outline = button(&mut ui, "b.outline", "Save")
        .variant(Variant::Outline)
        .role(Role::Primary)
        .el
        .el();
    let ghost = button(&mut ui, "b.ghost", "Save")
        .variant(Variant::Ghost)
        .role(Role::Primary)
        .el
        .el();

    assert!(matches!(solid.style.fill, Some(Fill::Color(c)) if c.0.a > 0.99));
    assert!(matches!(soft.style.fill, Some(Fill::Color(c)) if (c.0.a - 0.18).abs() < 0.01));
    assert!(outline.style.fill.is_none() && outline.style.stroke_fill().is_some());
    assert!(ghost.style.fill.is_none() && ghost.style.stroke_fill().is_none());

    let ib = icon_button(&mut ui, "b.lock", "Lock preset", 'L').into_el();
    assert_eq!(ib.tip.as_deref(), Some("Lock preset"));
    assert_eq!(
        ib.a11y.as_ref().map(|a| a.name.as_str()),
        Some("Lock preset")
    );

    // Toggle click & SemanticAction::activate both flip state.
    let on = std::cell::Cell::new(false);
    let clicks = std::cell::Cell::new(0u32);
    let mut build = |ui: &mut Ui| -> El {
        let b = button(ui, "act", "Go")
            .role(Role::Primary)
            .variant(Variant::Solid);
        if b.changed {
            clicks.set(clicks.get() + 1);
        }
        let mut cur = on.get();
        let t = toggle(ui, "sw", "Bypass", &mut cur);
        on.set(cur);
        col([b.into_el(), t.into_el()])
    };
    let mut bench = Bench::new((200.0, 200.0));
    bench.frame(Default::default(), &mut build);
    assert_eq!((clicks.get(), on.get()), (0, false));

    let sw_pt = centre(bench.rect("sw"));
    bench.click(sw_pt, &mut build);
    assert!(on.get(), "clicking toggle flips it on");

    let act_pt = centre(bench.rect("act"));
    bench.click(act_pt, &mut build);
    assert_eq!(clicks.get(), 1, "clicking button triggers changed");
}

#[test]
fn request_action_and_scene_queries_work_against_real_layout() {
    let mut ui = Ui::default();
    assert!(scene(&ui).is_none(), "no scene before the first frame");

    let mut gain = 0.25;
    let mut enabled = false;
    let mut run = |ui: &mut Ui| {
        let root = col([
            button(ui, "btn", "Run").into_el(),
            toggle(ui, "tog", "Enable", &mut enabled).into_el(),
            knob(ui, "gain", "Gain", &mut gain, 0.0..=1.0).into_el(),
            drag_value(ui, "dv", "Trim", &mut gain, 0.0..=1.0).into_el(),
            meter(ui, "m", (0.5_f32, 0.25_f32)).into_el(),
        ]);
        let _ = ui.frame(
            root,
            Some(morf::Size::new(300.0, 300.0)),
            Default::default(),
            1.0 / 60.0,
        );
    };
    run(&mut ui);

    // Scene lookup matches Ui::rect.
    let sc = scene(&ui).expect("scene exists after first frame");
    let frame = sc.layout.frame("btn").expect("button laid out");
    let surf = sc.surface("btn").expect("surface found");
    let rect = ui.rect("btn").expect("rect on ui");
    assert_eq!(frame.x, f64::from(rect.x));
    assert_eq!(frame.size.width, f64::from(rect.w));
    assert_eq!(surf.frame, frame);

    // Unknown id and NaN are rejected.
    assert!(!ui.request_action(SemanticAction::focus("missing")));
    assert!(!ui.request_action(SemanticAction::set_value("gain", f64::NAN)));

    // Focus, activate, set_value all execute on the next frame.
    assert!(ui.request_action(SemanticAction::focus("btn")));
    assert!(ui.focused("btn"));
    assert!(ui.request_action(SemanticAction::activate("btn")));
    assert!(ui.request_action(SemanticAction::activate("tog")));
    assert!(ui.request_action(SemanticAction::set_value("gain", 0.75)));

    let (root, pressed) = {
        let b = button(&mut ui, "btn", "Run");
        let pressed = b.changed;
        let t = toggle(&mut ui, "tog", "Enable", &mut enabled);
        let k = knob(&mut ui, "gain", "Gain", &mut gain, 0.0..=1.0);
        (col([b.into_el(), t.into_el(), k.into_el()]), pressed)
    };
    let _ = ui.frame(
        root,
        Some(morf::Size::new(300.0, 300.0)),
        Default::default(),
        1.0 / 60.0,
    );
    assert!(pressed, "SemanticAction::activate fired button");
    assert!(enabled, "SemanticAction::activate flipped toggle");
    assert!(
        (gain - 0.75).abs() < 1e-9,
        "SemanticAction::set_value moved knob to {gain}"
    );

    // Increment steps by 1% of range.
    assert!(ui.request_action(SemanticAction::increment("gain")));
    let _ = knob(&mut ui, "gain", "Gain", &mut gain, 0.0..=1.0);
    assert!((gain - 0.76).abs() < 1e-9, "increment moved gain to {gain}");

    // Helpers: ColorExt, RoleExt, Corner, IdExt, Path::arc/from_svg_data, stepped, Bridge attach/close.
    let c = Color::srgba(0.5, 0.25, 0.75, 0.5).lighten(0.05);
    assert!((c.to_srgb()[3] - 0.5).abs() < 1e-5);
    assert!((Role::Ink.alpha(0.3).0.a - 0.3).abs() < 1e-5);
    assert_eq!(widget_id(3u32).field("menu").as_str(), "param-3.menu");
    assert!(Path::from_svg_data("M 0 0 L 10 10 Z").is_ok());
    let _ = Draw::fill(
        Path::arc(Point::new(0.0, 0.0), 10.0, 0.0, 1.5),
        Role::Primary,
    )
    .at(Point::new(4.0, 4.0));
    let _ = block(10.0, 10.0).corner(Corner::Field).named("Box");
    let mut v = 0.5;
    assert!(!stepped(&ui, "missing", &mut v, &(0.0..=1.0)));

    let params = Arc::new(One::default());
    let mut bridge = Bridge::new(Arc::clone(&params));
    assert!(bridge.context().is_none());
    bridge.close();
    assert!(bridge.context().is_none());
}

#[test]
fn ring2_scene_surfaces_frame_bottom_font_text_run_and_pin_area() {
    use morf::prelude::Pin;
    use morf_kit_classic::prelude::{Area, Insets, PinExt, Weight, text_input};

    let mut ui = Ui::default();
    let mut name = String::from("Hall");
    let size = morf::Size::new(320.0, 200.0);
    ui.begin_frame(morf::Input::default(), size, 1.0 / 60.0);
    let inp = text_input(&mut ui, "preset.name", &mut name);
    let mut panel = block(120.0, 40.0)
        .id("panel")
        .focusable()
        .no_fill()
        .min_size((80.0, 30.0))
        .max_size((240.0, 120.0))
        .pad(Insets {
            top: 4.0,
            ..Insets::ZERO
        })
        .anchor(Align::Start, Align::Start)
        .push(text("inside").weight(Weight::new(600)));
    assert_eq!(panel.children_mut().len(), 1);
    let root = col([
        panel,
        inp.el.float().pin(
            Pin::to("panel")
                .area(Area::BottomStart)
                .fallback(Area::TopStart),
        ),
    ]);
    let _ = ui.end_frame(root);

    let sc = ui.classic_scene().expect("scene after first frame");
    assert!(!sc.paint.is_empty());
    let surf = sc.surface("panel").expect("panel surface");
    assert_eq!(surf.key, "panel");
    assert!(surf.focusable && !surf.disabled);
    assert!((surf.frame.bottom() - (surf.frame.y + surf.frame.height())).abs() < 1e-6);
    assert!(sc.surfaces().any(|s| s.key == "panel"));
    assert_eq!(sc.layout.frame("panel"), Some(surf.frame));

    ui.set_scale(Some(2.0));
    ui.set_theme(Theme::default());
    ui.repaint_in(0.016);
    assert!(ui.wheel_on("panel").is_none());
    assert!(ui.keys_on("panel").is_empty());
    assert!(ui.local_point("panel").is_none());
}

#[test]
fn ring3_vello_capture_payload_walk_curve_and_host_compat() {
    use morf_kit_classic::prelude::{
        Curve, CurvePoint, ElPayloadExt, Handle, HostScale, Input, Knob, Requests, Shadow,
        ShadowKind, Size, State, StateStyle, Styled, walk_el,
    };
    use morf_kit_classic::{dialog, geometry, scene_v1, vello};

    // 1. El tree walk + payload/payload_mut + shadows without touching ElKind.
    let mut root = col([
        text("Hello").id("lbl").focusable(),
        block(40.0, 20.0)
            .fill(Role::Primary)
            .classic_shadows([Shadow {
                blur: 4.0,
                dx: 0.0,
                dy: 2.0,
                spread: 0.0,
                kind: ShadowKind::Inset,
                fill: Fill::Role(Role::Ink),
            }])
            .disabled(),
    ])
    .w(120.0)
    .h(60.0);
    let _ = Styled::disabled(block(10.0, 10.0));
    let mut saw_text = 0;
    let mut saw_focus = 0;
    walk_el(&mut root, &mut |node| {
        if matches!(node.payload().content, scene_v1::Content::Text(_)) {
            saw_text += 1;
            node.payload_mut().style.fill = Some(Fill::Role(Role::Ink));
        }
        if node.payload().has(scene_v1::Element::FOCUSABLE) {
            saw_focus += 1;
            node.payload_mut().states.push((
                State::FocusVisible,
                StateStyle(Arc::new(|s| s.stroke(Role::Ink, 2.0))),
            ));
        }
    });
    assert_eq!(saw_text, 1);
    assert_eq!(saw_focus, 1);

    // 2. Classic frame + vello::software::rgba8 + vello_cpu::RenderContext software capture.
    let mut ui = Ui::default();
    let frame = ui
        .classic_frame(
            root,
            Some(Size::new(120.0, 60.0)),
            Input::default(),
            1.0 / 60.0,
        )
        .expect("classic_frame");
    let rgba = vello::software::rgba8(&frame.scene, vello::kurbo::Affine::scale(1.0), (120, 60))
        .expect("rgba8");
    assert_eq!(rgba.len(), 120 * 60 * 4);
    assert!(rgba.iter().any(|&b| b != 0));

    let mut ctx = vello::vello_cpu::RenderContext::new(120, 60);
    let mut res = vello::vello_cpu::Resources;
    let mut cache = vello::Cache;
    vello::paint(
        &mut vello::Cpu {
            ctx: &mut ctx,
            resources: &mut res,
            cache: &mut cache,
        },
        &frame.scene,
        vello::kurbo::Affine::IDENTITY,
    )
    .expect("vello::paint");
    ctx.flush();
    let mut pix = vello::vello_cpu::Pixmap::new(120, 60);
    ctx.render(&mut pix, &mut res);
    assert_eq!(pix.take_rgba8(vello::peniko::ImageAlphaType::Alpha), rgba);

    // 3. Bézier curve math (asymmetry-rider).
    let mut curve = Curve::linear();
    assert!((curve.evaluate(0.5) - 0.5).abs() < 1e-4);
    let idx = curve
        .insert(CurvePoint {
            phase: 0.5,
            value: 0.8,
        })
        .expect("insert");
    curve.move_point(idx, 0.5, 0.75);
    curve.move_handle(
        0,
        Handle::Outgoing,
        CurvePoint {
            phase: 0.25,
            value: 0.5,
        },
    );
    assert_eq!(curve.handles().len(), 2);
    assert!(curve.evaluate(0.5) > 0.7);

    // 4. Host Requests / HostScale / Dialog / Fillet / Knob.
    let req = Requests::default();
    req.redraw();
    assert!(req.take_redraw());
    req.set_poll_interval(Some(std::time::Duration::from_millis(16)));
    assert_eq!(
        req.poll_interval(),
        Some(std::time::Duration::from_millis(16))
    );
    let scale = HostScale::default();
    scale.set(2.0);
    assert!((scale.get() - 2.0).abs() < 1e-9);
    let cancel = dialog::DialogService::new().cancel_handle();
    cancel.cancel();
    assert!(cancel.is_cancelled());
    let poly = geometry::Polygon::new(vec![(0.0, 0.0), (100.0, 0.0), (100.0, 50.0), (0.0, 50.0)]);
    let shape = geometry::union(&[poly], geometry::GeometryOptions::default()).expect("union");
    let _ = geometry::fillet(
        &shape,
        geometry::Fillet {
            convex_radius: 4.0,
            concave_radius: 4.0,
        },
    )
    .expect("fillet");
    assert!(Knob::k().ring > 0.5);
}

#[test]
fn ring4_classic_look_and_host_compat_oracle() {
    use morf_kit_classic::host::{baseview, wayland};
    use morf_kit_classic::prelude::{
        Button, Buttons, ColorExt, Draw, ElExt, FINE_DRAG, Id, IdExt, IntoEl, Path, Point,
        PointerInput, Size, Spring, Ui, UiExt, meter, row, stack,
    };

    // 1. Premultiplied OKLCH mix matches CSS Color 4 / MORF 1 (asymmetry-rider west handle).
    let disc = Color::oklch(0.19, 0.014, 265.0);
    let col = Color::oklch(0.94, 0.006, 265.0).with_alpha(0.7);
    let mixed = disc.classic_mix(col, 0.12);
    assert!(
        (mixed.lightness() - 0.25535).abs() < 1e-3,
        "got {}",
        mixed.lightness()
    );
    assert!((mixed.0.a - 0.964).abs() < 1e-4);

    // 2. Classic Meter defaults to horizontal 4px bar (volt) and Draw::stroke supports Cap::Round + tag.
    let mut ui = Ui::default();
    let m_el = meter(&mut ui, "m", 0.5).into_el();
    assert_eq!(m_el.height, morf::prelude::Len::Px(4.0));
    let white = Color::srgb(1.0, 1.0, 1.0);
    let stroke = Draw::stroke(
        Path::default()
            .move_to(Point::new(0.0, 0.0))
            .line_to(Point::new(10.0, 0.0)),
        white,
        4.0,
    );
    let _ = stroke.tag("cap-check");

    // 3. Spring::to_native seeds at target so first-frame tween_with starts settled (pitch-tracker Hive).
    let settled = ui.classic_tween_with("reveal-0", 1.0, Spring::new(0.16, 1.0));
    assert!(
        (settled - 1.0).abs() < 1e-4,
        "expected settled at 1.0, got {settled}"
    );

    // 4. classic_center sets Align/Justify without centered-shrink, IdExt::slot formats dot-index,
    //    FINE_DRAG is f64 0.1, PointerInput converts to morf::Input, and OwnedScene survives frame drop.
    let centered = row([text("ok")]).classic_center();
    assert_eq!(centered.align, Some(Align::Center));
    assert_eq!(centered.justify, Some(morf::prelude::Justify::Center));
    assert_eq!(Id::of("band").slot(3), Id::of("band.3"));
    assert!((FINE_DRAG - 0.1).abs() < 1e-12);
    let ptr = PointerInput {
        pos: Some(Point::new(10.0, 10.0)),
        buttons: Buttons::PRIMARY,
        ..Default::default()
    };
    assert!(ptr.buttons.contains(Button::Primary));
    let owned = {
        let root = stack([block(40.0, 20.0).id("box").fill(white)]).classic_outline(|s| {
            Path::default()
                .move_to(Point::new(0.0, 0.0))
                .line_to(Point::new(s.width, 0.0))
                .line_to(Point::new(s.width, s.height))
                .close()
        });
        ui.classic_frame(root, Some(Size::new(60.0, 40.0)), ptr, 1.0 / 60.0)
            .expect("classic_frame")
            .scene
    };
    assert!(owned.surface("box").is_some());

    // 5. Real native window handle types exist (not stubs) for kurv/pitch-tracker host mappings.
    let _: fn(&baseview::Window) -> bool = baseview::Window::is_open;
    let _: fn(&wayland::FloatingWindow) -> ((u32, u32), f64) = wayland::FloatingWindow::size;
}

#[test]
fn color_ext_contrast_and_surface_text_value() {
    let t = Theme::DEFAULT;
    let c = t.palette.ink().contrast(t.palette.background());
    assert!(c >= Palette::AA_TEXT, "ink contrast on background: {c}");
    assert!((Color::srgb(1.0, 1.0, 1.0).contrast(Color::srgb(0.0, 0.0, 0.0)) - 21.0).abs() < 0.05);

    let mut ui = Ui::default();
    let tree = col([text("named-readout").id("readout"), text("4.2s")]);
    ui.frame(
        tree,
        Some(morf::prelude::Size::new(200.0, 100.0)),
        Default::default(),
        1.0 / 60.0,
    )
    .expect("frame");
    let sc = morf_kit_classic::scene(&ui).expect("scene");
    let named = sc.surface("readout").expect("named surface");
    assert_eq!(named.text_value.as_deref(), Some("named-readout"));
    assert_eq!(named.text_value(), Some("named-readout"));
    assert!(
        sc.surfaces()
            .any(|s| s.text_value.as_deref() == Some("4.2s")),
        "unnamed text elements expose text_value in surfaces()"
    );
}

#[test]
fn draw_hit_and_transparent_fill_leave_pixels_unchanged() {
    let theme = Theme::DEFAULT;
    let bg = Color::from_rgba8(64, 92, 138, 255);
    let make_scene = |with_hit: bool| {
        let mut ui = Ui::default();
        let layer = morf_kit_classic::canvas::canvas(move |sz| {
            let mut out = Vec::new();
            if with_hit {
                let rect = morf_kit_classic::canvas::Path::polyline(
                    [
                        Point::new(4.0, 4.0),
                        Point::new(sz.width - 4.0, 4.0),
                        Point::new(sz.width - 4.0, sz.height - 4.0),
                        Point::new(4.0, sz.height - 4.0),
                    ],
                    true,
                );
                out.push(morf_kit_classic::canvas::Draw::hit(
                    rect.clone(),
                    "hit-only",
                ));
                out.push(morf_kit_classic::canvas::Draw::fill(
                    rect,
                    Color::TRANSPARENT,
                ));
            }
            out
        })
        .w(64.0)
        .h(48.0);
        let root = stack([layer]).w(64.0).h(48.0).fill(bg).radius(0.0);
        let resolved = morf_kit_classic::roles::resolve(root, &theme, bg);
        ui.frame(
            resolved,
            Some(morf::prelude::Size::new(64.0, 48.0)),
            Default::default(),
            1.0 / 60.0,
        )
        .expect("frame");
        let mut renderer = morf::SoftwareRenderer::new(64, 48);
        let mut pm = morf::Pixmap::new(64, 48);
        renderer.render_scene(ui.scene(), &mut pm);
        pm.data().to_vec()
    };
    let base = make_scene(false);
    let with_hit = make_scene(true);
    assert_eq!(
        base, with_hit,
        "Draw::hit and transparent Draw::fill must not alter any pixel"
    );
}

#[test]
fn roles_crosswise_only_centers_perpendicular_axes() {
    let theme = Theme::DEFAULT;
    let bg = theme.palette.background();
    // Row parent with Align::Center: child Row is parallel (must NOT get Justify::Center),
    // child Col is perpendicular (MUST get Justify::Center + Align::Stretch).
    let row_parent = row([
        row([text("a")]).id("parallel-row"),
        col([text("b")]).id("perp-col"),
    ])
    .align(Align::Center);
    let resolved_row = morf_kit_classic::roles::resolve(row_parent, &theme, bg);
    assert_eq!(
        resolved_row.children[0].justify, None,
        "Row inside Row must not force Justify::Center"
    );
    assert_eq!(
        resolved_row.children[1].justify,
        Some(morf::prelude::Justify::Center),
        "Col inside Row (perpendicular axis) should center along parent cross axis"
    );
    assert_eq!(resolved_row.children[1].align_self, Some(Align::Stretch));

    // Symmetric check: Col parent with Align::Center.
    let col_parent = col([
        col([text("a")]).id("parallel-col"),
        row([text("b")]).id("perp-row"),
    ])
    .align(Align::Center);
    let resolved_col = morf_kit_classic::roles::resolve(col_parent, &theme, bg);
    assert_eq!(
        resolved_col.children[0].justify, None,
        "Col inside Col must not force Justify::Center"
    );
    assert_eq!(
        resolved_col.children[1].justify,
        Some(morf::prelude::Justify::Center),
        "Row inside Col (perpendicular axis) should center along parent cross axis"
    );
}

#[test]
fn meter_floor_color_and_peak_hold_follow_db_oracle() {
    // Analytic dB oracle: meter_position(level, floor) = clamp((20*log10(level) - floor) / -floor, 0..1).
    let floor = -54.0_f32;
    assert!((morf_kit_classic::widgets::meter_position(1.0, floor) - 1.0).abs() < 1e-6);
    assert!((morf_kit_classic::widgets::meter_position(0.0, floor) - 0.0).abs() < 1e-6);
    let half_scale = 10.0_f32.powf(-27.0 / 20.0);
    assert!((morf_kit_classic::widgets::meter_position(half_scale, floor) - 0.5).abs() < 1e-3);

    let mut ui = Ui::default();
    let m1 = morf_kit_classic::widgets::meter(&mut ui, "out", [0.5_f32, 0.25_f32])
        .floor(-54.0)
        .color(Color::from_rgba8(240, 60, 100, 255))
        .w(120.0)
        .h(10.0);
    assert!((m1.held() - 0.5).abs() < 1e-5);
    let theme = Theme::DEFAULT;
    let tree = morf_kit_classic::roles::resolve(m1.el(), &theme, theme.palette.background());
    ui.frame(
        tree,
        Some(morf::prelude::Size::new(140.0, 20.0)),
        Default::default(),
        1.0 / 60.0,
    )
    .expect("frame");
    assert!(!ui.scene().commands.is_empty());
}

#[test]
fn srgb_alpha_for_linear_matches_srgb_over_oracle() {
    let backdrops = [
        Color::from_rgba8(25, 25, 27, 255),
        Color::from_rgba8(54, 54, 56, 255),
    ];
    let tops = [
        Color::from_rgba8(255, 56, 92, 90),
        Color::from_rgba8(217, 70, 239, 128),
        Color::from_rgba8(0, 0, 0, 72),
    ];
    for under in backdrops {
        let u = under.to_linear_rgba();
        for top in tops {
            let want = morf_kit_classic::roles::over(top, under).to_linear_rgba();
            let eff = morf_kit_classic::roles::srgb_alpha_for_linear(top, under).to_linear_rgba();
            assert!(eff.a > 0.0 && eff.a < 1.0, "must stay translucent: {eff:?}");
            let got_r = u.r * (1.0 - eff.a) + eff.r * eff.a;
            let got_g = u.g * (1.0 - eff.a) + eff.g * eff.a;
            let got_b = u.b * (1.0 - eff.a) + eff.b * eff.a;
            assert!(
                (got_r - want.r).abs() < 1e-3
                    && (got_g - want.g).abs() < 1e-3
                    && (got_b - want.b).abs() < 1e-3,
                "linear composite ({got_r},{got_g},{got_b}) != sRGB over ({},{},{}) for top={top:?} under={under:?}",
                want.r,
                want.g,
                want.b
            );
        }
    }
}
