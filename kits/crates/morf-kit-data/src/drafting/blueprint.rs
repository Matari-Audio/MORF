//! Polymorphic 6-Shape 2D Architectural Drafting Blueprint (`BlueprintViewModel`).
//!
//! Pure plain-data rendering (`Vec<Draw>`) and pixel-exact interactive handle hit-testing with
//! ZERO external physics dependency. Every one of the 6 pure continuum topologies projects
//! its own dedicated 2D elevation and companion cross-section/plan view directly from
//! `(BlueprintTopology, BlueprintShape5D, water_fill, strike_height, strike_angle_deg, prisms)`:
//!
//! 1. `CastShell`      — C² axisymmetric bell meridian + annular lip/wall caliper + nodal circles + oblique protractor.
//! 2. `BeamTube`       — Vertical tube/bar elevation + annular bore/wall cross-section + end-plug/arch undercut + bending nodal lines (`0.224 L`, `0.776 L`).
//! 3. `StemmedVessel`  — Stemmed crystal goblet/chalice silhouette + rim caliper + live water-fill meniscus + circular rim bow orbit.
//! 4. `ShallowPlate`   — Side camber/boss cross-section (flat Chau vs domed Opera) + top concentric gong face with radial taper & nodal rings.
//! 5. `MindlinSlab`    — Obtuse pentagonal *Bianqing* L-slab elevation (`108°..165°` vertex + bottom arch + apex nodal hole) + bevelled thickness caliper.
//! 6. `CoupledCluster` — Freestanding faceted mineral matrix base + multi-spire crystal cluster elevation & plan driven by compiled prism geometry.

use std::f64::consts::{PI, TAU};

use morf::Rect;
use morf::geometry::Point;
use morf::geometry::vector::{Draw, Path};

use super::ResonatorBody;
use super::caliper::{CaliperState, CaliperZone, draw_caliper_with_palette, hit_zone};
use super::meridian::{
    KnotHandle, MeridianCoating, MeridianLayout, MeridianPoint, MeridianState, NodalTick,
    draw_meridian_with_palette, sample_at_xi, strike_angle_from_point, strike_xi_from_point,
};
use super::theme::{DraftPalette, arrowhead, dashed, paint, segment, srgb_color, stroke, weight};

const HANDLE_GRAB_PX: f32 = 16.0;

/// The 6 exhaustive pure continuum topologies for acoustic blueprint drafting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BlueprintTopology {
    #[default]
    CastShell = 0,
    BeamTube = 1,
    StemmedVessel = 2,
    ShallowPlate = 3,
    MindlinSlab = 4,
    CoupledCluster = 5,
}

impl BlueprintTopology {
    pub const ALL: [Self; 6] = [
        Self::CastShell,
        Self::BeamTube,
        Self::StemmedVessel,
        Self::ShallowPlate,
        Self::MindlinSlab,
        Self::CoupledCluster,
    ];

    /// Topology-specific human labels for the 5 universal `Shape5D` axes:
    /// `[Scale, WallRatio, Profile, ArchBoss, Asymmetry]`.
    #[must_use]
    pub const fn axis_labels(self) -> [&'static str; 5] {
        match self {
            Self::CastShell => ["Scale", "Wall", "Waist Flare", "Soundbow", "Asymmetry"],
            Self::BeamTube => ["Length", "Outer Dia", "Bore / Taper", "Plug / Cut", "Twist"],
            Self::StemmedVessel => ["Rim Dia", "Wall", "Bowl Curve", "Stem Clamp", "Ovality"],
            Self::ShallowPlate => ["Disc Dia", "Wall", "Rim Taper", "Boss Camber", "Cord Asym"],
            Self::MindlinSlab => [
                "Wing Len",
                "Thick Ratio",
                "Wing Ratio",
                "Vertex Angle",
                "Taper Asym",
            ],
            Self::CoupledCluster => [
                "Cluster Scale",
                "Base / Aspect",
                "Spire Spread",
                "Bridge / Splay",
                "Detune",
            ],
        }
    }

    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::CastShell => "Cast Shell",
            Self::BeamTube => "Beam / Tube",
            Self::StemmedVessel => "Stemmed Vessel",
            Self::ShallowPlate => "Shallow Plate",
            Self::MindlinSlab => "Mindlin Slab",
            Self::CoupledCluster => "Coupled Cluster",
        }
    }

    #[must_use]
    pub const fn from_index(idx: usize) -> Self {
        match idx {
            0 => Self::CastShell,
            1 => Self::BeamTube,
            2 => Self::StemmedVessel,
            3 => Self::ShallowPlate,
            4 => Self::MindlinSlab,
            _ => Self::CoupledCluster,
        }
    }

    #[must_use]
    pub const fn to_body(self) -> ResonatorBody {
        match self {
            Self::CastShell => ResonatorBody::Bell,
            Self::BeamTube => ResonatorBody::Tube,
            Self::StemmedVessel => ResonatorBody::Vessel,
            Self::ShallowPlate => ResonatorBody::Gong,
            Self::MindlinSlab => ResonatorBody::Stone,
            Self::CoupledCluster => ResonatorBody::Cluster,
        }
    }

    #[must_use]
    pub const fn from_body(body: ResonatorBody) -> Self {
        match body {
            ResonatorBody::Bell => Self::CastShell,
            ResonatorBody::Tube => Self::BeamTube,
            ResonatorBody::Vessel => Self::StemmedVessel,
            ResonatorBody::Gong => Self::ShallowPlate,
            ResonatorBody::Stone => Self::MindlinSlab,
            ResonatorBody::Cluster => Self::CoupledCluster,
        }
    }
}

/// Which of the 5 `Shape5D` axes a 2D blueprint handle controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlueprintAxis {
    Scale = 0,
    WallRatio = 1,
    Profile = 2,
    ArchBoss = 3,
    Asymmetry = 4,
}

impl BlueprintAxis {
    pub const ALL: [Self; 5] = [
        Self::Scale,
        Self::WallRatio,
        Self::Profile,
        Self::ArchBoss,
        Self::Asymmetry,
    ];

    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Interactive hit target on the primary 2D elevation blueprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlueprintHit {
    Axis(BlueprintAxis),
    StrikeHeight,
    StrikeAngle,
}

/// Interactive hit target on the companion 2D section / caliper view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlueprintSectionHit {
    None,
    OuterScale,
    InnerWall,
}

/// Plain-data universal 5D shape vector mirrored from `bell-fdtd::Shape5D`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlueprintShape5D {
    pub scale: f64,
    pub wall_ratio: f64,
    pub profile: f64,
    pub arch_boss: f64,
    pub asymmetry: f64,
}

impl Default for BlueprintShape5D {
    fn default() -> Self {
        Self {
            scale: 1.0,
            wall_ratio: 1.0,
            profile: 0.0,
            arch_boss: 0.0,
            asymmetry: 0.0,
        }
    }
}

impl BlueprintShape5D {
    #[must_use]
    pub fn clamped(self) -> Self {
        Self {
            scale: finite_or(self.scale, 1.0).clamp(0.35, 2.5),
            wall_ratio: finite_or(self.wall_ratio, 1.0).clamp(0.35, 2.5),
            profile: finite_or(self.profile, 0.0).clamp(-1.0, 1.0),
            arch_boss: finite_or(self.arch_boss, 0.0).clamp(-1.0, 1.0),
            asymmetry: finite_or(self.asymmetry, 0.0).clamp(0.0, 1.0),
        }
    }

    #[must_use]
    pub fn scale_norm(self) -> f64 {
        ((self.scale - 0.35) / (2.5 - 0.35)).clamp(0.0, 1.0)
    }

    #[must_use]
    pub fn wall_norm(self) -> f64 {
        ((self.wall_ratio - 0.35) / (2.5 - 0.35)).clamp(0.0, 1.0)
    }
}

/// Plain-data projection of one compiled crystal spire for the `CoupledCluster` blueprint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlueprintPrism {
    pub freq_hz: f64,
    /// Relative spire length normalized into `0.2..=1.0`.
    pub length_norm: f64,
    /// Relative spire half-width normalized into `0.08..=0.40`.
    pub radius_norm: f64,
    /// Splay tilt in radians (`-0.8..=+0.8`).
    pub tilt_rad: f64,
    /// Horizontal stereo/spatial position along the mineral base (`-1.0..=+1.0`).
    pub pan: f64,
}

/// One interactive draggable control handle projected onto screen space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlueprintHandle {
    pub hit: BlueprintHit,
    pub pos: Point,
    pub label: &'static str,
    pub active: bool,
}

/// Pure commodity drafting shape codes (`0..=18`) decoupling 2D elevation/section blueprints
/// from the 6 base continuum topologies.
pub const DRAFT_SHAPE_BELL: u8 = 0;
pub const DRAFT_SHAPE_CYLINDER_BELL: u8 = 1;
pub const DRAFT_SHAPE_HANDBELL: u8 = 2;
pub const DRAFT_SHAPE_PRISM_BELL: u8 = 3;
pub const DRAFT_SHAPE_TUBE: u8 = 4;
pub const DRAFT_SHAPE_HEMISPHERE_BOWL: u8 = 5;
pub const DRAFT_SHAPE_CYLINDER_BOWL: u8 = 6;
pub const DRAFT_SHAPE_NESTED_BOWLS: u8 = 7;
pub const DRAFT_SHAPE_GOBLET: u8 = 8;
pub const DRAFT_SHAPE_GONG: u8 = 9;
pub const DRAFT_SHAPE_CYMBAL: u8 = 10;
pub const DRAFT_SHAPE_CROTALE: u8 = 11;
pub const DRAFT_SHAPE_RECT_PLATE: u8 = 12;
pub const DRAFT_SHAPE_L_SLAB: u8 = 13;
pub const DRAFT_SHAPE_MALLET_BAR: u8 = 14;
pub const DRAFT_SHAPE_TRIANGLE: u8 = 15;
pub const DRAFT_SHAPE_JINGLE_CLUSTER: u8 = 16;
pub const DRAFT_SHAPE_FACET_BELL: u8 = 17;
pub const DRAFT_SHAPE_CRYSTAL_CLUSTER: u8 = 18;

const fn default_draft_shape(topology: BlueprintTopology) -> u8 {
    match topology {
        BlueprintTopology::CastShell => DRAFT_SHAPE_BELL,
        BlueprintTopology::BeamTube => DRAFT_SHAPE_TUBE,
        BlueprintTopology::StemmedVessel => DRAFT_SHAPE_GOBLET,
        BlueprintTopology::ShallowPlate => DRAFT_SHAPE_GONG,
        BlueprintTopology::MindlinSlab => DRAFT_SHAPE_L_SLAB,
        BlueprintTopology::CoupledCluster => DRAFT_SHAPE_CRYSTAL_CLUSTER,
    }
}

/// Exhaustive 2D drafting view model shared by rendering, hit-testing, and contract tests.
#[derive(Debug, Clone, PartialEq)]
pub struct BlueprintViewModel {
    pub topology: BlueprintTopology,
    /// Decoupled commodity drafting shape code (`DRAFT_SHAPE_*`, `0..=18`).
    pub geometry: u8,
    /// Commodity mounting hardware code (`0..=7`).
    pub mount_kind: u8,
    /// Commodity shape variant flag (`0` default).
    pub variant: u8,
    pub shape: BlueprintShape5D,
    pub axis_labels: [&'static str; 5],
    pub water_fill: f64,
    pub strike_height: f64,
    pub strike_angle_deg: f64,
    pub is_bow: bool,
    pub is_clapper: bool,
    pub pulse: f64,
    pub rim_flex: f64,
    pub mass_kg: f64,
    pub coating_mm: f64,
    pub show_nodes: bool,
    pub nodes: Vec<NodalTick>,
    pub material_rgb: [f32; 3],
    pub bell_samples: Vec<MeridianPoint>,
    pub bell_lip_radius_m: f64,
    pub bell_wall_mm: f64,
    pub bell_eps: [f64; 3],
    pub prisms: Vec<BlueprintPrism>,
    pub active_hit: Option<BlueprintHit>,
}

impl BlueprintViewModel {
    #[must_use]
    pub fn new(topology: BlueprintTopology, shape: BlueprintShape5D) -> Self {
        let shape = shape.clamped();
        Self {
            topology,
            geometry: default_draft_shape(topology),
            mount_kind: 0,
            variant: 0,
            shape,
            axis_labels: topology.axis_labels(),
            water_fill: 0.0,
            strike_height: 0.18,
            strike_angle_deg: 0.0,
            is_bow: false,
            is_clapper: false,
            pulse: 0.0,
            rim_flex: 0.0,
            mass_kg: 18.0,
            coating_mm: 0.0,
            show_nodes: true,
            nodes: vec![
                NodalTick {
                    xi: 0.28,
                    suppressed: false,
                },
                NodalTick {
                    xi: 0.62,
                    suppressed: false,
                },
            ],
            material_rgb: [0.76, 0.56, 0.28],
            bell_samples: default_bell_samples(shape),
            bell_lip_radius_m: 0.28 * shape.scale,
            bell_wall_mm: 24.0 * shape.wall_ratio,
            bell_eps: [shape.asymmetry * 0.04, 0.0, 0.0],
            prisms: default_cluster_prisms(shape),
            active_hit: None,
        }
    }

    #[must_use]
    pub fn with_water_fill(mut self, water_fill: f64) -> Self {
        self.water_fill = finite_or(water_fill, 0.0).clamp(0.0, 1.0);
        self
    }

    #[must_use]
    pub fn with_strike(mut self, strike_height: f64, strike_angle_deg: f64) -> Self {
        self.strike_height = finite_or(strike_height, 0.14).clamp(0.02, 0.85);
        self.strike_angle_deg = finite_or(strike_angle_deg, 0.0).clamp(-75.0, 75.0);
        self
    }

    #[must_use]
    pub fn with_exciter_flags(
        mut self,
        is_bow: bool,
        is_clapper: bool,
        pulse: f64,
        rim_flex: f64,
    ) -> Self {
        self.is_bow = is_bow;
        self.is_clapper = is_clapper;
        self.pulse = finite_or(pulse, 0.0).clamp(0.0, 1.0);
        self.rim_flex = finite_or(rim_flex, 0.0).clamp(-1.0, 1.0);
        self
    }

    #[must_use]
    pub fn with_physical(mut self, mass_kg: f64, coating_mm: f64, material_rgb: [f32; 3]) -> Self {
        self.mass_kg = finite_or(mass_kg, 18.0).max(0.05);
        self.coating_mm = finite_or(coating_mm, 0.0).max(0.0);
        self.material_rgb = material_rgb;
        self
    }

    #[must_use]
    pub fn with_nodes(mut self, show_nodes: bool, nodes: Vec<NodalTick>) -> Self {
        self.show_nodes = show_nodes;
        self.nodes = nodes;
        self
    }

    #[must_use]
    pub fn with_bell_geometry(
        mut self,
        samples: Vec<MeridianPoint>,
        lip_radius_m: f64,
        wall_mm: f64,
        eps: [f64; 3],
    ) -> Self {
        if samples.len() >= 2 {
            self.bell_samples = samples;
        }
        self.bell_lip_radius_m = finite_or(lip_radius_m, 0.28).max(0.02);
        self.bell_wall_mm = finite_or(wall_mm, 20.0).max(0.5);
        self.bell_eps = eps;
        self
    }

    #[must_use]
    pub fn with_prisms(mut self, prisms: Vec<BlueprintPrism>) -> Self {
        if !prisms.is_empty() {
            self.prisms = prisms;
        }
        self
    }

    #[must_use]
    pub fn with_active_hit(mut self, hit: Option<BlueprintHit>) -> Self {
        self.active_hit = hit;
        self
    }

    #[must_use]
    pub fn with_geometry(mut self, geometry: u8, mount_kind: u8, variant: u8) -> Self {
        self.geometry = geometry.min(DRAFT_SHAPE_CRYSTAL_CLUSTER);
        self.mount_kind = mount_kind;
        self.variant = variant;
        self
    }

    /// Whether this drafting shape uses the axisymmetric cast-bell meridian & caliper layout.
    #[inline]
    #[must_use]
    pub const fn uses_cast_meridian(&self) -> bool {
        matches!(
            self.geometry,
            DRAFT_SHAPE_BELL
                | DRAFT_SHAPE_CYLINDER_BELL
                | DRAFT_SHAPE_HANDBELL
                | DRAFT_SHAPE_FACET_BELL
        )
    }

    /// Returns all 7 interactive 2D handles (5 `Shape5D` axes + `StrikeHeight` + `StrikeAngle`)
    /// projected into screen coordinates inside `r`.
    #[must_use]
    pub fn handles(&self, r: Rect) -> Vec<BlueprintHandle> {
        let bed = inset_bed(r);
        let labels = self.axis_labels;
        let mk = |hit: BlueprintHit, pos: Point, label: &'static str| BlueprintHandle {
            hit,
            pos,
            label,
            active: self.active_hit == Some(hit),
        };

        let horizontal_shape = matches!(
            self.geometry,
            DRAFT_SHAPE_NESTED_BOWLS
                | DRAFT_SHAPE_CYMBAL
                | DRAFT_SHAPE_CROTALE
                | DRAFT_SHAPE_MALLET_BAR
                | DRAFT_SHAPE_TRIANGLE
        );
        if !self.uses_cast_meridian()
            && !matches!(
                self.geometry,
                DRAFT_SHAPE_TUBE
                    | DRAFT_SHAPE_GOBLET
                    | DRAFT_SHAPE_GONG
                    | DRAFT_SHAPE_L_SLAB
                    | DRAFT_SHAPE_CRYSTAL_CLUSTER
            )
        {
            return self.archetype_handles(bed, labels, horizontal_shape);
        }

        match self.topology {
            BlueprintTopology::CastShell => {
                let lay = MeridianLayout::compute(r, &self.bell_samples);
                let s0 = sample_at_xi(&self.bell_samples, 0.0);
                let s_mid = sample_at_xi(&self.bell_samples, 0.50);
                let s_sh = sample_at_xi(&self.bell_samples, 0.78);
                let s_top = sample_at_xi(&self.bell_samples, 1.0);

                // Exact lip knot matches MeridianLayout::knot_point for CastShell backwards compatibility!
                let k_scale = lay.knot_point(
                    &KnotHandle {
                        xi: 0.0,
                        r_out: s0.r_out,
                        z: s0.z,
                        active: false,
                    },
                    self.rim_flex,
                );
                let k_wall = Point::new(
                    lay.center_x - s_mid.r_in as f32 * lay.scale,
                    lay.to_screen(s_mid.r_in, s_mid.z).y,
                );
                let k_prof = lay.knot_point(
                    &KnotHandle {
                        xi: 0.50,
                        r_out: s_mid.r_out,
                        z: s_mid.z,
                        active: false,
                    },
                    self.rim_flex,
                );
                let k_boss = lay.knot_point(
                    &KnotHandle {
                        xi: 0.78,
                        r_out: s_sh.r_out,
                        z: s_sh.z,
                        active: false,
                    },
                    self.rim_flex,
                );
                let k_asym = Point::new(
                    lay.center_x
                        + (lay.max_r as f32 * lay.scale * 0.42
                            + 22.0
                            + self.shape.asymmetry as f32 * 18.0)
                            .min(bed.w * 0.44),
                    lay.to_screen(s_top.r_out, s_top.z).y + 10.0,
                );
                let mer_state = self.cast_shell_meridian_state(&[]);
                let sg = lay.strike_geometry(&mer_state);
                vec![
                    mk(BlueprintHit::Axis(BlueprintAxis::Scale), k_scale, labels[0]),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::WallRatio),
                        k_wall,
                        labels[1],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::Profile),
                        k_prof,
                        labels[2],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::ArchBoss),
                        k_boss,
                        labels[3],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::Asymmetry),
                        k_asym,
                        labels[4],
                    ),
                    mk(BlueprintHit::StrikeHeight, sg.impact, "Strike"),
                    mk(BlueprintHit::StrikeAngle, sg.angle_handle, "Angle"),
                ]
            }
            BlueprintTopology::BeamTube => {
                let g = tube_geom(bed, self.shape);
                let strike_y = g.bot_y - self.strike_height as f32 * g.height;
                let strike_x = g.cx - g.r_at(self.strike_height as f32);
                let (head, _) = strike_vector_head(
                    Point::new(strike_x, strike_y),
                    (-1.0, 0.0),
                    self.strike_angle_deg,
                    26.0,
                );
                vec![
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::Scale),
                        Point::new(g.cx, g.top_y),
                        labels[0],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::WallRatio),
                        Point::new(g.cx + g.r_out, g.cy),
                        labels[1],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::Profile),
                        Point::new(g.cx + g.r_in_top, g.top_y + g.height * 0.28),
                        labels[2],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::ArchBoss),
                        Point::new(g.cx, g.bot_y - g.plug_h),
                        labels[3],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::Asymmetry),
                        Point::new(
                            g.cx + g.r_out + 18.0,
                            g.bot_y - g.height * 0.18 - g.twist_px,
                        ),
                        labels[4],
                    ),
                    mk(
                        BlueprintHit::StrikeHeight,
                        Point::new(strike_x, strike_y),
                        "Strike",
                    ),
                    mk(BlueprintHit::StrikeAngle, head, "Angle"),
                ]
            }
            BlueprintTopology::StemmedVessel => {
                let g = vessel_geom(bed, self.shape);
                let u = self.strike_height.clamp(0.10, 0.98) as f32;
                let sy = g.bowl_bot_y - u * g.bowl_h;
                let sx = g.cx - g.bowl_r(u);
                let (head, _) = strike_vector_head(
                    Point::new(sx, sy),
                    (-1.0, -0.15),
                    self.strike_angle_deg,
                    24.0,
                );
                vec![
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::Scale),
                        Point::new(g.cx + g.rim_r, g.rim_y),
                        labels[0],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::WallRatio),
                        Point::new(g.cx - g.rim_r + g.wall_px, g.rim_y + 18.0),
                        labels[1],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::Profile),
                        Point::new(g.cx + g.bowl_r(0.45), g.bowl_bot_y - 0.45 * g.bowl_h),
                        labels[2],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::ArchBoss),
                        Point::new(g.cx + g.stem_r, g.bowl_bot_y + g.stem_h * 0.5),
                        labels[3],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::Asymmetry),
                        Point::new(g.cx + g.rim_r * 0.55, g.rim_y - g.oval_px),
                        labels[4],
                    ),
                    mk(BlueprintHit::StrikeHeight, Point::new(sx, sy), "Strike"),
                    mk(BlueprintHit::StrikeAngle, head, "Angle"),
                ]
            }
            BlueprintTopology::ShallowPlate => {
                let g = plate_geom(bed, self.shape);
                let sy = g.cy + (0.5 - self.strike_height as f32) * (g.disc_r * 1.5);
                let r_norm = ((sy - g.cy).abs() / g.disc_r.max(1.0)).clamp(0.0, 1.0);
                let sx = g.cx - g.z_at(r_norm) - g.wall_px * 0.5;
                let (head, _) = strike_vector_head(
                    Point::new(sx, sy),
                    (-1.0, 0.0),
                    self.strike_angle_deg,
                    26.0,
                );
                vec![
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::Scale),
                        Point::new(g.cx, g.cy - g.disc_r),
                        labels[0],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::WallRatio),
                        Point::new(g.cx + g.wall_px + 6.0, g.cy + g.disc_r * 0.45),
                        labels[1],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::Profile),
                        Point::new(g.cx + g.rim_depth, g.cy + g.disc_r * 0.88),
                        labels[2],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::ArchBoss),
                        Point::new(g.cx - g.boss_px - g.dish_px, g.cy),
                        labels[3],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::Asymmetry),
                        Point::new(g.cx + 12.0, g.cy - g.cord_y),
                        labels[4],
                    ),
                    mk(BlueprintHit::StrikeHeight, Point::new(sx, sy), "Strike"),
                    mk(BlueprintHit::StrikeAngle, head, "Angle"),
                ]
            }
            BlueprintTopology::MindlinSlab => {
                let g = slab_geom(bed, self.shape);
                let t = (0.24 + 0.62 * self.strike_height.clamp(0.02, 0.85)) as f32;
                let sx = g.long_tip.x + (g.apex.x - g.long_tip.x) * t;
                let sy = g.long_tip.y + (g.apex.y - g.long_tip.y) * t;
                let (head, _) = strike_vector_head(
                    Point::new(sx, sy),
                    (0.35, -0.94),
                    self.strike_angle_deg,
                    24.0,
                );
                vec![
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::Scale),
                        g.long_tip,
                        labels[0],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::WallRatio),
                        Point::new(g.apex.x, g.apex.y + g.thick_px.max(24.0)),
                        labels[1],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::Profile),
                        g.short_tip,
                        labels[2],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::ArchBoss),
                        g.apex,
                        labels[3],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::Asymmetry),
                        g.arch_mid,
                        labels[4],
                    ),
                    mk(BlueprintHit::StrikeHeight, Point::new(sx, sy), "Strike"),
                    mk(BlueprintHit::StrikeAngle, head, "Angle"),
                ]
            }
            BlueprintTopology::CoupledCluster => {
                let g = cluster_geom(bed, self.shape, &self.prisms);
                let tall = g.tallest_tip;
                let left_spire = g
                    .spires
                    .first()
                    .map_or(Point::new(g.cx - g.base_rx * 0.5, g.base_y - 45.0), |s| {
                        s.mid
                    });
                let right_spire = g
                    .spires
                    .last()
                    .map_or(Point::new(g.cx + g.base_rx * 0.5, g.base_y - 45.0), |s| {
                        s.tip
                    });
                let strike_pt = Point::new(
                    left_spire.x,
                    g.base_y
                        - self.strike_height.clamp(0.10, 0.92) as f32
                            * (g.base_y - tall.y).max(24.0),
                );
                let (head, _) =
                    strike_vector_head(strike_pt, (-0.95, -0.30), self.strike_angle_deg, 24.0);
                vec![
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::Scale),
                        Point::new(g.cx + g.base_rx, g.base_y),
                        labels[0],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::WallRatio),
                        Point::new(g.cx, g.base_y + g.base_h),
                        labels[1],
                    ),
                    mk(BlueprintHit::Axis(BlueprintAxis::Profile), tall, labels[2]),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::ArchBoss),
                        right_spire,
                        labels[3],
                    ),
                    mk(
                        BlueprintHit::Axis(BlueprintAxis::Asymmetry),
                        Point::new(
                            g.cx - g.base_rx * 0.85,
                            g.base_y + g.base_h * 0.5 + g.detune_px,
                        ),
                        labels[4],
                    ),
                    mk(BlueprintHit::StrikeHeight, strike_pt, "Strike"),
                    mk(BlueprintHit::StrikeAngle, head, "Angle"),
                ]
            }
        }
    }

    /// Hit-tests `pt` (in canvas-local coordinates of `r`) against all interactive handles.
    #[must_use]
    pub fn hit_test(&self, r: Rect, pt: Point) -> Option<BlueprintHit> {
        if !pt.x.is_finite() || !pt.y.is_finite() {
            return None;
        }
        let handles = self.handles(r);
        let mut best: Option<(f32, BlueprintHit)> = None;
        for h in handles {
            let d = (pt.x - h.pos.x).hypot(pt.y - h.pos.y);
            if d <= HANDLE_GRAB_PX && best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, h.hit));
            }
        }
        best.map(|(_, hit)| hit)
    }

    /// Hit-tests the companion section / caliper pane (`CALIPER_ID`).
    #[must_use]
    pub fn section_hit_test(&self, r: Rect, pt: Point) -> BlueprintSectionHit {
        if !pt.x.is_finite() || !pt.y.is_finite() {
            return BlueprintSectionHit::None;
        }
        if self.uses_cast_meridian() {
            let cs = self.caliper_state(false, false);
            return match hit_zone(r, pt, &cs) {
                CaliperZone::OuterLip => BlueprintSectionHit::OuterScale,
                CaliperZone::InnerWall => BlueprintSectionHit::InnerWall,
                CaliperZone::None => BlueprintSectionHit::None,
            };
        }
        let m = section_metrics(r, self.shape);
        let d = (pt.x - m.cx).hypot(pt.y - m.cy);
        let d_out = (d - m.outer_r).abs();
        let d_in = (d - m.inner_r).abs();
        if d_out <= 12.0 && (d_out <= d_in || d_in > 12.0) {
            BlueprintSectionHit::OuterScale
        } else if d_in <= 12.0 {
            BlueprintSectionHit::InnerWall
        } else {
            BlueprintSectionHit::None
        }
    }

    /// Converts a drag gesture on `hit` into the next plain value for its target parameter.
    #[must_use]
    pub fn drag_plain(
        &self,
        hit: BlueprintHit,
        r: Rect,
        start_pt: Point,
        cur_pt: Point,
        start_plain: f64,
    ) -> f64 {
        let dx = f64::from(cur_pt.x - start_pt.x);
        let dy = f64::from(start_pt.y - cur_pt.y);
        let is_horiz = matches!(
            self.geometry,
            DRAFT_SHAPE_NESTED_BOWLS
                | DRAFT_SHAPE_CYMBAL
                | DRAFT_SHAPE_CROTALE
                | DRAFT_SHAPE_MALLET_BAR
                | DRAFT_SHAPE_TRIANGLE
        );
        match hit {
            BlueprintHit::StrikeHeight => {
                if self.uses_cast_meridian() {
                    strike_xi_from_point(r, cur_pt, &self.bell_samples)
                } else if is_horiz {
                    let bed = inset_bed(r);
                    f64::from((cur_pt.x - bed.x) / bed.w.max(1.0)).clamp(0.02, 0.85)
                } else {
                    let bed = inset_bed(r);
                    (1.0 - f64::from((cur_pt.y - bed.y) / bed.h.max(1.0))).clamp(0.02, 0.85)
                }
            }
            BlueprintHit::StrikeAngle => {
                if self.uses_cast_meridian() {
                    let mer = self.cast_shell_meridian_state(&[]);
                    strike_angle_from_point(r, cur_pt, &mer)
                } else {
                    (start_plain + dx * 0.75).clamp(-75.0, 75.0)
                }
            }
            BlueprintHit::Axis(BlueprintAxis::Scale) => {
                let delta = if self.geometry == DRAFT_SHAPE_TUBE {
                    dy * 0.010
                } else {
                    dx * 0.010
                };
                (start_plain + delta).clamp(0.35, 2.5)
            }
            BlueprintHit::Axis(BlueprintAxis::WallRatio) => {
                let delta = (dx - dy * 0.4) * 0.012;
                (start_plain + delta).clamp(0.35, 2.5)
            }
            BlueprintHit::Axis(BlueprintAxis::Profile) => {
                let delta = if matches!(self.topology, BlueprintTopology::CoupledCluster) {
                    dy * 0.012
                } else {
                    dx * 0.012
                };
                (start_plain + delta).clamp(-1.0, 1.0)
            }
            BlueprintHit::Axis(BlueprintAxis::ArchBoss) => {
                let delta = match self.topology {
                    BlueprintTopology::ShallowPlate => -dx * 0.014,
                    BlueprintTopology::MindlinSlab | BlueprintTopology::BeamTube => dy * 0.014,
                    _ => (dx + dy * 0.5) * 0.012,
                };
                (start_plain + delta).clamp(-1.0, 1.0)
            }
            BlueprintHit::Axis(BlueprintAxis::Asymmetry) => {
                (start_plain + (dx + dy * 0.5) * 0.008).clamp(0.0, 1.0)
            }
        }
    }

    /// Renders the primary 2D elevation blueprint for the active topology inside an opaque drafting bed.
    #[must_use]
    pub fn draw_elevation(&self, r: Rect, pal: &DraftPalette) -> Vec<Draw> {
        self.draw_elevation_inner(r, pal, true)
    }

    /// Renders the primary 2D elevation blueprint transparently onto a shared cyanotype sheet (`draw_bed = false`).
    #[must_use]
    pub fn draw_elevation_on_sheet(&self, r: Rect, pal: &DraftPalette) -> Vec<Draw> {
        self.draw_elevation_inner(r, pal, false)
    }

    fn draw_elevation_inner(&self, r: Rect, pal: &DraftPalette, draw_bed: bool) -> Vec<Draw> {
        let bed = inset_bed(r);
        let handles = self.handles(r);

        match self.geometry {
            DRAFT_SHAPE_PRISM_BELL => self.draw_prism_bell_elevation(bed, pal, &handles, draw_bed),
            DRAFT_SHAPE_HEMISPHERE_BOWL | DRAFT_SHAPE_CYLINDER_BOWL => self
                .draw_singing_bowl_elevation(
                    bed,
                    pal,
                    &handles,
                    draw_bed,
                    self.geometry == DRAFT_SHAPE_CYLINDER_BOWL,
                ),
            DRAFT_SHAPE_NESTED_BOWLS => {
                self.draw_nested_bowls_elevation(bed, pal, &handles, draw_bed)
            }
            DRAFT_SHAPE_CYMBAL | DRAFT_SHAPE_CROTALE => self.draw_cymbal_crotale_elevation(
                bed,
                pal,
                &handles,
                draw_bed,
                self.geometry == DRAFT_SHAPE_CROTALE,
            ),
            DRAFT_SHAPE_RECT_PLATE => self.draw_rect_plate_elevation(bed, pal, &handles, draw_bed),
            DRAFT_SHAPE_MALLET_BAR => self.draw_mallet_bar_elevation(bed, pal, &handles, draw_bed),
            DRAFT_SHAPE_TRIANGLE => self.draw_triangle_elevation(bed, pal, &handles, draw_bed),
            DRAFT_SHAPE_JINGLE_CLUSTER => {
                self.draw_jingle_cluster_elevation(bed, pal, &handles, draw_bed)
            }
            _ => match self.topology {
                BlueprintTopology::CastShell => {
                    let lay = MeridianLayout::compute(r, &self.bell_samples);
                    let s0 = sample_at_xi(&self.bell_samples, 0.0);
                    let s1 = sample_at_xi(&self.bell_samples, 0.14);
                    let s2 = sample_at_xi(&self.bell_samples, 0.50);
                    let s3 = sample_at_xi(&self.bell_samples, 0.78);
                    let s4 = sample_at_xi(&self.bell_samples, 1.0);
                    let knots = [
                        KnotHandle {
                            xi: 0.0,
                            r_out: s0.r_out,
                            z: s0.z,
                            active: self.active_hit
                                == Some(BlueprintHit::Axis(BlueprintAxis::Scale)),
                        },
                        KnotHandle {
                            xi: 0.14,
                            r_out: s1.r_out,
                            z: s1.z,
                            active: self.active_hit
                                == Some(BlueprintHit::Axis(BlueprintAxis::Profile)),
                        },
                        KnotHandle {
                            xi: 0.50,
                            r_out: s2.r_out,
                            z: s2.z,
                            active: self.active_hit
                                == Some(BlueprintHit::Axis(BlueprintAxis::Profile)),
                        },
                        KnotHandle {
                            xi: 0.78,
                            r_out: s3.r_out,
                            z: s3.z,
                            active: self.active_hit
                                == Some(BlueprintHit::Axis(BlueprintAxis::ArchBoss)),
                        },
                        KnotHandle {
                            xi: 1.0,
                            r_out: s4.r_out,
                            z: s4.z,
                            active: self.active_hit
                                == Some(BlueprintHit::Axis(BlueprintAxis::ArchBoss)),
                        },
                    ];
                    let mer = self.cast_shell_meridian_state(&knots);
                    let mut ops = draw_meridian_with_palette(r, &mer, pal);
                    // Overlay wall-ratio & asymmetry handles cleanly so all 5 axes are visible & live.
                    let _ = lay;
                    for h in &handles {
                        if matches!(
                            h.hit,
                            BlueprintHit::Axis(BlueprintAxis::WallRatio | BlueprintAxis::Asymmetry)
                        ) {
                            draw_handle_marker(&mut ops, h.pos, h.active, pal, true);
                        }
                    }
                    ops
                }
                BlueprintTopology::BeamTube => {
                    self.draw_beam_tube_elevation(bed, pal, &handles, draw_bed)
                }
                BlueprintTopology::StemmedVessel => {
                    self.draw_stemmed_vessel_elevation(bed, pal, &handles, draw_bed)
                }
                BlueprintTopology::ShallowPlate => {
                    self.draw_shallow_plate_elevation(bed, pal, &handles, draw_bed)
                }
                BlueprintTopology::MindlinSlab => {
                    self.draw_mindlin_slab_elevation(bed, pal, &handles, draw_bed)
                }
                BlueprintTopology::CoupledCluster => {
                    self.draw_coupled_cluster_elevation(bed, pal, &handles, draw_bed)
                }
            },
        }
    }

    /// Renders the companion 2D cross-section / plan / caliper view (`CALIPER_ID`).
    #[must_use]
    pub fn draw_section(&self, r: Rect, pal: &DraftPalette) -> Vec<Draw> {
        self.draw_section_with_hover(r, pal, BlueprintSectionHit::None)
    }

    /// Renders the companion 2D cross-section / plan / caliper view with explicit hover highlight inside a bed card.
    #[must_use]
    pub fn draw_section_with_hover(
        &self,
        r: Rect,
        pal: &DraftPalette,
        hover: BlueprintSectionHit,
    ) -> Vec<Draw> {
        self.draw_section_inner(r, pal, hover, true)
    }

    /// Renders the companion 2D cross-section / plan / caliper view transparently onto a shared cyanotype sheet (`draw_bed = false`).
    #[must_use]
    pub fn draw_section_on_sheet(
        &self,
        r: Rect,
        pal: &DraftPalette,
        hover: BlueprintSectionHit,
    ) -> Vec<Draw> {
        self.draw_section_inner(r, pal, hover, false)
    }

    fn draw_section_inner(
        &self,
        r: Rect,
        pal: &DraftPalette,
        hover: BlueprintSectionHit,
        draw_bed: bool,
    ) -> Vec<Draw> {
        if self.uses_cast_meridian() {
            let cs = self.caliper_state(
                hover == BlueprintSectionHit::OuterScale,
                hover == BlueprintSectionHit::InnerWall,
            );
            return draw_caliper_with_palette(r, &cs, pal);
        }

        let m = section_metrics(r, self.shape);
        let (bed, cx, cy, outer_r, wall_px, inner_r) =
            (m.bed, m.cx, m.cy, m.outer_r, m.wall_px, m.inner_r);
        let mut ops = Vec::with_capacity(48);
        if draw_bed {
            draw_drafting_bed(&mut ops, bed, pal, false);
        }
        let mat_fill = srgb_color(self.material_rgb, 0.24);
        let out_c = if hover == BlueprintSectionHit::OuterScale {
            pal.brass()
        } else {
            pal.ink()
        };
        let in_c = if hover == BlueprintSectionHit::InnerWall {
            pal.brass()
        } else {
            pal.blueprint()
        };

        // Crosshair axes
        ops.push(Draw::stroke(
            segment(
                Point::new(cx - outer_r - 12.0, cy),
                Point::new(cx + outer_r + 12.0, cy),
            ),
            paint(pal.rule()),
            dashed(weight::HAIR, &[4.0, 3.0]),
        ));
        ops.push(Draw::stroke(
            segment(
                Point::new(cx, cy - outer_r - 12.0),
                Point::new(cx, cy + outer_r + 12.0),
            ),
            paint(pal.rule()),
            dashed(weight::HAIR, &[4.0, 3.0]),
        ));

        match self.geometry {
            DRAFT_SHAPE_PRISM_BELL => {
                // Rounded-rectangular hollow mouth plan view (even-odd hole!)
                let rw = outer_r * (1.02 + 0.14 * self.shape.profile as f32).clamp(0.75, 1.18);
                let rh = outer_r * (0.56 - 0.14 * self.shape.asymmetry as f32).clamp(0.32, 0.72);
                let tw = (wall_px * 0.75).clamp(3.0, rh * 0.45);
                let outer = rounded_rect_path(cx, cy, rw, rh, (rh * 0.28).max(4.0));
                let inner = rounded_rect_path(
                    cx,
                    cy,
                    (rw - tw).max(4.0),
                    (rh - tw).max(3.0),
                    ((rh - tw) * 0.25).max(2.0),
                );
                let mut wall_ring = Path::new();
                append_rounded_rect(&mut wall_ring, cx, cy, rw, rh, (rh * 0.28).max(4.0));
                append_rounded_rect(
                    &mut wall_ring,
                    cx,
                    cy,
                    (rw - tw).max(4.0),
                    (rh - tw).max(3.0),
                    ((rh - tw) * 0.25).max(2.0),
                );
                ops.push(Draw::fill_even_odd(wall_ring, paint(mat_fill)));
                ops.push(Draw::stroke(outer, paint(out_c), stroke(weight::LINE)));
                ops.push(Draw::stroke(inner, paint(in_c), stroke(weight::LINE)));
                // Side seam weld ticks
                for sx in [-1.0_f32, 1.0] {
                    ops.push(Draw::stroke(
                        segment(
                            Point::new(cx + sx * rw, cy - 4.0),
                            Point::new(cx + sx * (rw + 5.0), cy + 4.0),
                        ),
                        paint(pal.brass()),
                        stroke(weight::LINE),
                    ));
                }
            }
            DRAFT_SHAPE_HEMISPHERE_BOWL | DRAFT_SHAPE_CYLINDER_BOWL => {
                // Upright thick-walled singing bowl rim plan + cushion ring + optional water disc
                let rx = outer_r * (1.0 + 0.12 * self.shape.asymmetry as f32);
                let ry = outer_r * (1.0 - 0.12 * self.shape.asymmetry as f32);
                let tw = (wall_px * 1.15).clamp(4.0, outer_r * 0.36);
                let in_rx = (rx - tw).max(5.0);
                let in_ry = (ry - tw).max(5.0);
                let mut ring = Path::new();
                append_ellipse(&mut ring, cx, cy, rx, ry, 44);
                append_ellipse(&mut ring, cx, cy, in_rx, in_ry, 40);
                let outer = ellipse_path(cx, cy, rx, ry, 44);
                let inner = ellipse_path(cx, cy, in_rx, in_ry, 40);
                ops.push(Draw::fill_even_odd(ring, paint(mat_fill)));
                if self.water_fill > 0.02 {
                    let wf = (0.35 + 0.60 * self.water_fill as f32).clamp(0.30, 0.94);
                    let wdisc = ellipse_path(cx, cy, in_rx * wf, in_ry * wf, 36);
                    ops.push(Draw::fill(wdisc.clone(), paint(pal.blueprint_alpha(0.28))));
                    ops.push(Draw::stroke(
                        wdisc,
                        paint(pal.blueprint()),
                        dashed(weight::HAIR, &[4.0, 2.0]),
                    ));
                }
                let cush = ellipse_path(cx, cy, outer_r * 0.58, outer_r * 0.58, 32);
                ops.push(Draw::stroke(
                    cush,
                    paint(pal.ink_dim()),
                    dashed(weight::HAIR, &[3.0, 3.0]),
                ));
                ops.push(Draw::stroke(outer, paint(out_c), stroke(weight::LINE)));
                ops.push(Draw::stroke(inner, paint(in_c), stroke(weight::LINE)));
            }
            DRAFT_SHAPE_NESTED_BOWLS => {
                // Concentric 7-ring nested glass bowls plan view + central spindle circle
                for i in 0..7 {
                    let frac = 1.0 - (i as f32 / 6.0) * 0.66;
                    let rr = outer_r * frac;
                    let p = ellipse_path(cx, cy, rr, rr, 36);
                    if i == 0 {
                        ops.push(Draw::fill(p.clone(), paint(mat_fill)));
                        ops.push(Draw::stroke(p, paint(out_c), stroke(weight::LINE)));
                    } else if i == 6 {
                        ops.push(Draw::stroke(p, paint(in_c), stroke(weight::LINE)));
                    } else {
                        ops.push(Draw::stroke(
                            p,
                            paint(pal.blueprint()),
                            stroke(weight::HAIR),
                        ));
                    }
                }
                let mut sp = Path::new();
                sp.circle(Point::new(cx, cy), (outer_r * 0.12).max(3.5));
                ops.push(Draw::fill(sp.clone(), paint(pal.brass_alpha(0.45))));
                ops.push(Draw::stroke(sp, paint(pal.brass()), stroke(weight::LINE)));
            }
            DRAFT_SHAPE_CYMBAL | DRAFT_SHAPE_CROTALE => {
                // Horizontal concentric lathe-ring disc plan view + central dome + felt/wingnut
                let is_crotale = self.geometry == DRAFT_SHAPE_CROTALE;
                let rx = outer_r * (1.0 + 0.08 * self.shape.asymmetry as f32);
                let ry = outer_r * (1.0 - 0.08 * self.shape.asymmetry as f32);
                let disc = ellipse_path(cx, cy, rx, ry, 48);
                ops.push(Draw::fill(disc.clone(), paint(mat_fill)));
                for frac in [0.80_f32, 0.62] {
                    let lr = ellipse_path(cx, cy, rx * frac, ry * frac, 36);
                    ops.push(Draw::stroke(
                        lr,
                        paint(pal.rule()),
                        dashed(weight::HAIR, &[3.0, 3.0]),
                    ));
                }
                let cup_f = if is_crotale { 0.42 } else { 0.26 };
                let cup = ellipse_path(cx, cy, rx * cup_f, ry * cup_f, 32);
                ops.push(Draw::stroke(cup, paint(in_c), stroke(weight::LINE)));
                ops.push(Draw::stroke(disc, paint(out_c), stroke(weight::LINE)));
                // Felt washer + wingnut cross
                let mut fw = Path::new();
                fw.circle(Point::new(cx, cy), (outer_r * 0.11).max(3.0));
                ops.push(Draw::stroke(fw, paint(pal.brass()), stroke(weight::LINE)));
                ops.push(Draw::stroke(
                    segment(Point::new(cx - 7.0, cy), Point::new(cx + 7.0, cy)),
                    paint(pal.brass()),
                    stroke(weight::BOLD),
                ));
            }
            DRAFT_SHAPE_RECT_PLATE => {
                // Bevelled rectangular plate thickness cross-section
                let hw = outer_r * (0.95 + 0.14 * self.shape.profile as f32).clamp(0.72, 1.12);
                let ht = (wall_px * 0.95).clamp(4.0, outer_r * 0.36);
                let plate = rounded_rect_path(cx, cy, hw, ht, 3.0);
                ops.push(Draw::fill(plate.clone(), paint(mat_fill)));
                ops.push(Draw::stroke(plate, paint(out_c), stroke(weight::LINE)));
                ops.push(Draw::stroke(
                    segment(
                        Point::new(cx - hw * 0.52, cy - ht - 6.0),
                        Point::new(cx - hw * 0.52, cy + ht + 6.0),
                    ),
                    paint(in_c),
                    dashed(weight::HAIR, &[3.0, 2.0]),
                ));
                ops.push(Draw::stroke(
                    segment(
                        Point::new(cx + hw * 0.52, cy - ht - 6.0),
                        Point::new(cx + hw * 0.52, cy + ht + 6.0),
                    ),
                    paint(in_c),
                    dashed(weight::HAIR, &[3.0, 2.0]),
                ));
            }
            DRAFT_SHAPE_MALLET_BAR => {
                // Rectangular mallet bar cross-section + dashed parabolic underside arch depth line
                let bw = outer_r * (0.96 - 0.12 * self.shape.asymmetry as f32).clamp(0.68, 1.08);
                let bt = (wall_px * 1.15).clamp(5.0, outer_r * 0.44);
                let bar = rounded_rect_path(cx, cy, bw, bt, 3.5);
                ops.push(Draw::fill(bar.clone(), paint(mat_fill)));
                ops.push(Draw::stroke(bar, paint(out_c), stroke(weight::LINE)));
                let u_arch = (0.5 * (self.shape.arch_boss as f32 + 1.0)).clamp(0.0, 1.0);
                if u_arch > 0.05 {
                    let arch_y = cy + bt - u_arch * bt * 1.05;
                    ops.push(Draw::stroke(
                        segment(
                            Point::new(cx - bw + 3.0, arch_y),
                            Point::new(cx + bw - 3.0, arch_y),
                        ),
                        paint(in_c),
                        dashed(weight::LINE, &[4.0, 2.0]),
                    ));
                }
            }
            DRAFT_SHAPE_TRIANGLE => {
                // Solid round steel rod section + open-corner acoustic gap callout
                let r_rod = (wall_px * 0.90).clamp(5.0, outer_r * 0.42);
                let mut rod = Path::new();
                rod.circle(Point::new(cx, cy), r_rod);
                ops.push(Draw::fill(rod.clone(), paint(mat_fill)));
                ops.push(Draw::stroke(rod, paint(out_c), stroke(weight::BOLD)));
                let ring = ellipse_path(cx, cy, outer_r * 0.85, outer_r * 0.85, 32);
                ops.push(Draw::stroke(
                    ring,
                    paint(in_c),
                    dashed(weight::HAIR, &[5.0, 4.0]),
                ));
            }
            DRAFT_SHAPE_JINGLE_CLUSTER => {
                // 5-fold radial jingle bell plan ring around central leather cuff
                let mut cuff = Path::new();
                cuff.circle(Point::new(cx, cy), (outer_r * 0.42).max(5.0));
                ops.push(Draw::fill(cuff.clone(), paint(pal.brass_alpha(0.24))));
                ops.push(Draw::stroke(cuff, paint(in_c), stroke(weight::LINE)));
                let jr = (outer_r * 0.24 * (0.82 + 0.18 * self.shape.wall_ratio as f32))
                    .clamp(4.0, outer_r * 0.32);
                let ring_r = outer_r * 0.72;
                for i in 0..5 {
                    let a = (i as f32 / 5.0) * std::f32::consts::TAU
                        + self.shape.asymmetry as f32 * 0.25;
                    let bx = cx + ring_r * a.cos();
                    let by = cy + ring_r * a.sin();
                    let mut jb = Path::new();
                    jb.circle(Point::new(bx, by), jr);
                    ops.push(Draw::fill(jb.clone(), paint(mat_fill)));
                    ops.push(Draw::stroke(jb, paint(out_c), stroke(weight::LINE)));
                }
            }
            _ => match self.topology {
                BlueprintTopology::CastShell => unreachable!(),
                BlueprintTopology::BeamTube => {
                    // Annular bore/wall cross-section + twist indicator
                    let rx = outer_r * (1.0 + 0.14 * self.shape.asymmetry as f32);
                    let ry = outer_r * (1.0 - 0.10 * self.shape.asymmetry as f32);
                    let bore_scale = (0.68 - 0.38 * self.shape.profile as f32).clamp(0.18, 0.86);
                    let brx = (rx - wall_px).max(3.0) * bore_scale;
                    let bry = (ry - wall_px).max(3.0) * bore_scale;

                    let mut annulus = Path::new();
                    append_ellipse(&mut annulus, cx, cy, rx, ry, 40);
                    append_ellipse(&mut annulus, cx, cy, brx, bry, 32);
                    let outer = ellipse_path(cx, cy, rx, ry, 40);
                    let inner = ellipse_path(cx, cy, brx, bry, 32);
                    ops.push(Draw::fill_even_odd(annulus, paint(mat_fill)));
                    ops.push(Draw::stroke(outer, paint(out_c), stroke(weight::LINE)));
                    ops.push(Draw::stroke(inner, paint(in_c), stroke(weight::LINE)));

                    // Twist reference diameter
                    let tw = self.shape.asymmetry as f32 * 0.85;
                    let (st, ct) = tw.sin_cos();
                    ops.push(Draw::stroke(
                        segment(
                            Point::new(cx - rx * ct, cy - rx * st),
                            Point::new(cx + rx * ct, cy + rx * st),
                        ),
                        paint(pal.brass()),
                        dashed(weight::HAIR, &[3.0, 3.0]),
                    ));
                }
                BlueprintTopology::StemmedVessel => {
                    // Top-down crystal rim caliper with ovality + live water surface disc
                    let rx = outer_r * (1.0 + 0.16 * self.shape.asymmetry as f32);
                    let ry = outer_r * (1.0 - 0.16 * self.shape.asymmetry as f32);
                    let in_rx = (rx - wall_px * 0.7).max(4.0);
                    let in_ry = (ry - wall_px * 0.7).max(4.0);
                    let mut rim_wall = Path::new();
                    append_ellipse(&mut rim_wall, cx, cy, rx, ry, 44);
                    append_ellipse(&mut rim_wall, cx, cy, in_rx, in_ry, 44);
                    let outer = ellipse_path(cx, cy, rx, ry, 44);
                    let inner = ellipse_path(cx, cy, in_rx, in_ry, 44);
                    ops.push(Draw::fill_even_odd(rim_wall, paint(mat_fill)));
                    if self.water_fill > 0.02 {
                        let wf = (0.30 + 0.65 * self.water_fill as f32).clamp(0.25, 0.94);
                        let wdisc =
                            ellipse_path(cx, cy, (rx - wall_px) * wf, (ry - wall_px) * wf, 36);
                        ops.push(Draw::fill(wdisc.clone(), paint(pal.blueprint_alpha(0.28))));
                        ops.push(Draw::stroke(
                            wdisc,
                            paint(pal.blueprint()),
                            dashed(weight::HAIR, &[4.0, 2.0]),
                        ));
                    }
                    // Stem center circle
                    let stem_r = (outer_r * (0.14 + 0.08 * self.shape.arch_boss as f32))
                        .clamp(3.0, outer_r * 0.30);
                    let mut sp = Path::new();
                    sp.circle(Point::new(cx, cy), stem_r);
                    ops.push(Draw::stroke(sp, paint(pal.ink_dim()), stroke(weight::HAIR)));
                    ops.push(Draw::stroke(outer, paint(out_c), stroke(weight::LINE)));
                    ops.push(Draw::stroke(inner, paint(in_c), stroke(weight::HAIR)));
                }
                BlueprintTopology::ShallowPlate => {
                    // Twin suspension cord holes (shifted by asymmetry; punched cleanly via EvenOdd)
                    let cord_dx = outer_r * (0.28 + 0.14 * self.shape.asymmetry as f32);
                    let cord_y = cy - outer_r * 0.78;
                    let mut disc_fill = Path::new();
                    disc_fill.circle(Point::new(cx, cy), outer_r);
                    for sgn in [-1.0_f32, 1.0] {
                        disc_fill.circle(Point::new(cx + sgn * cord_dx, cord_y), 3.0);
                    }
                    let mut disc = Path::new();
                    disc.circle(Point::new(cx, cy), outer_r);
                    ops.push(Draw::fill_even_odd(disc_fill, paint(mat_fill)));
                    ops.push(Draw::stroke(disc, paint(out_c), stroke(weight::BOLD)));

                    // Radial taper ring
                    let taper_r =
                        outer_r * (0.72 + 0.12 * self.shape.profile as f32).clamp(0.45, 0.90);
                    let mut tr = Path::new();
                    tr.circle(Point::new(cx, cy), taper_r);
                    ops.push(Draw::stroke(tr, paint(in_c), stroke(weight::HAIR)));

                    // Boss dome circle (grows with arch_boss)
                    let boss_r = outer_r
                        * (0.16 + 0.22 * ((self.shape.arch_boss as f32 + 1.0) * 0.5))
                            .clamp(0.10, 0.42);
                    let mut br = Path::new();
                    br.circle(Point::new(cx, cy), boss_r);
                    ops.push(Draw::fill(br.clone(), paint(pal.brass_alpha(0.22))));
                    ops.push(Draw::stroke(br, paint(pal.brass()), stroke(weight::LINE)));

                    // Nodal ring
                    if self.show_nodes {
                        let mut nr = Path::new();
                        nr.circle(Point::new(cx, cy), outer_r * 0.62);
                        ops.push(Draw::stroke(
                            nr,
                            paint(pal.blueprint()),
                            dashed(weight::HAIR, &[5.0, 3.0]),
                        ));
                    }

                    for sgn in [-1.0_f32, 1.0] {
                        let mut h = Path::new();
                        h.circle(Point::new(cx + sgn * cord_dx, cord_y), 3.0);
                        ops.push(Draw::stroke(h, paint(pal.ink()), stroke(weight::HAIR)));
                    }
                }
                BlueprintTopology::MindlinSlab => {
                    // Bevelled thickness cross-section caliper of the Bianqing L-slab
                    let half_len = outer_r * 0.96;
                    let half_t = (wall_px * 0.85).clamp(5.0, bed.h * 0.24);
                    let taper = (self.shape.asymmetry as f32 * 0.35).clamp(0.0, 0.45);
                    let bevel = (half_t * (0.28 + 0.14 * self.shape.profile as f32))
                        .clamp(2.0, half_t * 0.65);

                    let pts = [
                        Point::new(cx - half_len, cy - half_t * (1.0 - taper) + bevel),
                        Point::new(cx - half_len + bevel, cy - half_t * (1.0 - taper)),
                        Point::new(cx + half_len - bevel, cy - half_t),
                        Point::new(cx + half_len, cy - half_t + bevel),
                        Point::new(cx + half_len, cy + half_t - bevel),
                        Point::new(cx + half_len - bevel, cy + half_t),
                        Point::new(cx - half_len + bevel, cy + half_t * (1.0 - taper)),
                        Point::new(cx - half_len, cy + half_t * (1.0 - taper) - bevel),
                    ];
                    let poly = polygon_path(&pts);
                    ops.push(Draw::fill(poly.clone(), paint(mat_fill)));
                    ops.push(Draw::stroke(poly, paint(out_c), stroke(weight::LINE)));

                    // Dimension witness arrows for thickness
                    let dim_x = cx + half_len * 0.55;
                    ops.push(Draw::stroke(
                        segment(
                            Point::new(dim_x, cy - half_t),
                            Point::new(dim_x, cy + half_t),
                        ),
                        paint(in_c),
                        stroke(weight::LINE),
                    ));
                }
                BlueprintTopology::CoupledCluster => {
                    // Top-down crystal cluster plan view: polygonal mineral matrix + radial prism footprints
                    let base_r = outer_r * 0.98;
                    let sides = 7usize;
                    let base_pts: Vec<Point> = (0..sides)
                        .map(|i| {
                            let a = i as f32 * (TAU as f32) / sides as f32 + 0.2;
                            let wob = 1.0
                                + 0.10
                                    * ((i as f32 * 2.3 + self.shape.asymmetry as f32 * 4.0).sin());
                            Point::new(
                                cx + base_r * wob * a.cos(),
                                cy + base_r * wob * a.sin() * 0.88,
                            )
                        })
                        .collect();
                    let bp = polygon_path(&base_pts);
                    ops.push(Draw::fill(bp.clone(), paint(mat_fill)));
                    ops.push(Draw::stroke(bp, paint(out_c), stroke(weight::LINE)));

                    let n = self.prisms.len().clamp(1, 12);
                    for (i, pr) in self.prisms.iter().take(n).enumerate() {
                        let ang = (i as f32 / n as f32) * (TAU as f32) + pr.tilt_rad as f32 * 0.6;
                        let dist = base_r * (0.20 + 0.44 * (pr.pan.abs() as f32).clamp(0.15, 1.0));
                        let px = cx + dist * ang.cos();
                        let py = cy + dist * ang.sin() * 0.88;
                        let hr = (outer_r
                            * (0.14 + 0.16 * pr.radius_norm as f32)
                            * (0.7 + 0.3 * self.shape.wall_ratio as f32))
                            .clamp(3.5, 14.0);
                        let hex: Vec<Point> = (0..6)
                            .map(|k| {
                                let ha = ang + k as f32 * (PI as f32 / 3.0);
                                Point::new(px + hr * ha.cos(), py + hr * ha.sin())
                            })
                            .collect();
                        let hp = polygon_path(&hex);
                        ops.push(Draw::fill(hp.clone(), paint(pal.blueprint_alpha(0.26))));
                        ops.push(Draw::stroke(hp, paint(in_c), stroke(weight::HAIR)));
                    }
                }
            },
        }

        // Caliper outer/inner dimension handle dots
        draw_handle_marker(
            &mut ops,
            Point::new(cx + outer_r, cy),
            hover == BlueprintSectionHit::OuterScale,
            pal,
            false,
        );
        draw_handle_marker(
            &mut ops,
            Point::new(cx + inner_r, cy),
            hover == BlueprintSectionHit::InnerWall,
            pal,
            true,
        );
        ops
    }

    fn caliper_state(&self, hover_lip: bool, hover_wall: bool) -> CaliperState {
        CaliperState {
            lip_radius_m: self.bell_lip_radius_m,
            wall_mm: self.bell_wall_mm,
            mass_kg: self.mass_kg,
            eps: self.bell_eps,
            rim_flex: self.rim_flex,
            lip_norm: self.shape.scale_norm(),
            wall_norm: self.shape.wall_norm(),
            hover_lip,
            hover_wall,
            material_rgb: self.material_rgb,
        }
    }

    fn cast_shell_meridian_state<'a>(&'a self, knots: &'a [KnotHandle]) -> MeridianState<'a> {
        let coating = if self.water_fill > 0.01 {
            MeridianCoating::WaterFill {
                fill_frac: self.water_fill.clamp(0.08, 0.88),
            }
        } else if self.coating_mm > 0.1 {
            MeridianCoating::Layer {
                thickness_mm: self.coating_mm,
            }
        } else {
            MeridianCoating::None
        };
        MeridianState {
            samples: &self.bell_samples,
            knots,
            nodes: &self.nodes,
            show_nodes: self.show_nodes,
            coating,
            strike_xi: self.strike_height,
            strike_angle_deg: self.strike_angle_deg,
            is_clapper: self.is_clapper,
            pulse: self.pulse,
            rim_flex: self.rim_flex,
            material_rgb: self.material_rgb,
        }
    }

    // ─── Topology 2: BeamTube elevation ──────────────────────────────────────
    fn draw_beam_tube_elevation(
        &self,
        bed: Rect,
        pal: &DraftPalette,
        handles: &[BlueprintHandle],
        draw_bed: bool,
    ) -> Vec<Draw> {
        let g = tube_geom(bed, self.shape);
        let mut ops = Vec::with_capacity(64);
        if draw_bed {
            draw_drafting_bed(&mut ops, bed, pal, true);
        }

        // Centerline
        ops.push(Draw::stroke(
            segment(
                Point::new(g.cx, g.top_y - 14.0),
                Point::new(g.cx, g.bot_y + 12.0),
            ),
            paint(pal.rule()),
            dashed(weight::HAIR, &[5.0, 3.0]),
        ));

        // Outer tapered tube silhouette
        let outer_pts = [
            Point::new(g.cx - g.r_top, g.top_y),
            Point::new(g.cx + g.r_top, g.top_y),
            Point::new(g.cx + g.r_bot, g.bot_y),
            Point::new(g.cx - g.r_bot, g.bot_y),
        ];
        let outer = polygon_path(&outer_pts);
        ops.push(Draw::fill(
            outer.clone(),
            paint(srgb_color(self.material_rgb, 0.25)),
        ));
        ops.push(Draw::stroke(outer, paint(pal.ink()), stroke(weight::BOLD)));

        // Cutaway interior bore walls (dashed)
        ops.push(Draw::stroke(
            segment(
                Point::new(g.cx - g.r_in_top, g.top_y + 6.0),
                Point::new(g.cx - g.r_in_bot, g.bot_y),
            ),
            paint(pal.blueprint()),
            dashed(weight::LINE, &[4.0, 3.0]),
        ));
        ops.push(Draw::stroke(
            segment(
                Point::new(g.cx + g.r_in_top, g.top_y + 6.0),
                Point::new(g.cx + g.r_in_bot, g.bot_y),
            ),
            paint(pal.blueprint()),
            dashed(weight::LINE, &[4.0, 3.0]),
        ));

        // Top bevelled striker cap plug + twin side suspension bores + inverted-V hanger wires & rack bar
        let cap_h = (g.plug_h * 0.65).clamp(8.0, g.height * 0.18);
        let cap_pad = (2.5 + self.shape.arch_boss.max(0.0) as f32 * 3.0).min(7.0);
        let cap = polygon_path(&[
            Point::new(g.cx - g.r_top - cap_pad, g.top_y - 2.0),
            Point::new(g.cx + g.r_top + cap_pad, g.top_y - 2.0),
            Point::new(g.cx + g.r_top, g.top_y + cap_h),
            Point::new(g.cx - g.r_top, g.top_y + cap_h),
        ]);
        ops.push(Draw::fill(cap.clone(), paint(pal.brass_alpha(0.32))));
        ops.push(Draw::stroke(cap, paint(pal.brass()), stroke(weight::LINE)));
        // Twin transverse suspension bore mark at 0.04 L from top + hanger wires & rack crossbar
        let y_bore = g.top_y + g.height * 0.06;
        let mut bore = Path::new();
        bore.circle(Point::new(g.cx, y_bore), 2.5);
        ops.push(Draw::stroke(bore, paint(pal.ink()), stroke(weight::LINE)));
        let rack_y = (g.top_y - 12.0).max(bed.y + 4.0);
        ops.push(Draw::stroke(
            segment(
                Point::new(g.cx - g.r_top * 0.5, y_bore),
                Point::new(g.cx - 5.0, rack_y),
            ),
            paint(pal.ink_dim()),
            stroke(weight::HAIR),
        ));
        ops.push(Draw::stroke(
            segment(
                Point::new(g.cx + g.r_top * 0.5, y_bore),
                Point::new(g.cx + 5.0, rack_y),
            ),
            paint(pal.ink_dim()),
            stroke(weight::HAIR),
        ));
        ops.push(Draw::stroke(
            segment(
                Point::new(g.cx - g.r_out * 1.9, rack_y),
                Point::new(g.cx + g.r_out * 1.9, rack_y),
            ),
            paint(pal.ink()),
            stroke(weight::BOLD),
        ));

        // Twist diagonal helix indicator (asymmetry)
        if self.shape.asymmetry > 0.02 {
            let off = g.twist_px;
            ops.push(Draw::stroke(
                segment(
                    Point::new(g.cx - g.r_out * 0.7, g.top_y + g.height * 0.35),
                    Point::new(g.cx + g.r_out * 0.7, g.top_y + g.height * 0.65 - off),
                ),
                paint(pal.brass()),
                dashed(weight::HAIR, &[3.0, 3.0]),
            ));
        }

        // Exact Euler-Bernoulli free-free bending nodal lines at 0.224 L and 0.776 L!
        if self.show_nodes {
            for frac in [0.224_f32, 0.776_f32] {
                let ny = g.bot_y - frac * g.height;
                let suppressed = (f64::from(frac) - self.strike_height).abs() < 0.05;
                let col = if suppressed {
                    pal.alert()
                } else {
                    pal.blueprint()
                };
                ops.push(Draw::stroke(
                    segment(
                        Point::new(g.cx - g.r_out - 14.0, ny),
                        Point::new(g.cx + g.r_out + 14.0, ny),
                    ),
                    paint(col),
                    dashed(weight::HAIR, &[4.0, 2.0]),
                ));
            }
        }

        draw_strike_and_handles(&mut ops, handles, self.is_bow, self.pulse, pal);
        ops
    }

    // ─── Topology 3: StemmedVessel elevation ─────────────────────────────────
    fn draw_stemmed_vessel_elevation(
        &self,
        bed: Rect,
        pal: &DraftPalette,
        handles: &[BlueprintHandle],
        draw_bed: bool,
    ) -> Vec<Draw> {
        let g = vessel_geom(bed, self.shape);
        let mut ops = Vec::with_capacity(72);
        if draw_bed {
            draw_drafting_bed(&mut ops, bed, pal, true);
        }

        // Centerline
        ops.push(Draw::stroke(
            segment(
                Point::new(g.cx, g.rim_y - 12.0),
                Point::new(g.cx, g.foot_y + 8.0),
            ),
            paint(pal.rule()),
            dashed(weight::HAIR, &[5.0, 3.0]),
        ));

        // Goblet outer bowl silhouette (left + right symmetric profile)
        let steps = 20usize;
        let mut bowl = Path::new();
        for i in 0..=steps {
            let u = 1.0 - i as f32 / steps as f32;
            let pt = Point::new(g.cx - g.bowl_r(u), g.bowl_bot_y - u * g.bowl_h);
            if i == 0 {
                bowl.move_to(pt);
            } else {
                bowl.line_to(pt);
            }
        }
        for i in 0..=steps {
            let u = i as f32 / steps as f32;
            bowl.line_to(Point::new(g.cx + g.bowl_r(u), g.bowl_bot_y - u * g.bowl_h));
        }
        bowl.close();
        ops.push(Draw::fill(
            bowl.clone(),
            paint(srgb_color(self.material_rgb, 0.22)),
        ));
        ops.push(Draw::stroke(bowl, paint(pal.ink()), stroke(weight::BOLD)));

        // Inner wall contour
        let mut inner = Path::new();
        for i in 0..=steps {
            let u = 1.0 - i as f32 / steps as f32;
            let r = (g.bowl_r(u) - g.wall_px).max(2.0);
            let pt = Point::new(g.cx - r, g.bowl_bot_y - u * g.bowl_h);
            if i == 0 {
                inner.move_to(pt);
            } else {
                inner.line_to(pt);
            }
        }
        for i in 0..=steps {
            let u = i as f32 / steps as f32;
            let r = (g.bowl_r(u) - g.wall_px).max(2.0);
            inner.line_to(Point::new(g.cx + r, g.bowl_bot_y - u * g.bowl_h));
        }
        ops.push(Draw::stroke(
            inner,
            paint(pal.ink_dim()),
            stroke(weight::HAIR),
        ));

        // Live water-fill volume & meniscus wave inside bowl!
        if self.water_fill > 0.01 {
            let wf = self.water_fill.clamp(0.05, 0.92) as f32;
            let wy = g.bowl_bot_y - wf * g.bowl_h;
            let mut wpath = Path::new();
            let mut first = true;
            for i in (0..=12).rev() {
                let u = wf * (i as f32 / 12.0);
                let r = (g.bowl_r(u) - g.wall_px).max(2.0);
                let pt = Point::new(g.cx - r, g.bowl_bot_y - u * g.bowl_h);
                if first {
                    wpath.move_to(pt);
                    first = false;
                } else {
                    wpath.line_to(pt);
                }
            }
            for i in 0..=12 {
                let u = wf * (i as f32 / 12.0);
                let r = (g.bowl_r(u) - g.wall_px).max(2.0);
                wpath.line_to(Point::new(g.cx + r, g.bowl_bot_y - u * g.bowl_h));
            }
            wpath.close();
            ops.push(Draw::fill(wpath, paint(pal.blueprint_alpha(0.30))));
            let wr = (g.bowl_r(wf) - g.wall_px).max(3.0);
            ops.push(Draw::stroke(
                segment(Point::new(g.cx - wr, wy), Point::new(g.cx + wr, wy)),
                paint(pal.blueprint()),
                stroke(weight::LINE),
            ));
        }

        // Stem + clamp collar + flared foot
        let stem = polygon_path(&[
            Point::new(g.cx - g.stem_r, g.bowl_bot_y),
            Point::new(g.cx + g.stem_r, g.bowl_bot_y),
            Point::new(g.cx + g.stem_r, g.foot_y - 6.0),
            Point::new(g.cx - g.stem_r, g.foot_y - 6.0),
        ]);
        ops.push(Draw::fill(
            stem.clone(),
            paint(srgb_color(self.material_rgb, 0.25)),
        ));
        ops.push(Draw::stroke(stem, paint(pal.ink()), stroke(weight::LINE)));

        let foot = polygon_path(&[
            Point::new(g.cx - g.foot_r, g.foot_y),
            Point::new(g.cx - g.stem_r * 1.4, g.foot_y - 7.0),
            Point::new(g.cx + g.stem_r * 1.4, g.foot_y - 7.0),
            Point::new(g.cx + g.foot_r, g.foot_y),
        ]);
        ops.push(Draw::fill(
            foot.clone(),
            paint(srgb_color(self.material_rgb, 0.28)),
        ));
        ops.push(Draw::stroke(foot, paint(pal.ink()), stroke(weight::BOLD)));

        // Circular rim bow orbit indicator (glass harmonica / wet-finger rim ellipse!)
        let orbit_ry = (7.0 + g.oval_px).clamp(5.0, 18.0);
        let orbit = ellipse_path(g.cx, g.rim_y, g.rim_r, orbit_ry, 40);
        ops.push(Draw::stroke(
            orbit,
            paint(if self.is_bow {
                pal.brass()
            } else {
                pal.blueprint()
            }),
            dashed(weight::LINE, &[5.0, 3.0]),
        ));

        draw_strike_and_handles(&mut ops, handles, self.is_bow, self.pulse, pal);
        ops
    }

    // ─── Topology 4: ShallowPlate (Gong) side camber/boss cross-section ──────
    fn draw_shallow_plate_elevation(
        &self,
        bed: Rect,
        pal: &DraftPalette,
        handles: &[BlueprintHandle],
        draw_bed: bool,
    ) -> Vec<Draw> {
        let g = plate_geom(bed, self.shape);
        let mut ops = Vec::with_capacity(64);
        if draw_bed {
            draw_drafting_bed(&mut ops, bed, pal, true);
        }

        // Horizontal symmetry axis
        ops.push(Draw::stroke(
            segment(
                Point::new(bed.x + 12.0, g.cy),
                Point::new(bed.x + bed.w - 12.0, g.cy),
            ),
            paint(pal.rule()),
            dashed(weight::HAIR, &[5.0, 3.0]),
        ));

        // Side cross-section profile showing flat Chau vs domed Opera camber + rolled back flange
        let steps = 28usize;
        let mut front = Vec::with_capacity(steps + 1);
        let mut back = Vec::with_capacity(steps + 1);
        for i in 0..=steps {
            let s = -1.0 + 2.0 * (i as f32 / steps as f32);
            let y = g.cy + s * g.disc_r;
            let r_norm = s.abs();
            let z = g.z_at(r_norm);
            let local_w =
                (g.wall_px * (1.0 - 0.30 * self.shape.profile as f32 * r_norm)).clamp(2.5, 18.0);
            front.push(Point::new(g.cx - z, y));
            back.push(Point::new(g.cx - z + local_w, y));
        }

        let mut poly = Path::new();
        // Top back flange
        poly.move_to(Point::new(g.cx + g.rim_depth, g.cy - g.disc_r));
        for pt in &front {
            poly.line_to(*pt);
        }
        // Bottom back flange
        poly.line_to(Point::new(g.cx + g.rim_depth, g.cy + g.disc_r));
        poly.line_to(Point::new(
            g.cx + g.rim_depth,
            g.cy + g.disc_r - g.wall_px * 0.8,
        ));
        for pt in back.iter().rev() {
            poly.line_to(*pt);
        }
        poly.line_to(Point::new(
            g.cx + g.rim_depth,
            g.cy - g.disc_r + g.wall_px * 0.8,
        ));
        poly.close();
        ops.push(Draw::fill(
            poly.clone(),
            paint(srgb_color(self.material_rgb, 0.28)),
        ));
        ops.push(Draw::stroke(poly, paint(pal.ink()), stroke(weight::BOLD)));

        // Suspension cords at top rim (shifted by asymmetry)
        ops.push(Draw::stroke(
            segment(
                Point::new(g.cx + 12.0, g.cy - g.cord_y),
                Point::new(g.cx + 12.0, bed.y + 8.0),
            ),
            paint(pal.brass()),
            stroke(weight::LINE),
        ));

        // Nodal ticks along gong radius
        if self.show_nodes {
            for frac in [0.42_f32, 0.72_f32] {
                for sgn in [-1.0_f32, 1.0] {
                    let ny = g.cy + sgn * frac * g.disc_r;
                    ops.push(Draw::stroke(
                        segment(
                            Point::new(g.cx - g.boss_px - 10.0, ny),
                            Point::new(g.cx + g.rim_depth + 8.0, ny),
                        ),
                        paint(pal.blueprint()),
                        dashed(weight::HAIR, &[3.0, 3.0]),
                    ));
                }
            }
        }

        draw_strike_and_handles(&mut ops, handles, self.is_bow, self.pulse, pal);
        ops
    }

    // ─── Topology 5: MindlinSlab (Bianqing pentagonal L-slab) elevation ──────
    fn draw_mindlin_slab_elevation(
        &self,
        bed: Rect,
        pal: &DraftPalette,
        handles: &[BlueprintHandle],
        draw_bed: bool,
    ) -> Vec<Draw> {
        let g = slab_geom(bed, self.shape);
        let mut ops = Vec::with_capacity(64);
        if draw_bed {
            draw_drafting_bed(&mut ops, bed, pal, true);
        }

        // Suspension cord from top to apex nodal hole
        ops.push(Draw::stroke(
            segment(Point::new(g.hole.x, bed.y + 6.0), g.hole),
            paint(pal.brass()),
            stroke(weight::LINE),
        ));

        // Obtuse pentagonal Bianqing L-slab outline with bottom arch!
        let mut slab = Path::new();
        slab.move_to(g.apex);
        slab.line_to(g.long_tip);
        slab.line_to(g.long_bot);
        // Smooth concave bottom arch between long_bot -> arch_mid -> short_bot
        let arch_steps = 12usize;
        for i in 1..=arch_steps {
            let t = i as f32 / arch_steps as f32;
            let u = 1.0 - t;
            let px = u * u * g.long_bot.x + 2.0 * u * t * g.arch_mid.x + t * t * g.short_bot.x;
            let py = u * u * g.long_bot.y + 2.0 * u * t * g.arch_mid.y + t * t * g.short_bot.y;
            slab.line_to(Point::new(px, py));
        }
        slab.line_to(g.short_tip);
        slab.close();
        let mut slab_with_hole = slab.clone();
        slab_with_hole.circle(g.hole, 4.5);
        ops.push(Draw::fill_even_odd(
            slab_with_hole,
            paint(srgb_color(self.material_rgb, 0.28)),
        ));
        ops.push(Draw::stroke(slab, paint(pal.ink()), stroke(weight::BOLD)));

        // Apex nodal suspension hole (transparent through to shared drafting sheet)
        let mut hole = Path::new();
        hole.circle(g.hole, 4.5);
        ops.push(Draw::stroke(hole, paint(pal.ink()), stroke(weight::LINE)));

        // Vertex angle arc indicator at apex (108°..165°)
        let mut arc = Path::new();
        let a_r = 20.0_f32;
        let a1 = (g.long_tip.y - g.apex.y).atan2(g.long_tip.x - g.apex.x);
        let a2 = (g.short_tip.y - g.apex.y).atan2(g.short_tip.x - g.apex.x);
        for i in 0..=16 {
            let a = a1 + (a2 - a1) * (i as f32 / 16.0);
            let p = Point::new(g.apex.x + a_r * a.cos(), g.apex.y + a_r * a.sin());
            if i == 0 {
                arc.move_to(p);
            } else {
                arc.line_to(p);
            }
        }
        ops.push(Draw::stroke(
            arc,
            paint(pal.blueprint()),
            dashed(weight::HAIR, &[3.0, 2.0]),
        ));

        // Nodal bend line across long wing
        if self.show_nodes {
            ops.push(Draw::stroke(
                segment(
                    Point::new(
                        (g.apex.x + g.long_tip.x) * 0.5,
                        (g.apex.y + g.long_tip.y) * 0.5 - 6.0,
                    ),
                    Point::new(
                        (g.arch_mid.x + g.long_bot.x) * 0.5,
                        (g.arch_mid.y + g.long_bot.y) * 0.5 + 6.0,
                    ),
                ),
                paint(pal.blueprint()),
                dashed(weight::HAIR, &[4.0, 2.0]),
            ));
        }

        draw_strike_and_handles(&mut ops, handles, self.is_bow, self.pulse, pal);
        ops
    }

    // ─── Topology 6: CoupledCluster freestanding geode + multi-spire elevation ─
    fn draw_coupled_cluster_elevation(
        &self,
        bed: Rect,
        pal: &DraftPalette,
        handles: &[BlueprintHandle],
        draw_bed: bool,
    ) -> Vec<Draw> {
        let g = cluster_geom(bed, self.shape, &self.prisms);
        let mut ops = Vec::with_capacity(80);
        if draw_bed {
            draw_drafting_bed(&mut ops, bed, pal, true);
        }

        // Freestanding faceted mineral host matrix base (ZERO Bell silhouette!)
        let base_poly = polygon_path(&[
            Point::new(g.cx - g.base_rx * 0.86, g.base_y),
            Point::new(g.cx + g.base_rx * 0.86, g.base_y),
            Point::new(g.cx + g.base_rx, g.base_y + g.base_h * 0.45),
            Point::new(g.cx + g.base_rx * 0.78, g.base_y + g.base_h),
            Point::new(g.cx - g.base_rx * 0.78, g.base_y + g.base_h),
            Point::new(g.cx - g.base_rx, g.base_y + g.base_h * 0.45),
        ]);
        ops.push(Draw::fill(
            base_poly.clone(),
            paint(srgb_color(self.material_rgb, 0.30)),
        ));
        ops.push(Draw::stroke(
            base_poly,
            paint(pal.ink()),
            stroke(weight::BOLD),
        ));

        // Faceted multi-spire crystals driven directly by compiled `self.prisms`
        for spire in &g.spires {
            let poly = polygon_path(&spire.outline);
            ops.push(Draw::fill(poly.clone(), paint(pal.blueprint_alpha(0.24))));
            ops.push(Draw::stroke(poly, paint(pal.ink()), stroke(weight::LINE)));
            // Internal crystal facet ridge line
            ops.push(Draw::stroke(
                segment(spire.base_mid, spire.tip),
                paint(pal.blueprint()),
                stroke(weight::HAIR),
            ));
            // Nodal collar at cantilever root bridge
            if self.show_nodes {
                ops.push(Draw::stroke(
                    segment(spire.outline[0], spire.outline[4]),
                    paint(pal.brass()),
                    stroke(weight::LINE),
                ));
            }
        }

        draw_strike_and_handles(&mut ops, handles, self.is_bow, self.pulse, pal);
        ops
    }

    // ─── Decoupled Archetype 2D Handles & Elevations ─────────────────────────

    fn archetype_handles(
        &self,
        bed: Rect,
        labels: [&'static str; 5],
        horizontal: bool,
    ) -> Vec<BlueprintHandle> {
        let mk = |hit: BlueprintHit, pos: Point, label: &'static str| BlueprintHandle {
            hit,
            pos,
            label,
            active: self.active_hit == Some(hit),
        };
        let cx = bed.x + bed.w * 0.50;
        let cy = bed.y + bed.h * 0.50;
        let sx = (bed.w * 0.38).max(48.0);
        let sy = (bed.h * 0.35).max(48.0);
        let sc_n = self.shape.scale_norm() as f32;
        let w_n = self.shape.wall_norm() as f32;
        let p_n = self.shape.profile as f32;
        let ab_n = self.shape.arch_boss as f32;
        let as_n = self.shape.asymmetry as f32;

        let p_scale = Point::new(cx + sx * (0.76 + 0.22 * sc_n), cy - sy * 0.08);
        let p_wall = Point::new(cx + sx * (0.64 + 0.22 * w_n), cy + sy * 0.88);
        let p_prof = Point::new(cx + sx * (0.58 + 0.16 * p_n), cy - sy * 0.88);
        let p_arch = Point::new(cx, cy + sy * (0.82 - 0.18 * ab_n));
        let p_asym = Point::new(cx - sx * (0.76 + 0.14 * as_n), cy + sy * 0.84);

        let (impact, normal) = if horizontal {
            let x = bed.x + bed.w * (0.16 + self.strike_height as f32 * 0.58);
            (Point::new(x, cy - sy * 0.22), (0.0_f32, -1.0_f32))
        } else {
            let y = bed.y + bed.h * (0.72 - self.strike_height as f32 * 0.50);
            (Point::new(cx - sx * 0.72, y), (-1.0_f32, 0.0_f32))
        };
        let (head, _) = strike_vector_head(impact, normal, self.strike_angle_deg, 26.0);
        vec![
            mk(BlueprintHit::Axis(BlueprintAxis::Scale), p_scale, labels[0]),
            mk(
                BlueprintHit::Axis(BlueprintAxis::WallRatio),
                p_wall,
                labels[1],
            ),
            mk(
                BlueprintHit::Axis(BlueprintAxis::Profile),
                p_prof,
                labels[2],
            ),
            mk(
                BlueprintHit::Axis(BlueprintAxis::ArchBoss),
                p_arch,
                labels[3],
            ),
            mk(
                BlueprintHit::Axis(BlueprintAxis::Asymmetry),
                p_asym,
                labels[4],
            ),
            mk(BlueprintHit::StrikeHeight, impact, "Strike"),
            mk(BlueprintHit::StrikeAngle, head, "Angle"),
        ]
    }

    fn draw_prism_bell_elevation(
        &self,
        bed: Rect,
        pal: &DraftPalette,
        handles: &[BlueprintHandle],
        draw_bed: bool,
    ) -> Vec<Draw> {
        let mut ops = Vec::with_capacity(48);
        if draw_bed {
            draw_drafting_bed(&mut ops, bed, pal, true);
        }
        let cx = bed.x + bed.w * 0.50;
        let cy = bed.y + bed.h * 0.54;
        let sc = (0.76 + 0.24 * self.shape.scale_norm() as f32).clamp(0.66, 1.04);
        let hh = bed.h * 0.30 * sc;
        let w_bot = bed.w * 0.27 * sc * (1.0 + 0.12 * self.shape.profile as f32).clamp(0.78, 1.16);
        let w_top = w_bot * 0.58;
        let wall = (4.0 + 5.0 * self.shape.wall_norm() as f32).min(w_top * 0.42);
        let top_y = cy - hh;
        let bot_y = cy + hh;

        ops.push(Draw::stroke(
            segment(Point::new(cx, top_y - 26.0), Point::new(cx, bot_y + 12.0)),
            paint(pal.rule()),
            dashed(weight::HAIR, &[5.0, 3.0]),
        ));
        let outer = polygon_path(&[
            Point::new(cx - w_top, top_y),
            Point::new(cx + w_top, top_y),
            Point::new(cx + w_bot, bot_y),
            Point::new(cx - w_bot, bot_y),
        ]);
        ops.push(Draw::fill(
            outer.clone(),
            paint(srgb_color(self.material_rgb, 0.25)),
        ));
        ops.push(Draw::stroke(outer, paint(pal.ink()), stroke(weight::BOLD)));
        // Dashed inner wall cavity
        let mut inner = Path::new();
        inner.move_to(Point::new(cx - w_bot + wall, bot_y));
        inner.line_to(Point::new(cx - w_top + wall, top_y + wall));
        inner.line_to(Point::new(cx + w_top - wall, top_y + wall));
        inner.line_to(Point::new(cx + w_bot - wall, bot_y));
        ops.push(Draw::stroke(
            inner,
            paint(pal.blueprint()),
            dashed(weight::LINE, &[4.0, 3.0]),
        ));
        // Top iron bale + arched strap loop
        let bale = rounded_rect_path(cx, top_y - 12.0, w_top * 0.44, 12.0, 6.0);
        ops.push(Draw::stroke(bale, paint(pal.brass()), stroke(weight::LINE)));
        draw_strike_and_handles(&mut ops, handles, self.is_bow, self.pulse, pal);
        ops
    }

    fn draw_singing_bowl_elevation(
        &self,
        bed: Rect,
        pal: &DraftPalette,
        handles: &[BlueprintHandle],
        draw_bed: bool,
        straight_wall: bool,
    ) -> Vec<Draw> {
        let mut ops = Vec::with_capacity(56);
        if draw_bed {
            draw_drafting_bed(&mut ops, bed, pal, true);
        }
        let cx = bed.x + bed.w * 0.50;
        let cy = bed.y + bed.h * 0.48;
        let sc = (0.76 + 0.24 * self.shape.scale_norm() as f32).clamp(0.66, 1.02);
        let r_rim = bed.w * 0.34 * sc;
        let h_bowl = bed.h * 0.26 * sc * (1.0 + 0.14 * self.shape.profile as f32).clamp(0.75, 1.18);
        let top_y = cy - h_bowl * 0.55;
        let bot_y = cy + h_bowl * 0.75;
        let wall = (4.5 + 5.5 * self.shape.wall_norm() as f32).clamp(4.0, r_rim * 0.24);

        ops.push(Draw::stroke(
            segment(Point::new(cx, top_y - 14.0), Point::new(cx, bot_y + 22.0)),
            paint(pal.rule()),
            dashed(weight::HAIR, &[5.0, 3.0]),
        ));
        let mut bowl = Path::new();
        let steps = 20usize;
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let a = t * (PI as f32);
            let x = if straight_wall {
                let s = -1.0 + 2.0 * t;
                cx + s * r_rim
            } else {
                cx - r_rim * a.cos()
            };
            let y = if straight_wall {
                let u = (t - 0.5).abs() * 2.0;
                if u > 0.85 {
                    top_y + (1.0 - (u - 0.85) / 0.15) * (bot_y - top_y)
                } else {
                    bot_y
                }
            } else {
                (top_y + (bot_y - top_y) * a.sin()).min(bot_y)
            };
            if i == 0 {
                bowl.move_to(Point::new(x, y));
            } else {
                bowl.line_to(Point::new(x, y));
            }
        }
        // Trace inner wall back to left rim so bowl fills cleanly as a U-section
        for i in (0..=steps).rev() {
            let t = i as f32 / steps as f32;
            let a = t * (PI as f32);
            let ir = (r_rim - wall).max(8.0);
            let ibot = (bot_y - wall).max(top_y + 8.0);
            let x = if straight_wall {
                cx + (-1.0 + 2.0 * t) * ir
            } else {
                cx - ir * a.cos()
            };
            let y = if straight_wall {
                let u = (t - 0.5).abs() * 2.0;
                if u > 0.85 {
                    top_y + (1.0 - (u - 0.85) / 0.15) * (ibot - top_y)
                } else {
                    ibot
                }
            } else {
                (top_y + (ibot - top_y) * a.sin()).min(ibot)
            };
            bowl.line_to(Point::new(x, y));
        }
        bowl.close();
        ops.push(Draw::fill(
            bowl.clone(),
            paint(srgb_color(self.material_rgb, 0.28)),
        ));
        ops.push(Draw::stroke(bowl, paint(pal.ink()), stroke(weight::BOLD)));

        if self.water_fill > 0.02 {
            let wy = (bot_y - wall) - self.water_fill as f32 * ((bot_y - wall - top_y) * 0.82);
            let wx = (r_rim - wall * 1.1).max(10.0);
            ops.push(Draw::stroke(
                segment(Point::new(cx - wx, wy), Point::new(cx + wx, wy)),
                paint(pal.blueprint()),
                dashed(weight::LINE, &[4.0, 2.0]),
            ));
        }
        // Dashed cushion torus resting underneath the bowl
        let cush = rounded_rect_path(cx, bot_y + 10.0, r_rim * 0.62, 7.0, 6.0);
        ops.push(Draw::stroke(
            cush,
            paint(pal.ink_dim()),
            dashed(weight::LINE, &[3.0, 3.0]),
        ));
        draw_strike_and_handles(&mut ops, handles, self.is_bow, self.pulse, pal);
        ops
    }

    fn draw_nested_bowls_elevation(
        &self,
        bed: Rect,
        pal: &DraftPalette,
        handles: &[BlueprintHandle],
        draw_bed: bool,
    ) -> Vec<Draw> {
        let mut ops = Vec::with_capacity(64);
        if draw_bed {
            draw_drafting_bed(&mut ops, bed, pal, true);
        }
        let cx = bed.x + bed.w * 0.50;
        let cy = bed.y + bed.h * 0.48;
        let sc = (0.78 + 0.22 * self.shape.scale_norm() as f32).clamp(0.68, 1.02);
        let span = bed.w * 0.40 * sc;
        // Horizontal spindle axis + flywheel + end stanchions + base rail
        ops.push(Draw::stroke(
            segment(Point::new(cx - span, cy), Point::new(cx + span, cy)),
            paint(pal.brass()),
            stroke(weight::BOLD),
        ));
        let fw = rounded_rect_path(cx - span * 0.90, cy, 4.5, bed.h * 0.16 * sc, 2.0);
        ops.push(Draw::fill(fw.clone(), paint(pal.brass_alpha(0.30))));
        ops.push(Draw::stroke(fw, paint(pal.brass()), stroke(weight::LINE)));
        let rail_y = cy + bed.h * 0.28 * sc;
        ops.push(Draw::stroke(
            segment(Point::new(cx - span, rail_y), Point::new(cx + span, rail_y)),
            paint(pal.ink_dim()),
            stroke(weight::LINE),
        ));
        for sx in [-span * 0.96, span * 0.96] {
            ops.push(Draw::stroke(
                segment(Point::new(cx + sx, cy), Point::new(cx + sx, rail_y)),
                paint(pal.ink_dim()),
                stroke(weight::LINE),
            ));
        }
        // 7 nested concentric blown-glass bowl profiles along X
        let spread = (1.0 + 0.10 * self.shape.profile as f32).clamp(0.86, 1.08);
        for i in 0..7 {
            let fi = i as f32 / 6.0;
            let xr = cx + (-0.28 + 1.04 * fi) * span * spread;
            let ry = bed.h * (0.24 - 0.15 * fi) * sc;
            let depth = ry * 0.72;
            let mut arc = Path::new();
            let steps = 14usize;
            for k in 0..=steps {
                let a = -0.5 * (PI as f32) + (k as f32 / steps as f32) * (PI as f32);
                let px = xr - depth * a.cos();
                let py = cy + ry * a.sin();
                if k == 0 {
                    arc.move_to(Point::new(px, py));
                } else {
                    arc.line_to(Point::new(px, py));
                }
            }
            ops.push(Draw::stroke(
                arc,
                paint(if i == 0 || i == 6 {
                    pal.ink()
                } else {
                    pal.blueprint()
                }),
                stroke(if i == 0 { weight::BOLD } else { weight::LINE }),
            ));
        }
        draw_strike_and_handles(&mut ops, handles, self.is_bow, self.pulse, pal);
        ops
    }

    fn draw_cymbal_crotale_elevation(
        &self,
        bed: Rect,
        pal: &DraftPalette,
        handles: &[BlueprintHandle],
        draw_bed: bool,
        is_crotale: bool,
    ) -> Vec<Draw> {
        let mut ops = Vec::with_capacity(56);
        if draw_bed {
            draw_drafting_bed(&mut ops, bed, pal, true);
        }
        let cx = bed.x + bed.w * 0.50;
        let cy = bed.y + bed.h * 0.50;
        let sc = (0.78 + 0.22 * self.shape.scale_norm() as f32).clamp(0.68, 1.04);
        let half_w = bed.w * (if is_crotale { 0.30 } else { 0.40 }) * sc;
        let thick = if is_crotale {
            (7.0 + 6.0 * self.shape.wall_norm() as f32).clamp(6.0, 15.0)
        } else {
            (2.8 + 2.8 * self.shape.wall_norm() as f32).clamp(2.5, 6.5)
        };
        let cup_h = (12.0 + 8.0 * (0.5 + 0.5 * self.shape.arch_boss as f32)) * sc;
        let bow_h = if is_crotale { 4.0 } else { 15.0 } * sc;
        let cup_f = if is_crotale { 0.42 } else { 0.24 };

        let y_of = |u: f32| -> f32 {
            let bow = bow_h * (1.0 - u.powf(if is_crotale { 2.0 } else { 1.65 }));
            let t = ((u - cup_f * 0.48) / (cup_f * 0.67)).clamp(0.0, 1.0);
            let cup = cup_h * (1.0 - t * t * (3.0 - 2.0 * t));
            cy - bow - cup
        };

        // Vertical chrome stand post + felt grommet washers + wingnut
        ops.push(Draw::stroke(
            segment(
                Point::new(cx, cy - bow_h - cup_h - 14.0),
                Point::new(cx, cy + bed.h * 0.26),
            ),
            paint(pal.ink_dim()),
            stroke(weight::BOLD),
        ));
        let top_y0 = y_of(0.0);
        let felt = rounded_rect_path(cx, top_y0 - thick * 0.5 - 4.0, 10.0, 4.0, 2.0);
        ops.push(Draw::fill(felt.clone(), paint(pal.brass_alpha(0.35))));
        ops.push(Draw::stroke(felt, paint(pal.brass()), stroke(weight::LINE)));

        // Swept horizontal camber cross-section polygon
        let mut prof = Path::new();
        let steps = 28usize;
        for i in 0..=steps {
            let s = -1.0 + 2.0 * (i as f32 / steps as f32);
            let pt = Point::new(cx + s * half_w, y_of(s.abs()) - thick * 0.5);
            if i == 0 {
                prof.move_to(pt);
            } else {
                prof.line_to(pt);
            }
        }
        for i in (0..=steps).rev() {
            let s = -1.0 + 2.0 * (i as f32 / steps as f32);
            prof.line_to(Point::new(cx + s * half_w, y_of(s.abs()) + thick * 0.5));
        }
        prof.close();
        ops.push(Draw::fill(
            prof.clone(),
            paint(srgb_color(self.material_rgb, 0.30)),
        ));
        ops.push(Draw::stroke(prof, paint(pal.ink()), stroke(weight::BOLD)));
        draw_strike_and_handles(&mut ops, handles, self.is_bow, self.pulse, pal);
        ops
    }

    fn draw_rect_plate_elevation(
        &self,
        bed: Rect,
        pal: &DraftPalette,
        handles: &[BlueprintHandle],
        draw_bed: bool,
    ) -> Vec<Draw> {
        let mut ops = Vec::with_capacity(48);
        if draw_bed {
            draw_drafting_bed(&mut ops, bed, pal, true);
        }
        let cx = bed.x + bed.w * 0.50;
        let cy = bed.y + bed.h * 0.54;
        let sc = (0.76 + 0.24 * self.shape.scale_norm() as f32).clamp(0.66, 1.02);
        let hw = bed.w * 0.26 * sc * (1.0 + 0.16 * self.shape.profile as f32).clamp(0.76, 1.18);
        let hh = bed.h * 0.31 * sc;
        let hx = hw * 0.52;
        let hy = cy - hh * 0.76;

        // Punch twin top suspension holes via Draw::fill_even_odd (zero opaque paper fills!)
        let mut plate_eo = Path::new();
        append_rounded_rect(&mut plate_eo, cx, cy, hw, hh, 5.0);
        append_ellipse(&mut plate_eo, cx - hx, hy, 4.0, 4.0, 16);
        append_ellipse(&mut plate_eo, cx + hx, hy, 4.0, 4.0, 16);
        let outline = rounded_rect_path(cx, cy, hw, hh, 5.0);
        ops.push(Draw::fill_even_odd(
            plate_eo,
            paint(srgb_color(self.material_rgb, 0.26)),
        ));
        ops.push(Draw::stroke(
            outline,
            paint(pal.ink()),
            stroke(weight::BOLD),
        ));
        let bar_y = (cy - hh - 16.0).max(bed.y + 4.0);
        for sx in [-hx, hx] {
            let mut hole = Path::new();
            hole.circle(Point::new(cx + sx, hy), 4.0);
            ops.push(Draw::stroke(hole, paint(pal.ink()), stroke(weight::LINE)));
            ops.push(Draw::stroke(
                segment(Point::new(cx + sx, hy), Point::new(cx + sx, bar_y)),
                paint(pal.ink_dim()),
                stroke(weight::LINE),
            ));
        }
        ops.push(Draw::stroke(
            segment(
                Point::new(cx - hw * 0.85, bar_y),
                Point::new(cx + hw * 0.85, bar_y),
            ),
            paint(pal.ink()),
            stroke(weight::BOLD),
        ));
        draw_strike_and_handles(&mut ops, handles, self.is_bow, self.pulse, pal);
        ops
    }

    fn draw_mallet_bar_elevation(
        &self,
        bed: Rect,
        pal: &DraftPalette,
        handles: &[BlueprintHandle],
        draw_bed: bool,
    ) -> Vec<Draw> {
        let mut ops = Vec::with_capacity(56);
        if draw_bed {
            draw_drafting_bed(&mut ops, bed, pal, true);
        }
        let cx = bed.x + bed.w * 0.50;
        let cy = bed.y + bed.h * 0.44;
        let sc = (0.78 + 0.22 * self.shape.scale_norm() as f32).clamp(0.68, 1.04);
        let hl = bed.w * 0.39 * sc;
        let ht = (8.0 + 7.5 * self.shape.wall_norm() as f32).clamp(7.0, 17.0);
        let u_arch = (0.5 * (self.shape.arch_boss as f32 + 1.0)).clamp(0.0, 1.0);

        // Horizontal bar with authentic parabolic underside arch undercut
        let mut bar = Path::new();
        bar.move_to(Point::new(cx - hl, cy - ht));
        bar.line_to(Point::new(cx + hl, cy - ht));
        bar.line_to(Point::new(cx + hl, cy + ht));
        let steps = 20usize;
        let x_arch = 0.58 * hl;
        let depth = 1.08 * ht * u_arch;
        for i in (0..=steps).rev() {
            let x = -hl + (i as f32 / steps as f32) * (2.0 * hl);
            let ux = (x.abs() / x_arch).clamp(0.0, 1.0);
            let y = cy + ht - depth * (1.0 - ux * ux);
            bar.line_to(Point::new(cx + x, y));
        }
        bar.close();
        ops.push(Draw::fill(
            bar.clone(),
            paint(srgb_color(self.material_rgb, 0.28)),
        ));
        ops.push(Draw::stroke(bar, paint(pal.ink()), stroke(weight::BOLD)));

        // Dashed 0.224 L / 0.776 L nodal lines + felt support rails
        let xn = 0.552 * hl;
        for sx in [-xn, xn] {
            if self.show_nodes {
                ops.push(Draw::stroke(
                    segment(
                        Point::new(cx + sx, cy - ht - 12.0),
                        Point::new(cx + sx, cy + ht + 16.0),
                    ),
                    paint(pal.blueprint()),
                    dashed(weight::HAIR, &[4.0, 2.0]),
                ));
            }
            let rail = rounded_rect_path(cx + sx, cy + ht + 5.0, 6.0, 4.0, 2.0);
            ops.push(Draw::fill(rail.clone(), paint(pal.brass_alpha(0.32))));
            ops.push(Draw::stroke(rail, paint(pal.brass()), stroke(weight::LINE)));
        }

        // Resonator tube underneath (when arch-tuned) or box cue (when variant > 0)
        if u_arch > 0.25 {
            let res_h = (bed.h * 0.24).clamp(24.0, 52.0);
            let res = rounded_rect_path(cx, cy + ht + 12.0 + res_h * 0.5, 13.0, res_h * 0.5, 2.0);
            ops.push(Draw::stroke(
                res,
                paint(pal.blueprint()),
                dashed(weight::LINE, &[4.0, 3.0]),
            ));
        } else if self.variant > 0 {
            let box_r = rounded_rect_path(cx, cy + ht + 22.0, hl * 0.34, 12.0, 3.0);
            ops.push(Draw::stroke(
                box_r,
                paint(pal.blueprint()),
                dashed(weight::LINE, &[4.0, 3.0]),
            ));
        }
        draw_strike_and_handles(&mut ops, handles, self.is_bow, self.pulse, pal);
        ops
    }

    fn draw_triangle_elevation(
        &self,
        bed: Rect,
        pal: &DraftPalette,
        handles: &[BlueprintHandle],
        draw_bed: bool,
    ) -> Vec<Draw> {
        let mut ops = Vec::with_capacity(32);
        if draw_bed {
            draw_drafting_bed(&mut ops, bed, pal, true);
        }
        let cx = bed.x + bed.w * 0.50;
        let cy = bed.y + bed.h * 0.54;
        let sc = (0.76 + 0.24 * self.shape.scale_norm() as f32).clamp(0.66, 1.02);
        let side = bed.w.min(bed.h) * 0.66 * sc;
        let half_s = side * 0.5;
        let h_tri = side * 0.866;
        let a = Point::new(cx, cy - h_tri * 0.56);
        let b = Point::new(cx - half_s, cy + h_tri * 0.44);
        let gap = (side * (0.14 + 0.05 * self.shape.profile as f32)).clamp(8.0, side * 0.26);
        let c_bot = Point::new(cx + half_s - gap, cy + h_tri * 0.44);
        let c_rt = Point::new(cx + half_s - 0.5 * gap, cy + h_tri * 0.44 - 0.866 * gap);
        let rod_w = (weight::BOLD + 2.2 * self.shape.wall_norm() as f32).clamp(2.5, 6.0);

        let mut tri = Path::new();
        tri.move_to(c_rt);
        tri.line_to(a);
        tri.line_to(b);
        tri.line_to(c_bot);
        ops.push(Draw::stroke(tri, paint(pal.ink()), stroke(rod_w)));
        // Apex nylon suspension loop + clip
        ops.push(Draw::stroke(
            segment(a, Point::new(cx, (a.y - 22.0).max(bed.y + 4.0))),
            paint(pal.brass()),
            stroke(weight::LINE),
        ));
        draw_strike_and_handles(&mut ops, handles, self.is_bow, self.pulse, pal);
        ops
    }

    fn draw_jingle_cluster_elevation(
        &self,
        bed: Rect,
        pal: &DraftPalette,
        handles: &[BlueprintHandle],
        draw_bed: bool,
    ) -> Vec<Draw> {
        let mut ops = Vec::with_capacity(48);
        if draw_bed {
            draw_drafting_bed(&mut ops, bed, pal, true);
        }
        let cx = bed.x + bed.w * 0.50;
        let cy = bed.y + bed.h * 0.50;
        let sc = (0.78 + 0.22 * self.shape.scale_norm() as f32).clamp(0.68, 1.02);
        let h_tot = bed.h * 0.36 * sc;
        // Hardwood grip handle + leather cuff
        let handle = rounded_rect_path(cx, cy + h_tot * 0.58, 9.0 * sc, h_tot * 0.42, 5.0);
        ops.push(Draw::fill(handle.clone(), paint(pal.brass_alpha(0.24))));
        ops.push(Draw::stroke(
            handle,
            paint(pal.ink_dim()),
            stroke(weight::LINE),
        ));
        let cuff = rounded_rect_path(cx, cy - h_tot * 0.24, 14.0 * sc, h_tot * 0.52, 5.0);
        ops.push(Draw::stroke(cuff, paint(pal.brass()), stroke(weight::LINE)));
        // 3 tiers of clustered bronze jingle bells
        let r_j = (7.5 + 3.5 * self.shape.wall_norm() as f32) * sc;
        let sp_y = (h_tot * 0.34 * (1.0 + 0.12 * self.shape.profile as f32)).clamp(12.0, 28.0);
        for tier in -1..=1 {
            let y = cy - h_tot * 0.24 + tier as f32 * sp_y;
            for sx in [-21.0_f32, 0.0, 21.0] {
                let mut jb = Path::new();
                jb.circle(Point::new(cx + sx * sc, y), r_j);
                ops.push(Draw::fill(
                    jb.clone(),
                    paint(srgb_color(self.material_rgb, 0.30)),
                ));
                ops.push(Draw::stroke(jb, paint(pal.ink()), stroke(weight::LINE)));
            }
        }
        draw_strike_and_handles(&mut ops, handles, self.is_bow, self.pulse, pal);
        ops
    }
}

// ─── Shared drafting primitives & parametric per-topology geometry ───────────

struct SectionMetrics {
    bed: Rect,
    cx: f32,
    cy: f32,
    outer_r: f32,
    wall_px: f32,
    inner_r: f32,
}

fn section_metrics(r: Rect, shape: BlueprintShape5D) -> SectionMetrics {
    let bed = inset_bed(r);
    let cx = bed.x + bed.w * 0.50;
    let cy = bed.y + bed.h * 0.50;
    let max_r = (bed.w.min(bed.h) * 0.44).max(16.0);
    let outer_r = max_r * (0.72 + 0.28 * shape.scale_norm() as f32);
    let wall_px = (outer_r * (0.12 + 0.24 * shape.wall_norm() as f32)).clamp(4.0, outer_r * 0.46);
    let inner_r = (outer_r - wall_px).max(3.0);
    SectionMetrics {
        bed,
        cx,
        cy,
        outer_r,
        wall_px,
        inner_r,
    }
}

fn finite_or(v: f64, fallback: f64) -> f64 {
    if v.is_finite() { v } else { fallback }
}

fn inset_bed(r: Rect) -> Rect {
    Rect {
        x: r.x + 2.0,
        y: r.y + 2.0,
        w: (r.w - 4.0).max(24.0),
        h: (r.h - 4.0).max(24.0),
    }
}

fn draw_drafting_bed(ops: &mut Vec<Draw>, bed: Rect, pal: &DraftPalette, grid: bool) {
    let mut bg = Path::new();
    bg.rounded_rect(morf::geometry::Rect::new(bed.x, bed.y, bed.w, bed.h), 3.0);
    ops.push(Draw::fill(bg.clone(), paint(pal.paper())));
    ops.push(Draw::stroke(bg, paint(pal.rule()), stroke(weight::HAIR)));
    if grid {
        let step = 24.0_f32;
        let mut x = bed.x + step;
        while x < bed.x + bed.w - 4.0 {
            ops.push(Draw::stroke(
                segment(
                    Point::new(x, bed.y + 4.0),
                    Point::new(x, bed.y + bed.h - 4.0),
                ),
                paint(pal.grid()),
                stroke(weight::HAIR),
            ));
            x += step;
        }
        let mut y = bed.y + step;
        while y < bed.y + bed.h - 4.0 {
            ops.push(Draw::stroke(
                segment(
                    Point::new(bed.x + 4.0, y),
                    Point::new(bed.x + bed.w - 4.0, y),
                ),
                paint(pal.grid()),
                stroke(weight::HAIR),
            ));
            y += step;
        }
    }
}

fn polygon_path(pts: &[Point]) -> Path {
    let mut p = Path::new();
    if let Some((&first, rest)) = pts.split_first() {
        p.move_to(first);
        for &pt in rest {
            p.line_to(pt);
        }
        p.close();
    }
    p
}

fn append_ellipse(p: &mut Path, cx: f32, cy: f32, rx: f32, ry: f32, n: usize) {
    for i in 0..=n {
        let a = (i as f32 / n as f32) * (TAU as f32);
        let pt = Point::new(cx + rx * a.cos(), cy + ry * a.sin());
        if i == 0 {
            p.move_to(pt);
        } else {
            p.line_to(pt);
        }
    }
    p.close();
}

fn ellipse_path(cx: f32, cy: f32, rx: f32, ry: f32, n: usize) -> Path {
    let mut p = Path::new();
    append_ellipse(&mut p, cx, cy, rx, ry, n);
    p
}

fn append_rounded_rect(p: &mut Path, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) {
    let r = r.min(hw).min(hh).max(0.5);
    let corners = [
        (cx + hw - r, cy - hh + r, -0.5 * PI as f32, 0.0_f32),
        (cx + hw - r, cy + hh - r, 0.0_f32, 0.5 * PI as f32),
        (cx - hw + r, cy + hh - r, 0.5 * PI as f32, PI as f32),
        (cx - hw + r, cy - hh + r, PI as f32, 1.5 * PI as f32),
    ];
    let mut first = true;
    for &(qx, qy, a0, a1) in &corners {
        for s in 0..=4 {
            let a = a0 + (s as f32 / 4.0) * (a1 - a0);
            let pt = Point::new(qx + r * a.cos(), qy + r * a.sin());
            if first {
                p.move_to(pt);
                first = false;
            } else {
                p.line_to(pt);
            }
        }
    }
    p.close();
}

fn rounded_rect_path(cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> Path {
    let mut p = Path::new();
    append_rounded_rect(&mut p, cx, cy, hw, hh, r);
    p
}

fn strike_vector_head(
    impact: Point,
    normal: (f32, f32),
    angle_deg: f64,
    dist: f32,
) -> (Point, (f32, f32)) {
    let ang = (angle_deg.clamp(-75.0, 75.0) as f32).to_radians();
    let (s, c) = ang.sin_cos();
    let dx = normal.0 * c - normal.1 * s;
    let dy = normal.0 * s + normal.1 * c;
    let len = dx.hypot(dy).max(1e-5);
    let dir = (dx / len, dy / len);
    (
        Point::new(impact.x + dir.0 * dist, impact.y + dir.1 * dist),
        dir,
    )
}

fn draw_handle_marker(
    ops: &mut Vec<Draw>,
    pt: Point,
    active: bool,
    pal: &DraftPalette,
    secondary: bool,
) {
    let rad = if active { 5.5 } else { 4.0 };
    let mut c = Path::new();
    c.circle(pt, rad);
    let fill_c = if active {
        pal.brass()
    } else {
        pal.paper().with_alpha(0.65)
    };
    let stroke_c = if active || !secondary {
        pal.brass()
    } else {
        pal.blueprint()
    };
    ops.push(Draw::fill(c.clone(), paint(fill_c)));
    ops.push(Draw::stroke(c, paint(stroke_c), stroke(weight::LINE)));
}

fn draw_strike_and_handles(
    ops: &mut Vec<Draw>,
    handles: &[BlueprintHandle],
    is_bow: bool,
    pulse: f64,
    pal: &DraftPalette,
) {
    let impact = handles
        .iter()
        .find(|h| h.hit == BlueprintHit::StrikeHeight)
        .map(|h| h.pos);
    let head = handles
        .iter()
        .find(|h| h.hit == BlueprintHit::StrikeAngle)
        .map(|h| h.pos);
    if let (Some(imp), Some(hd)) = (impact, head) {
        let dir_x = imp.x - hd.x;
        let dir_y = imp.y - hd.y;
        let len = dir_x.hypot(dir_y).max(1e-5);
        let dir = (dir_x / len, dir_y / len);
        ops.push(Draw::stroke(
            segment(hd, imp),
            paint(pal.brass()),
            stroke(weight::LINE),
        ));
        ops.push(Draw::fill(
            arrowhead(imp, dir, 7.0, 3.5),
            paint(pal.brass()),
        ));
        if is_bow {
            // Tangential bow hair stroke indicator
            let perp = (-dir.1, dir.0);
            ops.push(Draw::stroke(
                segment(
                    Point::new(imp.x - perp.0 * 16.0, imp.y - perp.1 * 16.0),
                    Point::new(imp.x + perp.0 * 16.0, imp.y + perp.1 * 16.0),
                ),
                paint(pal.brass()),
                stroke(weight::BOLD),
            ));
        }
        if pulse > 0.05 {
            let mut ring = Path::new();
            ring.circle(imp, 5.0 + pulse as f32 * 8.0);
            ops.push(Draw::stroke(
                ring,
                paint(pal.brass_alpha(0.65)),
                stroke(weight::HAIR),
            ));
        }
    }
    for h in handles {
        let sec = matches!(
            h.hit,
            BlueprintHit::Axis(BlueprintAxis::WallRatio | BlueprintAxis::Asymmetry)
        );
        draw_handle_marker(ops, h.pos, h.active, pal, sec);
    }
}

struct TubeGeom {
    cx: f32,
    cy: f32,
    top_y: f32,
    bot_y: f32,
    height: f32,
    r_out: f32,
    r_top: f32,
    r_bot: f32,
    r_in_top: f32,
    r_in_bot: f32,
    plug_h: f32,
    twist_px: f32,
}

impl TubeGeom {
    fn r_at(&self, frac_from_bot: f32) -> f32 {
        self.r_bot + (self.r_top - self.r_bot) * frac_from_bot.clamp(0.0, 1.0)
    }
}

fn tube_geom(bed: Rect, s: BlueprintShape5D) -> TubeGeom {
    let cx = bed.x + bed.w * 0.50;
    let cy = bed.y + bed.h * 0.50;
    let height = (bed.h * (0.48 + 0.34 * s.scale_norm() as f32)).clamp(50.0, bed.h * 0.84);
    let top_y = cy - height * 0.5;
    let bot_y = cy + height * 0.5;
    let r_out = (bed.w * (0.065 + 0.095 * s.wall_norm() as f32)).clamp(10.0, bed.w * 0.20);
    let taper = s.profile as f32 * 0.24;
    let r_top = (r_out * (1.0 - taper)).clamp(7.0, bed.w * 0.22);
    let r_bot = (r_out * (1.0 + taper)).clamp(7.0, bed.w * 0.22);
    let wall = (r_out * (0.18 + 0.24 * s.wall_norm() as f32)).clamp(3.0, r_out * 0.55);
    let r_in_top = (r_top - wall).max(2.5);
    let r_in_bot = (r_bot - wall).max(2.5);
    let plug_h = (height * (0.04 + 0.14 * s.arch_boss.max(0.0) as f32)).clamp(4.0, height * 0.22);
    let twist_px = s.asymmetry as f32 * 18.0;
    TubeGeom {
        cx,
        cy,
        top_y,
        bot_y,
        height,
        r_out,
        r_top,
        r_bot,
        r_in_top,
        r_in_bot,
        plug_h,
        twist_px,
    }
}

struct VesselGeom {
    cx: f32,
    rim_y: f32,
    bowl_bot_y: f32,
    foot_y: f32,
    bowl_h: f32,
    stem_h: f32,
    rim_r: f32,
    wall_px: f32,
    stem_r: f32,
    foot_r: f32,
    curve_exp: f32,
    oval_px: f32,
}

impl VesselGeom {
    fn bowl_r(&self, u: f32) -> f32 {
        let u = u.clamp(0.0, 1.0);
        let base = self.stem_r * 1.15;
        let flare = (self.rim_r - base) * u.max(0.001).powf(self.curve_exp) * (1.0 - 0.10 * u * u);
        (base + flare).max(base)
    }
}

fn vessel_geom(bed: Rect, s: BlueprintShape5D) -> VesselGeom {
    let cx = bed.x + bed.w * 0.50;
    let total_h = (bed.h * 0.78).max(60.0);
    let rim_y = bed.y + bed.h * 0.12;
    let foot_y = rim_y + total_h;
    let bowl_h = total_h * (0.54 - 0.08 * s.arch_boss as f32).clamp(0.40, 0.66);
    let bowl_bot_y = rim_y + bowl_h;
    let stem_h = (foot_y - bowl_bot_y).max(16.0);
    let rim_r = (bed.w * (0.16 + 0.18 * s.scale_norm() as f32)).clamp(20.0, bed.w * 0.34);
    let wall_px = (2.5 + 6.5 * s.wall_norm() as f32).clamp(2.5, 10.0);
    let stem_r = (4.5 + 5.5 * ((s.arch_boss as f32 + 1.0) * 0.5)).clamp(3.5, 11.0);
    let foot_r = (rim_r * 0.72).clamp(16.0, bed.w * 0.28);
    let curve_exp = (0.48 - 0.22 * s.profile as f32).clamp(0.24, 0.80);
    let oval_px = s.asymmetry as f32 * 9.0;
    VesselGeom {
        cx,
        rim_y,
        bowl_bot_y,
        foot_y,
        bowl_h,
        stem_h,
        rim_r,
        wall_px,
        stem_r,
        foot_r,
        curve_exp,
        oval_px,
    }
}

struct PlateGeom {
    cx: f32,
    cy: f32,
    disc_r: f32,
    wall_px: f32,
    rim_depth: f32,
    boss_px: f32,
    dish_px: f32,
    cord_y: f32,
}

impl PlateGeom {
    fn z_at(&self, r_norm: f32) -> f32 {
        let rn = r_norm.clamp(0.0, 1.0);
        let boss = self.boss_px * (-(rn / 0.30).powi(2)).exp();
        let dish = self.dish_px * (1.0 - rn * rn).max(0.0);
        boss + dish
    }
}

fn plate_geom(bed: Rect, s: BlueprintShape5D) -> PlateGeom {
    let cx = bed.x + bed.w * 0.50;
    let cy = bed.y + bed.h * 0.50;
    let disc_r = (bed.h * (0.26 + 0.16 * s.scale_norm() as f32)).clamp(28.0, bed.h * 0.43);
    let wall_px = (4.0 + 9.0 * s.wall_norm() as f32).clamp(3.5, 14.0);
    let rim_depth = (14.0 + 18.0 * ((s.profile as f32 + 1.0) * 0.5)).clamp(8.0, 34.0);
    let boss_px = (3.0 + 28.0 * ((s.arch_boss as f32 + 1.0) * 0.5)).clamp(2.0, 34.0);
    let dish_px = (4.0 + 14.0 * ((s.arch_boss as f32 + 1.0) * 0.5)).clamp(2.0, 20.0);
    let cord_y = disc_r * (0.72 + 0.16 * s.asymmetry as f32).clamp(0.55, 0.94);
    PlateGeom {
        cx,
        cy,
        disc_r,
        wall_px,
        rim_depth,
        boss_px,
        dish_px,
        cord_y,
    }
}

struct SlabGeom {
    apex: Point,
    hole: Point,
    long_tip: Point,
    long_bot: Point,
    short_tip: Point,
    short_bot: Point,
    arch_mid: Point,
    thick_px: f32,
}

fn slab_geom(bed: Rect, s: BlueprintShape5D) -> SlabGeom {
    let cx = bed.x + bed.w * 0.50;
    let apex = Point::new(cx, bed.y + bed.h * 0.24);
    let hole = Point::new(cx, apex.y + 14.0);
    // Vertex angle spans 108..165 deg driven by arch_boss!
    let vertex_deg = 136.5 + 28.5 * s.arch_boss as f32;
    let half_ang = (vertex_deg * 0.5).to_radians();
    let base_len =
        (bed.w.min(bed.h) * (0.34 + 0.24 * s.scale_norm() as f32)).clamp(36.0, bed.w * 0.44);
    let ratio = (0.74 + 0.20 * s.profile as f32).clamp(0.52, 0.96);
    let long_len = base_len;
    let short_len = base_len * ratio;
    let blade_h = (bed.h * (0.16 + 0.12 * s.wall_norm() as f32)).clamp(16.0, bed.h * 0.30);

    let long_tip = Point::new(
        apex.x + long_len * half_ang.sin(),
        apex.y + long_len * half_ang.cos(),
    );
    let short_tip = Point::new(
        apex.x - short_len * half_ang.sin(),
        apex.y + short_len * half_ang.cos(),
    );
    let asym_drop = s.asymmetry as f32 * 14.0;
    let long_bot = Point::new(
        long_tip.x - blade_h * 0.30,
        long_tip.y + blade_h + asym_drop,
    );
    let short_bot = Point::new(short_tip.x + blade_h * 0.25, short_tip.y + blade_h * 0.90);
    let arch_mid = Point::new(
        apex.x + asym_drop * 0.5,
        apex.y + blade_h * 1.05 + (1.0 - s.arch_boss as f32 * 0.25) * 14.0,
    );
    let thick_px = (6.0 + 10.0 * s.wall_norm() as f32).clamp(5.0, 18.0);
    SlabGeom {
        apex,
        hole,
        long_tip,
        long_bot,
        short_tip,
        short_bot,
        arch_mid,
        thick_px,
    }
}

struct SpireDraw {
    outline: [Point; 5],
    base_mid: Point,
    mid: Point,
    tip: Point,
}

struct ClusterGeom {
    cx: f32,
    base_y: f32,
    base_rx: f32,
    base_h: f32,
    detune_px: f32,
    spires: Vec<SpireDraw>,
    tallest_tip: Point,
}

fn cluster_geom(bed: Rect, s: BlueprintShape5D, prisms: &[BlueprintPrism]) -> ClusterGeom {
    let cx = bed.x + bed.w * 0.50;
    let base_rx = (bed.w * (0.24 + 0.16 * s.scale_norm() as f32)).clamp(32.0, bed.w * 0.42);
    let base_h = (bed.h * (0.09 + 0.08 * s.wall_norm() as f32)).clamp(12.0, bed.h * 0.20);
    let base_y = bed.y + bed.h * 0.80 - base_h * 0.3;
    let detune_px = s.asymmetry as f32 * 12.0;

    let spread_scale = (0.72 + 0.50 * ((s.profile as f32 + 1.0) * 0.5)).clamp(0.45, 1.35);
    let splay_scale = (0.45 + 0.95 * ((s.arch_boss as f32 + 1.0) * 0.5)).clamp(0.25, 1.55);
    let max_spire_h = (bed.h * (0.48 + 0.20 * s.scale_norm() as f32)).clamp(42.0, bed.h * 0.68);

    let source: Vec<BlueprintPrism> = if prisms.is_empty() {
        default_cluster_prisms(s)
    } else {
        prisms.to_vec()
    };

    let mut spires = Vec::with_capacity(source.len().min(12));
    let mut tallest_tip = Point::new(cx, base_y - max_spire_h * 0.6);

    for (i, pr) in source.iter().take(12).enumerate() {
        let bx = cx + pr.pan.clamp(-0.9, 0.9) as f32 * base_rx * 0.78;
        let by = base_y + 2.0;
        let asym_mod = 1.0 + 0.14 * s.asymmetry as f32 * ((i as f32 * 2.1).sin());
        let len = (max_spire_h * pr.length_norm.clamp(0.22, 1.0) as f32 * spread_scale * asym_mod)
            .clamp(18.0, bed.h * 0.66);
        let half_w = (base_rx
            * pr.radius_norm.clamp(0.08, 0.32) as f32
            * (0.65 + 0.45 * s.wall_norm() as f32))
            .clamp(4.0, 16.0);
        let tilt = (pr.tilt_rad as f32 * splay_scale
            + 0.08 * s.asymmetry as f32 * ((i as f32 * 1.7).cos()))
        .clamp(-0.85, 0.85);
        let dir = (tilt.sin(), -tilt.cos());
        let perp = (tilt.cos(), tilt.sin());
        let shoulder = len * 0.82;
        let tip = Point::new(bx + dir.0 * len, by + dir.1 * len);
        let mid = Point::new(bx + dir.0 * (len * 0.55), by + dir.1 * (len * 0.55));
        let outline = [
            Point::new(bx - perp.0 * half_w, by - perp.1 * half_w),
            Point::new(
                bx + dir.0 * shoulder - perp.0 * half_w * 0.92,
                by + dir.1 * shoulder - perp.1 * half_w * 0.92,
            ),
            tip,
            Point::new(
                bx + dir.0 * shoulder + perp.0 * half_w * 0.92,
                by + dir.1 * shoulder + perp.1 * half_w * 0.92,
            ),
            Point::new(bx + perp.0 * half_w, by + perp.1 * half_w),
        ];
        if tip.y < tallest_tip.y {
            tallest_tip = tip;
        }
        spires.push(SpireDraw {
            outline,
            base_mid: Point::new(bx, by),
            mid,
            tip,
        });
    }

    ClusterGeom {
        cx,
        base_y,
        base_rx,
        base_h,
        detune_px,
        spires,
        tallest_tip,
    }
}

fn default_bell_samples(s: BlueprintShape5D) -> Vec<MeridianPoint> {
    let n = 32usize;
    let lip_r = 0.28 * s.scale;
    let h = 0.48 * s.scale * (1.0 + 0.12 * s.arch_boss);
    let base_w = 0.022 * s.wall_ratio * s.scale;
    (0..n)
        .map(|i| {
            let xi = i as f64 / (n - 1) as f64;
            let waist = 1.0 - 0.56 * xi.powf(0.75) + 0.14 * s.profile * (xi * PI).sin();
            let sb =
                1.0 + 0.35 * ((s.arch_boss + 1.0) * 0.5) * (-((xi - 0.14) / 0.10).powi(2)).exp();
            let r_out = (lip_r * waist).max(0.03);
            let thick = (base_w * (0.45 + 0.55 * (1.0 - xi)) * sb).clamp(0.004, r_out * 0.55);
            MeridianPoint {
                xi,
                r_out,
                r_in: (r_out - thick).max(0.004),
                z: xi * h,
            }
        })
        .collect()
}

fn default_cluster_prisms(s: BlueprintShape5D) -> Vec<BlueprintPrism> {
    let pans = [-0.72, -0.36, 0.0, 0.36, 0.72];
    let lens = [0.64, 0.86, 1.00, 0.80, 0.58];
    let rads = [0.16, 0.21, 0.24, 0.19, 0.15];
    let tilts = [-0.42, -0.18, 0.02, 0.22, 0.45];
    (0..5)
        .map(|i| BlueprintPrism {
            freq_hz: 440.0 + i as f64 * 165.0 * (1.0 + 0.1 * s.asymmetry),
            length_norm: lens[i],
            radius_norm: rads[i],
            tilt_rad: tilts[i],
            pan: pans[i],
        })
        .collect()
}
