#![forbid(unsafe_code)]

//! Factory presets for `morf-metaplugin`.

use moose_params::Params as MooseParams;

use crate::params::{FilterMode, MetapluginParams, MetapluginParamsParamId as P};

/// Static descriptor for one factory preset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FactoryPreset {
    pub name: &'static str,
    pub note: &'static str,
    pub gain_db: f64,
    pub drive: f64,
    pub mix: f64,
    pub cutoff_hz: f64,
    pub resonance: f64,
    pub mode: FilterMode,
    pub bypass: bool,
}

/// Three deterministic factory presets exercising distinct filter/saturation/UI configurations.
pub const FACTORY_PRESETS: [FactoryPreset; 3] = [
    FactoryPreset {
        name: "Clean Reference",
        note: "Clean Reference — transparent unity monitoring",
        gain_db: 0.0,
        drive: 0.0,
        mix: 1.0,
        cutoff_hz: 18_000.0,
        resonance: 0.10,
        mode: FilterMode::LowPass,
        bypass: false,
    },
    FactoryPreset {
        name: "Warm Saturation",
        note: "Warm Saturation — soft-clipping low-pass bus",
        gain_db: -2.0,
        drive: 0.65,
        mix: 0.80,
        cutoff_hz: 3_200.0,
        resonance: 0.45,
        mode: FilterMode::LowPass,
        bypass: false,
    },
    FactoryPreset {
        name: "Resonant Band",
        note: "Resonant Band — focused mid-band sweep",
        gain_db: -3.5,
        drive: 0.45,
        mix: 0.90,
        cutoff_hz: 1_100.0,
        resonance: 0.72,
        mode: FilterMode::BandPass,
        bypass: false,
    },
];

fn normalize_plain(params: &MetapluginParams, id: P, plain: f64) -> f64 {
    let raw_id: u32 = id.into();
    params
        .param_infos()
        .iter()
        .find(|info| info.id == raw_id)
        .map_or(0.0, |info| info.range.normalize(plain))
}

/// Apply a factory preset directly to a [`MetapluginParams`] store (used in headless tests and state setup).
pub fn apply_preset_direct(
    params: &MetapluginParams,
    index: usize,
) -> Option<&'static FactoryPreset> {
    let preset = FACTORY_PRESETS.get(index)?;
    params.set_normalized(
        P::GainDb.into(),
        normalize_plain(params, P::GainDb, preset.gain_db),
    );
    params.set_normalized(
        P::Drive.into(),
        normalize_plain(params, P::Drive, preset.drive),
    );
    params.set_normalized(P::Mix.into(), normalize_plain(params, P::Mix, preset.mix));
    params.set_normalized(
        P::CutoffHz.into(),
        normalize_plain(params, P::CutoffHz, preset.cutoff_hz),
    );
    params.set_normalized(
        P::Resonance.into(),
        normalize_plain(params, P::Resonance, preset.resonance),
    );
    params.set_normalized(
        P::Mode.into(),
        normalize_plain(params, P::Mode, f64::from(preset.mode as u32)),
    );
    params.set_normalized(P::Bypass.into(), if preset.bypass { 1.0 } else { 0.0 });
    params.preset_index.store(index as u32);
    params.set_note_text(preset.note);
    Some(preset)
}

/// Apply a factory preset through [`moose_morf::Params`] so host automation receives clean parameter edits.
pub fn apply_preset_from_ui(
    ui_params: &mut moose_morf::Params<P>,
    shared: &MetapluginParams,
    index: usize,
) -> Option<&'static FactoryPreset> {
    let preset = FACTORY_PRESETS.get(index)?;
    ui_params.set(
        P::GainDb,
        normalize_plain(shared, P::GainDb, preset.gain_db),
    );
    ui_params.set(P::Drive, normalize_plain(shared, P::Drive, preset.drive));
    ui_params.set(P::Mix, normalize_plain(shared, P::Mix, preset.mix));
    ui_params.set(
        P::CutoffHz,
        normalize_plain(shared, P::CutoffHz, preset.cutoff_hz),
    );
    ui_params.set(
        P::Resonance,
        normalize_plain(shared, P::Resonance, preset.resonance),
    );
    ui_params.set(
        P::Mode,
        normalize_plain(shared, P::Mode, f64::from(preset.mode as u32)),
    );
    ui_params.set(P::Bypass, if preset.bypass { 1.0 } else { 0.0 });
    shared.preset_index.store(index as u32);
    shared.set_note_text(preset.note);
    Some(preset)
}
