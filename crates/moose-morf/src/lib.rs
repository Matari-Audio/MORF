#![forbid(unsafe_code)]
//! `moose-morf`: moose (VST3, CLAP, AU, AAX) plugin editors on MORF 2. [`PluginEditor`] is the
//! whole moose `Editor`, [`Params`] binds controls to moose params, [`kit`] holds the shared
//! widgets, [`testing`] the headless harness, and [`MorfEditor`] the window, renderer and GPU path.

#[cfg(all(
    not(target_arch = "wasm32"),
    panic = "abort",
    not(feature = "allow-panic-abort")
))]
compile_error!(
    "moose-morf requires panic=unwind for DAW host callback safety; enable allow-panic-abort to opt out"
);

/// Internal helper for forwarding standard [`morf::View`] methods across thin view wrappers.
macro_rules! delegate_view_methods {
    (direct $field:ident: $($m:ident),* $(,)?) => {
        $(crate::delegate_view_methods!(@emit $m direct () $field);)*
    };
    (wrapped $field:ident, $wrap:path, $slot:ident: $($m:ident),* $(,)?) => {
        $(crate::delegate_view_methods!(@emit $m wrapped ($wrap, $slot) $field);)*
    };
    (gated $field:ident, $cond:expr => $($m:ident : $fb:expr),* $(,)?) => {
        $(crate::delegate_view_methods!(@emit $m gated ($cond, $fb) $field);)*
    };
    (@apply direct () $this:ident $f:ident $m:ident ($($a:ident),*)) => { $this.$f.$m($($a),*) };
    (@apply wrapped ($w:path, $s:ident) $this:ident $f:ident $m:ident ($($a:ident),*)) => { $w(&$this.$s, || $this.$f.$m($($a),*)) };
    (@apply gated ($c:expr, $fb:expr) $this:ident $f:ident $m:ident ($($a:ident),*)) => { if ($c)($this) { $this.$f.$m($($a),*) } else { $fb } };
    (@emit wants_frame $m:ident $e:tt $f:ident) => { fn wants_frame(&self) -> bool { crate::delegate_view_methods!(@apply $m $e self $f wants_frame ()) } };
    (@emit after_frame $m:ident $e:tt $f:ident) => { fn after_frame(&mut self, ui: &mut morf::Ui) { crate::delegate_view_methods!(@apply $m $e self $f after_frame (ui)) } };
    (@emit cancel $m:ident $e:tt $f:ident) => { fn cancel(&mut self, ui: &mut morf::Ui) { crate::delegate_view_methods!(@apply $m $e self $f cancel (ui)) } };
    (@emit on_close_requested $m:ident $e:tt $f:ident) => { fn on_close_requested(&mut self) -> bool { crate::delegate_view_methods!(@apply $m $e self $f on_close_requested ()) } };
    (@emit host_bounds $m:ident $e:tt $f:ident) => { fn host_bounds(&self) -> Option<morf::HostBounds> { crate::delegate_view_methods!(@apply $m $e self $f host_bounds ()) } };
    (@emit user_scale_override $m:ident $e:tt $f:ident) => { fn user_scale_override(&self) -> Option<f32> { crate::delegate_view_methods!(@apply $m $e self $f user_scale_override ()) } };
    (@emit request_resize $m:ident $e:tt $f:ident) => { fn request_resize(&mut self, w: u32, h: u32) -> bool { crate::delegate_view_methods!(@apply $m $e self $f request_resize (w, h)) } };
    (@emit rescaled $m:ident $e:tt $f:ident) => { fn rescaled(&mut self, s: f64, l: (u32, u32)) { crate::delegate_view_methods!(@apply $m $e self $f rescaled (s, l)) } };
    (@emit viewport_changed $m:ident $e:tt $f:ident) => { fn viewport_changed(&mut self, vp: &morf::ViewportState) { crate::delegate_view_methods!(@apply $m $e self $f viewport_changed (vp)) } };
    (@emit claims_key $m:ident $e:tt $f:ident) => { fn claims_key(&self, k: &morf::Key, m: morf::Mods) -> bool { crate::delegate_view_methods!(@apply $m $e self $f claims_key (k, m)) } };
    (@emit still $m:ident $e:tt $f:ident) => { fn still(&self, ui: &morf::Ui) -> bool { crate::delegate_view_methods!(@apply $m $e self $f still (ui)) } };
    (@emit hover_only_on_target_change $m:ident $e:tt $f:ident) => { fn hover_only_on_target_change(&self, ui: &morf::Ui) -> bool { crate::delegate_view_methods!(@apply $m $e self $f hover_only_on_target_change (ui)) } };
    (@emit min_size $m:ident $e:tt $f:ident) => { fn min_size(&self) -> morf::Size { crate::delegate_view_methods!(@apply $m $e self $f min_size ()) } };
}
pub(crate) use delegate_view_methods;

pub mod diagnostics;
pub mod dock;
pub mod editor;
pub mod gpu_encode;
pub mod guard;
pub mod images;
pub mod kit;
pub mod plugin;
pub mod popup_window;
pub mod standalone;
pub mod testing;
pub(crate) mod ui_health;
pub mod update_prompt;
mod warm;

pub use diagnostics::{diagnostics_log_dir, gpu_forced_cpu, sentinel_dir};
pub use dock::{
    DEFAULT_DOCK_NAMESPACE, DEFAULT_DOCK_THICKNESS_PT, DockConfig, DockPersistState, DockPlacement,
    DockResizeDrag, DockSlot, EditorDock, EditorMode, dock_resize_edge, dock_resize_edge_id,
    dock_resize_handle, dock_return_to_host_id,
};
#[cfg(feature = "hot-reload")]
pub use editor::ShaderHotReloader;
pub use editor::{
    Bridge, ComputeAccess, ComputeBinding, ComputeBindingDesc, ComputeBindingKind,
    ComputeBufferDesc, ComputeBufferId, ComputeBufferUpload, ComputeCapability, ComputeDispatch,
    ComputeOp, ComputePipelineDesc, ComputePipelineId, ComputeReceipt, FallbackCounts,
    GpuActiveBackend, GpuComputeHandle, GpuInitStatus, ImageAtlasSlot, MorfEditor, ParamEdit,
    PresentConfig, TypedBridge,
};
pub use gpu_encode::{Fallback, GpuSceneEncoder};
pub use morf::{
    HostBounds, WINDOW_RESIZE_EDGE_THICKNESS, WINDOW_RESIZE_GRIP_SIZE, window_resize_grip,
    window_resize_grip_with_edges,
};
pub use morf_os::FloatingWindowRole;
pub use morf_os::native_window::{
    NativeButton, NativeCursor, NativeEvent, NativeKey, NativeMods, NativeWindow, ParentWindow,
    RawSurfaceHandle, WakeHandle, WindowError,
};
pub use morf_os::{
    Backdrop, DockEdge, DockOptions, OpenedWindow, Placement, PluginWindowEvent, UserIntent,
    WindowCaps, WindowId, WindowOpenOptions, WindowRefused, WindowRequest,
};
pub use plugin::{
    EditorBoundsHandle, EditorWindows, Param, Params, PluginEditor, PluginWindowManager,
    Transaction, WakeSlot, WakeToken, with_param_begin_observer,
};
pub use popup_window::{PopupWindowHost, PopupWindowSpec, supports_native_popups};
pub use standalone::{MorfStandaloneWindowHost, standalone_window_host};
pub use testing::crawl_editor;
pub use ui_health::{UiHealthModalSuspendGuard, suspend_ui_health_modal_wait};

/// Emits a sandboxed `#[test]` running the headless UI contract crawler against a plugin editor.
///
/// The closure must return `(PluginEditor, Arc<P>)` where `P: moose_params::Params`.
///
/// # Examples
/// ```ignore
/// moose_morf::ui_contract!(|| {
///     let params = std::sync::Arc::new(MyParams::default());
///     (build_plugin_editor(std::sync::Arc::clone(&params)), params)
/// });
/// ```
#[macro_export]
macro_rules! ui_contract {
    ($build:expr $(,)?) => {
        $crate::ui_contract!(ui_contract, $build);
    };
    ($name:ident, $build:expr $(,)?) => {
        #[test]
        fn $name() {
            $crate::testing::run_ui_contract_test(module_path!(), stringify!($name), $build);
        }
    };
}

use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

use morf_os::WakeFlag;

/// Minimum normalized parameter delta required to wake the UI.
const PARAM_EPSILON: f32 = 1e-6;

/// Stable host parameter identifier (VST3 `ParamID`, CLAP `clap_id`, AU `AudioUnitParameterID`).
pub type ParamId = u32;

/// Lock-free normalized `[0.0, 1.0]` parameter cell shared between audio and UI threads.
#[derive(Debug, Clone)]
pub struct AtomicParam {
    id: ParamId,
    bits: Arc<AtomicU32>,
}

impl AtomicParam {
    #[must_use]
    pub fn new(id: ParamId, initial: f32) -> Self {
        Self {
            id,
            bits: Arc::new(AtomicU32::new(sanitize_norm(initial).to_bits())),
        }
    }
    #[must_use]
    pub const fn id(&self) -> ParamId {
        self.id
    }
    /// Wait-free load safe on both real-time audio and UI threads.
    #[must_use]
    pub fn load(&self) -> f32 {
        f32::from_bits(self.bits.load(Ordering::Acquire))
    }

    /// Wait-free audio-thread update. Returns `true` and signals `wake` ONLY if the value moved.
    pub fn store_from_audio(&self, value: f32, wake: &WakeFlag) -> bool {
        if !value.is_finite() {
            return false;
        }
        let next = sanitize_norm(value);
        if (next - self.load()).abs() <= PARAM_EPSILON {
            return false;
        }
        self.bits.store(next.to_bits(), Ordering::Release);
        wake.signal();
        true
    }

    /// Wait-free UI-thread write for direct user gesture manipulation.
    pub fn store_from_ui(&self, value: f32) -> f32 {
        let next = sanitize_norm(value);
        self.bits.store(next.to_bits(), Ordering::Release);
        next
    }
}

fn sanitize_norm(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}
