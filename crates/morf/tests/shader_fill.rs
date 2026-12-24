//! `El::shader` paints a `PaintCmd::Shader` in place of the element's fill. A shader that reads time keeps the
//! frame animating and gets the frame clock; one that does not stays idle with time 0.

use morf::prelude::*;
use morf::raw::*;
use morf::{Look, ShaderDesc, ShaderFill, ShaderInput, ShaderParams};

fn red(_: &ShaderInput<'_>, p: &[f32]) -> [f32; 4] {
    [p[0], 0.0, 0.0, p[0]]
}

struct Level {
    level: f32,
}
impl ShaderParams for Level {
    const FIELDS: &'static [morf::ParamField] = &[morf::ParamField {
        name: "level",
        offset: 0,
        len: 1,
    }];
    const LEN: usize = 1;
    fn pack(&self, out: &mut Vec<f32>) {
        out.push(self.level);
    }
}

static STILL: ShaderFill<Level> = ShaderFill::new(ShaderDesc {
    name: "still",
    id: 1,
    spirv: &[],
    msl: "",
    hlsl: "",
    cpu: red,
    params: Level::FIELDS,
    reads_time: false,
    reads_pointer: false,
    extended: false,
    source_path: None,
});
static PULSE: ShaderFill<Level> = ShaderFill::new(ShaderDesc {
    name: "pulse",
    id: 2,
    spirv: &[],
    msl: "",
    hlsl: "",
    cpu: red,
    params: Level::FIELDS,
    reads_time: true,
    reads_pointer: false,
    extended: false,
    source_path: None,
});

#[test]
fn el_shader_paints_a_shader_command() {
    for (fill, animated) in [(&STILL, false), (&PULSE, true)] {
        let mut ui = Ui::new(Look::StudioDark);
        let vp = Size::new(120.0, 80.0);
        let tree = || {
            block(100.0, 50.0)
                .fill(Role::Raised)
                .radius(6.0)
                .shader(fill, Level { level: 0.5 })
        };
        let _ = ui
            .frame(tree(), Some(vp), Input::default(), 0.25)
            .expect("frame");
        let frame = ui
            .frame(tree(), Some(vp), Input::default(), 0.25)
            .expect("frame");
        let shaders: Vec<_> = frame
            .scene
            .commands
            .iter()
            .filter_map(|c| match c {
                PaintCmd::Shader {
                    rect,
                    radii,
                    shader,
                    params,
                    time,
                    ..
                } => Some((rect.w, radii[0], shader.id, params.clone(), *time)),
                _ => None,
            })
            .collect();
        let want_time = if animated { 0.5 } else { 0.0 };
        assert_eq!(
            shaders,
            [(100.0, 6.0, fill.desc.id, vec![0.5], want_time)],
            "{}: one shader command",
            fill.desc.name
        );
        assert!(
            !frame
                .scene
                .commands
                .iter()
                .any(|c| matches!(c, PaintCmd::Quad { fill: Some(_), .. })),
            "{}: the shader replaces the fill",
            fill.desc.name
        );
        assert_eq!(
            frame.animating, animated,
            "{}: animating follows reads_time",
            fill.desc.name
        );
    }
}
