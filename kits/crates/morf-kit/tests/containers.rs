//! The surface law as painted: every family, role, emphasis and state stays legible, and the
//! canonical containers separate by tone, distance and concentric corners alone.
#![allow(clippy::unwrap_used)]

use morf::dsl::Radius;
use morf::prelude::*;
use morf_kit::plane::{AA_TEXT, NON_TEXT};
use morf_kit::testing::{Bench, pixel};
use morf_kit::{
    AccentScope, Edge, Emphasis, Family, Plane, RadiusRole, Role as Surf, Separation, Skin, State,
    Tokens, Tone, concentric, container, contrast_ratio, resolve_surface, treat,
};

const FAMILIES: [Family; 3] = [Family::Studio, Family::Graphite, Family::Obsidian];

/// Every built-in family, a light and a tinted look, and high contrast.
fn themes() -> Vec<Tokens> {
    let mut all: Vec<_> = FAMILIES.map(Tokens::for_family).into();
    all.extend([Look::StudioDark, Look::PaperLight].map(Tokens::from_look));
    let high: Vec<_> = all.iter().cloned().map(Tokens::high_contrast).collect();
    assert!(high.iter().all(Tokens::edged));
    assert!(!all.iter().any(Tokens::edged));
    all.extend(high);
    all
}

const SURFACES: [Surf; 7] = [
    Surf::Canvas,
    Surf::Group,
    Surf::Inset,
    Surf::Control,
    Surf::Field,
    Surf::Floating,
    Surf::Modal,
];

#[test]
fn every_surface_in_every_state_keeps_its_labels_and_edges_legible() {
    for t in themes() {
        for (role, parent) in SURFACES.iter().flat_map(|&r| SURFACES.map(|p| (r, p))) {
            for e in [
                Emphasis::Ink,
                Emphasis::Tonal,
                Emphasis::Outline,
                Emphasis::Quiet,
            ] {
                for s in [State::NONE, State::SELECTED] {
                    for (hover, press) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0)] {
                        let at = format!("{:?} {role:?} on {parent:?} {e:?}", t.family());
                        let under = t.tone(Tone::of(parent.assumed_plane()));
                        let f = resolve_surface(&t, role, parent, e, s, hover, press);
                        let ground = match f.fill {
                            Some(c) if c.0.a < 1.0 => under.mix(c.with_alpha(1.0), c.0.a),
                            Some(c) => c,
                            None => under,
                        };
                        for g in [ground, f.ramp.unwrap_or(ground)] {
                            let (ink, dim) = (contrast_ratio(f.ink, g), contrast_ratio(f.muted, g));
                            assert!(ink >= AA_TEXT && dim >= AA_TEXT, "{at}: {ink:.2} {dim:.2}");
                        }
                        if let Some((c, _)) = f.edge {
                            let edge = contrast_ratio(c, under);
                            assert!(edge >= NON_TEXT, "{at}: edge {edge:.2}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn nothing_is_bordered_at_rest_and_no_filled_surface_merges_with_its_parent() {
    for parent in Plane::ALL {
        for role in SURFACES {
            let tr = treat(
                role,
                parent,
                Emphasis::Tonal,
                State::NONE,
                Separation::Tonal,
            );
            assert_eq!(tr.edge, Edge::None, "{role:?} on {parent:?}");
            if !matches!(role, Surf::Canvas | Surf::Floating | Surf::Modal) {
                assert_ne!(tr.plane, parent, "{role:?} on {parent:?}");
            }
        }
    }
}

fn radius(el: &El) -> f32 {
    match el.style.radius {
        Some(Radius::Px(r)) => r,
        _ => 0.0,
    }
}

#[test]
fn containers_step_tone_and_group_by_distance_alone() {
    for family in FAMILIES {
        let t = Tokens::for_family(family);
        let colors = t.color_tokens();
        let leaf = |id: &str| block(40.0, 24.0).id(id);
        let mut b = Bench::new((400.0, 400.0));
        b.ui.set_color_tokens(&colors);
        b.frame(Input::default(), &mut |_| {
            col([container::card(
                &t,
                [
                    container::card(&t, [leaf("inner")]).id("card"),
                    container::group(&t, [leaf("a"), leaf("b")]).id("group"),
                    container::well(&t, [container::well(&t, [leaf("deep")]).id("well2")])
                        .id("well"),
                ],
            )
            .id("outer")])
            .plane(PlaneRole::Page)
            .w(Len::Fill)
            .h(Len::Fill)
        });
        let px = b.render(1.0);
        // Just inside the left edge, halfway down: the surface's own fill, clear of its corners.
        let shows = |id: &str, plane: Plane| {
            let r = b.rect(id);
            let got = pixel(&px, r.x + 3.0, r.y + r.h / 2.0);
            let want = colors.plane(plane).to_srgb_rgba8();
            let off = got.iter().zip(want).map(|(a, b)| a.abs_diff(b)).max();
            assert!(off <= Some(1), "{family:?} {id}: {got:?}, not {want:?}");
        };
        shows("outer", Plane::Panel);
        shows("card", Plane::Raised);
        shows("group", Plane::Panel);
        shows("well", Plane::Well);
        shows("well2", Plane::Page);

        let (a, c) = (b.rect("a"), b.rect("b"));
        assert!(
            (c.y - (a.y + a.h) - t.rhythm().peer).abs() < 0.5,
            "group gap"
        );
        let (outer, card) = (b.rect("outer"), b.rect("card"));
        assert!(
            (card.x - outer.x - t.rhythm().group).abs() < 0.5,
            "card pad"
        );
    }
}

#[test]
fn nested_corners_are_concentric_through_layout_and_never_square() {
    let t = Tokens::studio();
    let r = t.rhythm();
    let nested = container::card(&t, [row([container::card(&t, [])]).pad(r.pair)]);
    let outer = radius(&nested);
    let inner = radius(&nested.children[0].children[0]);
    let control = t.radius_for(RadiusRole::Control);
    assert_eq!(inner, concentric(outer, r.group + r.pair).max(control));
    assert!(outer > inner && inner > 0.0);
    // A filled button keeps the corners of the outlined one beside it.
    let button = |e| Skin::control(e).apply(&t, row([]));
    let el = container::card(&t, [button(Emphasis::Tonal), button(Emphasis::Outline)]);
    assert_eq!(radius(&el.children[0]), radius(&el.children[1]));
    let square = Tokens::graphite();
    let el = container::card(&square, [container::card(&square, [])]);
    assert_eq!((radius(&el), radius(&el.children[0])), (0.0, 0.0));
}

#[test]
fn a_skin_follows_the_scope_around_it() {
    let t = Tokens::studio();
    let colors = t.color_tokens();
    let mut b = Bench::new((100.0, 100.0));
    b.ui.set_color_tokens(&colors);
    for scope in [AccentScope::Positive, AccentScope::Danger] {
        b.frame(Input::default(), &mut |_| {
            col([Skin::control(Emphasis::Ink).apply(&t, block(60.0, 40.0).id("go"))]).accent(scope)
        });
        let px = b.render(1.0);
        let r = b.rect("go");
        let got = pixel(&px, r.x + 30.0, r.y + 20.0);
        let want = colors.accent(scope).fill.to_srgb_rgba8();
        assert!(
            got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1),
            "{got:?} {want:?}"
        );
    }
}

/// Writes one sheet per theme for a human to look at: `cargo test -- --ignored sheets`.
#[test]
#[ignore = "writes images"]
fn sheets() {
    let dir = std::env::var("MORF_SHEETS").unwrap();
    let mut themes: Vec<_> = FAMILIES.map(Tokens::for_family).into();
    themes.push(Tokens::from_look(Look::PaperLight));
    themes.push(Tokens::studio().high_contrast());
    for (i, t) in themes.iter().enumerate() {
        for size in [(720.0, 420.0), (420.0, 640.0)] {
            let mut b = Bench::new(size);
            b.ui.set_color_tokens(&t.color_tokens());
            b.frame(Input::default(), &mut |_| {
                let button = |label: &str, skin: Skin| {
                    let ink = skin.ink(t);
                    skin.apply(t, row([text(label).fill(ink)]).pad((4.0, 12.0)))
                };
                let buttons = || {
                    container::strip(
                        t,
                        [
                            button("Render", Skin::control(Emphasis::Ink)),
                            button("Tonal", Skin::control(Emphasis::Tonal)),
                            button("Outline", Skin::control(Emphasis::Outline)),
                            button(
                                "Focus",
                                Skin::control(Emphasis::Tonal).state(State::FOCUS_VISIBLE),
                            ),
                        ],
                    )
                };
                let card = |name: &str, scope| {
                    container::card(
                        t,
                        [
                            text(name).fill(Role::Ink),
                            buttons(),
                            container::card(
                                t,
                                [
                                    text("Nested").fill(Role::Ink),
                                    container::well(
                                        t,
                                        [
                                            text("Well").fill(Role::Ink),
                                            container::well(t, [text("Well in well")]),
                                        ],
                                    ),
                                ],
                            ),
                        ],
                    )
                    .accent(scope)
                };
                col([
                    container::bar(t, [text("Header")], [text("End")]),
                    container::rack(
                        t,
                        [
                            card("Primary", AccentScope::Primary),
                            card("Secondary", AccentScope::Secondary),
                            container::popover(t, [text("Popover"), text("No border")]),
                        ],
                    ),
                ])
                .gap(t.rhythm().peer)
                .pad(t.rhythm().group)
                .plane(PlaneRole::Page)
                .w(Len::Fill)
                .h(Len::Fill)
            });
            let px = b.render(2.0);
            let (w, h) = (size.0 as usize * 2, size.1 as usize * 2);
            let mut out = format!("P6 {w} {h} 255\n").into_bytes();
            for y in 0..h {
                for x in 0..w {
                    out.extend(&pixel(&px, x as f32, y as f32)[..3]);
                }
            }
            std::fs::write(format!("{dir}/{i}-{}.ppm", size.0), out).unwrap();
        }
    }
}

#[test]
fn strip_nowrap_keeps_overflowing_items_on_one_line() {
    let t = Tokens::studio();
    let mut b = Bench::new((160.0, 120.0));
    b.frame(Input::default(), &mut |_| {
        let items = |prefix: &str| {
            [
                block(70.0, 20.0).fixed().id(format!("{prefix}.0")),
                block(70.0, 20.0).fixed().id(format!("{prefix}.1")),
                block(70.0, 20.0).fixed().id(format!("{prefix}.2")),
            ]
        };
        col([
            container::strip(&t, items("wrap")),
            container::strip_nowrap(&t, items("nowrap")),
        ])
        .gap(8.0)
        .w(160.0)
    });
    assert!(
        b.rect("wrap.2").y > b.rect("wrap.0").y,
        "container::strip wraps onto a second line"
    );
    assert_eq!(b.rect("nowrap.1").y, b.rect("nowrap.0").y);
    assert_eq!(b.rect("nowrap.2").y, b.rect("nowrap.0").y);
    assert!(b.rect("nowrap.0").x < b.rect("nowrap.1").x);
    assert!(b.rect("nowrap.1").x < b.rect("nowrap.2").x);
}

#[test]
fn spectrum2_space_scale_and_proximity_containers_enforce_exact_gaps() {
    let sp = morf_kit::Space::spectrum2();
    assert_eq!(
        (sp.xs, sp.s, sp.m, sp.l, sp.xl, sp.xxl()),
        (4.0, 6.0, 8.0, 12.0, 16.0, 24.0)
    );

    let t = Tokens::studio();
    let mut b = Bench::new((640.0, 240.0));
    b.frame(Input::default(), &mut |_| {
        col([
            container::header_body(
                &t,
                block(100.0, 20.0).fixed().id("hdr"),
                block(100.0, 30.0).fixed().id("body"),
            ),
            container::field_row(&t, "Gain", block(60.0, 20.0).fixed().id("field_ctrl"))
                .id("field_row"),
            container::form_pair(&t, "Scale", 96.0, block(60.0, 20.0).fixed().id("pair_ctrl"))
                .id("form_pair"),
        ])
        .gap(t.space.m)
        .w(Len::Fill)
    });

    let (hdr, body) = (b.rect("hdr"), b.rect("body"));
    assert!(
        ((body.y - (hdr.y + hdr.h)) - t.space.l).abs() < 0.5,
        "header_body gap must equal t.space.l (12 px)"
    );

    let (fr, fc) = (b.rect("field_row"), b.rect("field_ctrl"));
    assert!(
        fc.x - fr.x < 160.0,
        "field_row must keep label and control snug without a full-width spacer chasm: {fr:?} vs {fc:?}"
    );

    let (fp, pc) = (b.rect("form_pair"), b.rect("pair_ctrl"));
    assert!(
        ((pc.x - fp.x) - (96.0 + t.space.s)).abs() < 0.5,
        "form_pair control must start right after label_w + t.space.s: {fp:?} vs {pc:?}"
    );
}
