//! Public kitchen-sink MORF 2 + Moose audio plugin stress fixture (`com.matariaudio.morf-metaplugin`).
//!
//! Exports CLAP, VST3, and (on macOS) AUv2 via `moose::plugin!` and pairs a 100% RT-safe,
//! allocation-free stereo DSP processor with a full MORF 2 [`ui::MetapluginView`] editor.

pub mod dsp;
pub mod params;
pub mod presets;
mod text_input;
pub mod ui;

use std::sync::Arc;

use moose::prelude::*;

pub use dsp::{MetapluginProcessor, sanitize_sample};
pub use params::{
    DEFAULT_NOTE_TEXT, FilterMode, MetapluginParams, MetapluginParamsParamId, WAVEFORM_POINTS,
};
pub use presets::{FACTORY_PRESETS, FactoryPreset, apply_preset_direct, apply_preset_from_ui};
pub use ui::{
    ContractProbe, ContractSnapshot, DEFAULT_EDITOR_SIZE, MAX_EDITOR_SIZE, MIN_EDITOR_SIZE,
    MetapluginView, latest_contract_snapshot,
};

/// Moose plugin descriptor for `MORF Metaplugin`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Metaplugin;

impl Plugin for Metaplugin {
    type Shared = MetapluginParams;
    type MainThread = ();
    type Processor = MetapluginProcessor;

    fn main_thread(_shared: &Arc<MetapluginParams>) {}

    fn activate(
        shared: &MetapluginParams,
        config: &AudioConfig,
        _cx: &InitContext,
    ) -> Result<MetapluginProcessor, PreparationError> {
        Ok(MetapluginProcessor::new(shared, config.sample_rate))
    }

    fn reset(processor: &mut MetapluginProcessor, shared: &MetapluginParams) {
        processor.reset(shared);
    }

    fn process(
        processor: &mut MetapluginProcessor,
        shared: &MetapluginParams,
        buffer: &mut AudioBuffer,
        events: &EventList,
        context: &mut ProcessContext,
    ) -> ProcessStatus {
        processor.process_block(shared, buffer, events, context)
    }

    fn state_changed(processor: &mut MetapluginProcessor, shared: &MetapluginParams) {
        processor.reset(shared);
    }

    fn editor(shared: Arc<MetapluginParams>) -> Box<dyn moose_core::editor::Editor> {
        Box::new(MetapluginView::plugin_editor(shared))
    }
}

#[allow(unsafe_code, missing_debug_implementations, unreachable_pub)]
mod plugin_exports {
    use moose::prelude::*;

    use super::{Metaplugin, MetapluginParams};

    moose::plugin! {
        plugin: Metaplugin,
        params: MetapluginParams,
    }

    /// Read-only C-ABI inspection hook returning the latest live editor's contract snapshot as
    /// compact UTF-8 JSON.
    ///
    /// - If `out_buf` is null or `cap == 0`, returns the required byte length without writing.
    /// - Otherwise copies `min(json.len(), cap)` bytes into `out_buf` (NUL-terminating when
    ///   `written < cap`) and returns the number of JSON bytes written.
    /// - Returns `0` if no editor frame has published a snapshot yet.
    ///
    /// # Safety
    /// If `out_buf` is non-null and `cap > 0`, `out_buf` must point to at least `cap` writable
    /// bytes valid for the duration of this call.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn morf_metaplugin_contract_snapshot(
        out_buf: *mut u8,
        cap: usize,
    ) -> usize {
        std::panic::catch_unwind(|| {
            let Some(snap) = super::latest_contract_snapshot() else {
                return 0;
            };
            let json = snap.to_contract_json();
            let bytes = json.as_bytes();
            if out_buf.is_null() || cap == 0 {
                return bytes.len();
            }
            let n = bytes.len().min(cap);
            // SAFETY: Caller upholds that non-null `out_buf` has at least `cap >= n` writable
            // bytes; `bytes` lives inside a local `String` and cannot overlap `out_buf`.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf, n);
                if n < cap {
                    *out_buf.add(n) = 0;
                }
            }
            n
        })
        .unwrap_or(0)
    }
}

pub use plugin_exports::PluginShell;

moose::enable_rt_paranoid!();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_info_is_valid_and_matches_public_id() {
        moose_test::assert_valid_info::<PluginShell>();
        let info = <PluginShell as moose_core::plugin::PluginRuntime>::info();
        assert_eq!(info.clap_id, "com.matariaudio.morf-metaplugin");
        assert!(info.accepts_midi_in, "metaplugin must accept MIDI input");
    }

    #[test]
    fn process_is_realtime_clean() {
        use moose_test::{InputSource, assert_realtime_clean, driver};
        use std::time::Duration;

        assert_realtime_clean(|| {
            driver!(PluginShell)
                .duration(Duration::from_millis(40))
                .input(InputSource::Constant(0.25))
                .script(|s| {
                    s.set_param(MetapluginParamsParamId::GainDb, 0.85);
                    s.set_param(MetapluginParamsParamId::Drive, 0.7);
                    s.set_param(MetapluginParamsParamId::CutoffHz, 0.35);
                    s.wait_ms(15);
                    s.set_param(MetapluginParamsParamId::Mode, 0.5);
                    s.set_param(MetapluginParamsParamId::Bypass, 1.0);
                    s.wait_ms(10);
                    s.set_param(MetapluginParamsParamId::Bypass, 0.0);
                    s.wait_ms(15);
                })
                .run()
        });
    }
}
