//! Per-device (`MTLDevice::registryID`) shared Metal registry and pipeline cache primitives.
//!
//! All cache keys, content-hashing, weak-reference registry semantics, and pipeline store
//! deduplication live here in pure, platform-independent Rust so they are exhaustively
//! unit-tested on Linux hosts as well as macOS.

#![forbid(unsafe_code)]

use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use morf_hal_core::BlendMode;

/// Process-local (per-DLL) reference-counted registry keyed by `MTLDevice::registryID()`.
///
/// Keying by physical device registry ID guarantees that multi-GPU macOS systems (integrated,
/// discrete, or eGPU) never mix `MTLDevice`-bound libraries, pipelines, samplers, or queues,
/// while weak references ensure closing the last editor for a given GPU cleanly releases all
/// retained Metal objects.
#[derive(Debug)]
pub struct SharedMetalRegistry<T> {
    slots: Mutex<HashMap<u64, Weak<T>>>,
    epoch: AtomicU64,
}

impl<T> Default for SharedMetalRegistry<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> SharedMetalRegistry<T> {
    /// Creates an empty per-device registry with `epoch() == 0`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
            epoch: AtomicU64::new(0),
        }
    }

    /// Acquires the live shared context for `registry_id` or initializes a new one under the lock.
    pub fn acquire<E>(
        &self,
        registry_id: u64,
        init: impl FnOnce() -> Result<T, E>,
    ) -> Result<Arc<T>, E> {
        self.acquire_if(registry_id, |_| true, init)
    }

    /// Acquires the live shared context for `registry_id` if `reuse(&existing)` returns `true`,
    /// otherwise runs `init`, replaces the slot's weak reference, and increments [`Self::epoch`].
    pub fn acquire_if<E>(
        &self,
        registry_id: u64,
        reuse: impl FnOnce(&T) -> bool,
        init: impl FnOnce() -> Result<T, E>,
    ) -> Result<Arc<T>, E> {
        let mut map = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = map.get(&registry_id).and_then(Weak::upgrade)
            && reuse(&existing)
        {
            return Ok(existing);
        }
        let created = Arc::new(init()?);
        map.insert(registry_id, Arc::downgrade(&created));
        self.epoch.fetch_add(1, Ordering::AcqRel);
        Ok(created)
    }

    /// Evicts `handle` from `registry_id` (e.g. after device loss) without affecting other devices
    /// or newer epochs for the same `registry_id`.
    pub fn invalidate(&self, registry_id: u64, handle: &Arc<T>) {
        let mut map = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let target = Arc::downgrade(handle);
        if map
            .get(&registry_id)
            .is_some_and(|weak| weak.ptr_eq(&target))
        {
            map.remove(&registry_id);
        }
        map.retain(|_, weak| weak.strong_count() > 0);
    }

    /// Strong reference count of the live shared context for `registry_id` (`0` if none).
    #[must_use]
    pub fn live_count(&self, registry_id: u64) -> usize {
        let map = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&registry_id).map_or(0, Weak::strong_count)
    }

    /// Number of distinct `registry_id` entries currently backed by at least one live `Arc<T>`.
    #[must_use]
    pub fn live_device_count(&self) -> usize {
        let map = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        map.values().filter(|w| w.strong_count() > 0).count()
    }

    /// Total number of weak slot entries currently stored in the map (including expired entries
    /// not yet pruned by a subsequent `acquire` or `invalidate`).
    #[must_use]
    pub fn tracked_slot_count(&self) -> usize {
        self.slots.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Monotonically increasing count of shared contexts created across all devices.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }
}

/// 128-bit content hash (+ byte length) for custom shader sources.
///
/// Keying shared shader libraries and pipelines by source content hash rather than a
/// per-editor numeric shader ID prevents collisions across independent editors sharing
/// the same `MTLDevice` while deduplicating identical shaders across all open instances.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShaderContentHash {
    hi: u64,
    lo: u64,
    len: usize,
}

impl ShaderContentHash {
    /// Computes a deterministic 128-bit content hash of `source`.
    #[must_use]
    pub fn of_source(source: &str) -> Self {
        let bytes = source.as_bytes();
        let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
        let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
        for (idx, &b) in bytes.iter().enumerate() {
            h1 ^= u64::from(b);
            h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);
            h2 ^= u64::from(b).wrapping_add((idx as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
            h2 = h2.rotate_left(13).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        }
        // Final avalanche mix on both lanes.
        h1 ^= h1 >> 33;
        h1 = h1.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h1 ^= h1 >> 33;
        h2 ^= h2 >> 30;
        h2 = h2.wrapping_mul(0x94d0_49bb_1331_11eb);
        h2 ^= h2 >> 31;
        Self {
            hi: h1,
            lo: h2,
            len: bytes.len(),
        }
    }
}

/// Cache key for specialized built-in quad render pipelines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct QuadPipeKey {
    pub pixel_format: u64,
    pub spec: u32,
    pub sample_count: u32,
}

/// Cache key for specialized built-in stroke render pipelines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StrokePipeKey {
    pub pixel_format: u64,
    pub spec: u32,
    pub sample_count: u32,
}

/// Cache key for custom or non-default-blend quad render pipelines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlendedPipeCacheKey {
    pub shader: Option<ShaderContentHash>,
    pub pixel_format: u64,
    pub blend: BlendMode,
    pub uncovered: bool,
    pub clip: bool,
    pub sample_count: u32,
}

/// Cache key for custom fullscreen effect render pipelines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectPipeCacheKey {
    pub shader: ShaderContentHash,
    pub pixel_format: u64,
}

/// Cache key for compute pipelines shared across editors on the same `MTLDevice`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ComputePipeCacheKey {
    pub shader: ShaderContentHash,
    pub entry_point: String,
}

/// Per-`MTLDevice` immutable library & pipeline cache shared across all open editors.
///
/// Parameterized over backend handle types so both the macOS `objc2-metal` handles and
/// Linux unit-test fakes exercise the exact same key/deduplication logic.
#[derive(Debug)]
pub struct SharedPipelineStore<Lib, Fn, RenderPso, ComputePso> {
    pub quad_lib: Option<(Lib, Fn)>,
    pub post_lib: Option<(Lib, Fn, Fn)>,
    pub stroke_lib: Option<(Lib, Fn)>,
    pub quad_pipes: HashMap<QuadPipeKey, RenderPso>,
    pub stroke_pipes: HashMap<StrokePipeKey, RenderPso>,
    pub stroke_cov_pipe: Option<RenderPso>,
    pub glyph_bake_pipe: Option<RenderPso>,
    pub post_pipes: [Option<RenderPso>; 3],
    pub present_pipes: HashMap<u64, RenderPso>,
    pub custom_fill_libs: HashMap<ShaderContentHash, (Lib, Fn)>,
    pub blended_pipes: HashMap<BlendedPipeCacheKey, RenderPso>,
    pub effect_pipes: HashMap<EffectPipeCacheKey, (Lib, RenderPso)>,
    pub compute_pipes: HashMap<ComputePipeCacheKey, (Lib, ComputePso)>,
}

impl<Lib, Fn, RenderPso, ComputePso> Default
    for SharedPipelineStore<Lib, Fn, RenderPso, ComputePso>
{
    fn default() -> Self {
        Self::new()
    }
}

impl<Lib, Fn, RenderPso, ComputePso> SharedPipelineStore<Lib, Fn, RenderPso, ComputePso> {
    /// Creates an empty pipeline store (zero eager compilation).
    #[must_use]
    pub fn new() -> Self {
        Self {
            quad_lib: None,
            post_lib: None,
            stroke_lib: None,
            quad_pipes: HashMap::new(),
            stroke_pipes: HashMap::new(),
            stroke_cov_pipe: None,
            glyph_bake_pipe: None,
            post_pipes: [None, None, None],
            present_pipes: HashMap::new(),
            custom_fill_libs: HashMap::new(),
            blended_pipes: HashMap::new(),
            effect_pipes: HashMap::new(),
            compute_pipes: HashMap::new(),
        }
    }

    /// Total number of compiled render and compute pipelines currently cached.
    #[must_use]
    pub fn compiled_pipeline_count(&self) -> usize {
        self.quad_pipes.len()
            + self.stroke_pipes.len()
            + usize::from(self.stroke_cov_pipe.is_some())
            + usize::from(self.glyph_bake_pipe.is_some())
            + self.post_pipes.iter().filter(|p| p.is_some()).count()
            + self.present_pipes.len()
            + self.blended_pipes.len()
            + self.effect_pipes.len()
            + self.compute_pipes.len()
    }

    /// Looks up or compiles a quad render pipeline.
    pub fn get_or_insert_quad<E>(
        &mut self,
        key: QuadPipeKey,
        build: impl FnOnce(&mut Self) -> Result<RenderPso, E>,
    ) -> Result<RenderPso, E>
    where
        RenderPso: Clone,
    {
        if let Some(pso) = self.quad_pipes.get(&key) {
            return Ok(pso.clone());
        }
        let pso = build(self)?;
        self.quad_pipes.insert(key, pso.clone());
        Ok(pso)
    }

    /// Looks up or compiles a stroke render pipeline.
    pub fn get_or_insert_stroke<E>(
        &mut self,
        key: StrokePipeKey,
        build: impl FnOnce(&mut Self) -> Result<RenderPso, E>,
    ) -> Result<RenderPso, E>
    where
        RenderPso: Clone,
    {
        if let Some(pso) = self.stroke_pipes.get(&key) {
            return Ok(pso.clone());
        }
        let pso = build(self)?;
        self.stroke_pipes.insert(key, pso.clone());
        Ok(pso)
    }

    /// Looks up or compiles a present render pipeline for `pixel_format`.
    pub fn get_or_insert_present<E>(
        &mut self,
        pixel_format: u64,
        build: impl FnOnce(&mut Self) -> Result<RenderPso, E>,
    ) -> Result<RenderPso, E>
    where
        RenderPso: Clone,
    {
        if let Some(pso) = self.present_pipes.get(&pixel_format) {
            return Ok(pso.clone());
        }
        let pso = build(self)?;
        self.present_pipes.insert(pixel_format, pso.clone());
        Ok(pso)
    }

    /// Looks up or compiles a custom fill shader library + fragment entry function by content hash.
    pub fn get_or_insert_custom_fill_lib<E>(
        &mut self,
        hash: ShaderContentHash,
        build: impl FnOnce() -> Result<(Lib, Fn), E>,
    ) -> Result<Fn, E>
    where
        Fn: Clone,
    {
        if let Some((_, func)) = self.custom_fill_libs.get(&hash) {
            return Ok(func.clone());
        }
        let (lib, func) = build()?;
        let ret = func.clone();
        self.custom_fill_libs.insert(hash, (lib, func));
        Ok(ret)
    }

    /// Looks up or compiles a blended/custom quad render pipeline.
    pub fn get_or_insert_blended<E>(
        &mut self,
        key: BlendedPipeCacheKey,
        build: impl FnOnce(&mut Self) -> Result<RenderPso, E>,
    ) -> Result<RenderPso, E>
    where
        RenderPso: Clone,
    {
        if let Some(pso) = self.blended_pipes.get(&key) {
            return Ok(pso.clone());
        }
        let pso = build(self)?;
        self.blended_pipes.insert(key, pso.clone());
        Ok(pso)
    }

    /// Looks up or compiles a custom fullscreen effect library + render pipeline.
    pub fn get_or_insert_effect<E>(
        &mut self,
        key: EffectPipeCacheKey,
        build: impl FnOnce(&mut Self) -> Result<(Lib, RenderPso), E>,
    ) -> Result<RenderPso, E>
    where
        RenderPso: Clone,
    {
        if let Some((_, pso)) = self.effect_pipes.get(&key) {
            return Ok(pso.clone());
        }
        let (lib, pso) = build(self)?;
        let ret = pso.clone();
        self.effect_pipes.insert(key, (lib, pso));
        Ok(ret)
    }

    /// Looks up or compiles a compute library + pipeline state by `(content_hash, entry_point)`.
    pub fn get_or_insert_compute<E>(
        &mut self,
        key: ComputePipeCacheKey,
        build: impl FnOnce() -> Result<(Lib, ComputePso), E>,
    ) -> Result<ComputePso, E>
    where
        ComputePso: Clone,
    {
        if let Some((_, pso)) = self.compute_pipes.get(&key) {
            return Ok(pso.clone());
        }
        let (lib, pso) = build()?;
        let ret = pso.clone();
        self.compute_pipes.insert(key, (lib, pso));
        Ok(ret)
    }

    /// Releases every cached library and pipeline object.
    pub fn clear(&mut self) {
        self.quad_lib = None;
        self.post_lib = None;
        self.stroke_lib = None;
        self.quad_pipes.clear();
        self.stroke_pipes.clear();
        self.stroke_cov_pipe = None;
        self.glyph_bake_pipe = None;
        self.post_pipes = [None, None, None];
        self.present_pipes.clear();
        self.custom_fill_libs.clear();
        self.blended_pipes.clear();
        self.effect_pipes.clear();
        self.compute_pipes.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::AtomicUsize;

    #[derive(Clone, Debug)]
    struct MockResource {
        id: usize,
        drops: Arc<AtomicUsize>,
    }

    #[derive(Debug)]
    struct TrackedHandle {
        inner: Arc<MockResource>,
    }

    impl Clone for TrackedHandle {
        fn clone(&self) -> Self {
            Self {
                inner: Arc::clone(&self.inner),
            }
        }
    }

    impl Drop for MockResource {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct MockSharedDevice {
        registry_id: u64,
        pipelines:
            Mutex<SharedPipelineStore<TrackedHandle, TrackedHandle, TrackedHandle, TrackedHandle>>,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for MockSharedDevice {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn make_handle(next_id: &AtomicUsize, drops: &Arc<AtomicUsize>) -> TrackedHandle {
        TrackedHandle {
            inner: Arc::new(MockResource {
                id: next_id.fetch_add(1, Ordering::SeqCst),
                drops: Arc::clone(drops),
            }),
        }
    }

    #[test]
    fn shared_metal_registry_isolates_devices_deduplicates_sessions_and_evicts_on_last_drop() {
        let reg: SharedMetalRegistry<MockSharedDevice> = SharedMetalRegistry::new();
        let dev_drops = Arc::new(AtomicUsize::new(0));
        let pso_drops = Arc::new(AtomicUsize::new(0));
        let dev_inits = AtomicUsize::new(0);
        let pso_compiles = AtomicUsize::new(0);

        const INTEGRATED_ID: u64 = 0x1000_0001;
        const EGPU_ID: u64 = 0x2000_0002;

        // 16 logical editor sessions on the integrated GPU share ONE SharedMetal context.
        let mut integrated_sessions = Vec::new();
        for _ in 0..16 {
            let ctx = reg
                .acquire::<()>(INTEGRATED_ID, || {
                    dev_inits.fetch_add(1, Ordering::SeqCst);
                    Ok(MockSharedDevice {
                        registry_id: INTEGRATED_ID,
                        pipelines: Mutex::new(SharedPipelineStore::new()),
                        drops: Arc::clone(&dev_drops),
                    })
                })
                .expect("acquire integrated");
            integrated_sessions.push(ctx);
        }
        assert_eq!(dev_inits.load(Ordering::SeqCst), 1);
        assert_eq!(reg.live_count(INTEGRATED_ID), 16);
        assert_eq!(reg.live_device_count(), 1);
        assert_eq!(reg.epoch(), 1);
        for s in &integrated_sessions[1..] {
            assert!(Arc::ptr_eq(&integrated_sessions[0], s));
        }

        // All 16 sessions request identical built-in, custom fill, effect, and compute pipelines:
        // each unique pipeline compiles ONCE across all 16 sessions.
        let quad_key = QuadPipeKey {
            pixel_format: 81, // BGRA8Unorm_sRGB
            spec: 3,
            sample_count: 1,
        };
        let fill_src = "fragment float4 fs_main() { return float4(1.0); }";
        let fill_hash = ShaderContentHash::of_source(fill_src);
        let blended_key = BlendedPipeCacheKey {
            shader: Some(fill_hash),
            pixel_format: 115, // RGBA16Float
            blend: BlendMode::Screen,
            uncovered: false,
            clip: false,
            sample_count: 1,
        };
        let effect_key = EffectPipeCacheKey {
            shader: ShaderContentHash::of_source(
                "fragment float4 effect_fs() { return float4(0.5); }",
            ),
            pixel_format: 115,
        };
        let compute_key = ComputePipeCacheKey {
            shader: ShaderContentHash::of_source("kernel void cs_main() {}"),
            entry_point: String::from("cs_main"),
        };

        let mut first_quad_id = None;
        let mut first_compute_id = None;
        for s in &integrated_sessions {
            let mut store = s.pipelines.lock().expect("lock");
            let q = store
                .get_or_insert_quad::<()>(quad_key, |_| Ok(make_handle(&pso_compiles, &pso_drops)))
                .expect("quad");
            let p = store
                .get_or_insert_present::<()>(81, |_| Ok(make_handle(&pso_compiles, &pso_drops)))
                .expect("present");
            let b = store
                .get_or_insert_blended::<()>(blended_key, |_| {
                    Ok(make_handle(&pso_compiles, &pso_drops))
                })
                .expect("blended");
            let e = store
                .get_or_insert_effect::<()>(effect_key, |_| {
                    Ok((
                        make_handle(&pso_compiles, &pso_drops),
                        make_handle(&pso_compiles, &pso_drops),
                    ))
                })
                .expect("effect");
            let c = store
                .get_or_insert_compute::<()>(compute_key.clone(), || {
                    Ok((
                        make_handle(&pso_compiles, &pso_drops),
                        make_handle(&pso_compiles, &pso_drops),
                    ))
                })
                .expect("compute");
            if let Some(prev) = first_quad_id {
                assert_eq!(q.inner.id, prev);
            } else {
                first_quad_id = Some(q.inner.id);
            }
            if let Some(prev) = first_compute_id {
                assert_eq!(c.inner.id, prev);
            } else {
                first_compute_id = Some(c.inner.id);
            }
            assert!(Arc::ptr_eq(&p.inner, &store.present_pipes[&81].inner));
            assert!(Arc::ptr_eq(
                &b.inner,
                &store.blended_pipes[&blended_key].inner
            ));
            assert!(Arc::ptr_eq(
                &e.inner,
                &store.effect_pipes[&effect_key].1.inner
            ));
        }
        // 1 quad + 1 present + 1 blended + (1 effect lib + 1 effect pso) + (1 compute lib + 1 compute pso) = 7 handles created ONCE.
        assert_eq!(pso_compiles.load(Ordering::SeqCst), 7);
        assert_eq!(
            integrated_sessions[0]
                .pipelines
                .lock()
                .expect("lock")
                .compiled_pipeline_count(),
            5
        );

        // An eGPU device with a different registryID gets an isolated SharedMetal context and
        // NEVER shares pipelines with the integrated GPU.
        let egpu = reg
            .acquire::<()>(EGPU_ID, || {
                dev_inits.fetch_add(1, Ordering::SeqCst);
                Ok(MockSharedDevice {
                    registry_id: EGPU_ID,
                    pipelines: Mutex::new(SharedPipelineStore::new()),
                    drops: Arc::clone(&dev_drops),
                })
            })
            .expect("acquire egpu");
        assert_eq!(dev_inits.load(Ordering::SeqCst), 2);
        assert_eq!(egpu.registry_id, EGPU_ID);
        assert!(!Arc::ptr_eq(&integrated_sessions[0], &egpu));
        assert_eq!(reg.live_device_count(), 2);
        assert_eq!(
            egpu.pipelines
                .lock()
                .expect("lock")
                .compiled_pipeline_count(),
            0,
            "different registryID must not reuse another device's pipelines"
        );

        // Invalidating the integrated device does NOT evict the eGPU device.
        reg.invalidate(INTEGRATED_ID, &integrated_sessions[0]);
        assert_eq!(reg.live_count(INTEGRATED_ID), 0);
        assert_eq!(reg.live_count(EGPU_ID), 1);
        assert_eq!(dev_drops.load(Ordering::SeqCst), 0);

        // Dropping all 16 integrated sessions releases the device AND every cached pipeline/library.
        drop(integrated_sessions);
        assert_eq!(dev_drops.load(Ordering::SeqCst), 1);
        assert_eq!(pso_drops.load(Ordering::SeqCst), 7);

        // Dropping the last eGPU session releases it and empties the live weak count cleanly.
        drop(egpu);
        assert_eq!(dev_drops.load(Ordering::SeqCst), 2);
        assert_eq!(reg.live_count(EGPU_ID), 0);
        assert_eq!(reg.live_device_count(), 0);
    }

    #[test]
    fn shared_metal_registry_prunes_dead_weak_entries_on_acquire_and_invalidate() {
        let reg: SharedMetalRegistry<u64> = SharedMetalRegistry::new();
        let a = reg.acquire::<()>(0xA, || Ok(0xA)).expect("a");
        let b = reg.acquire::<()>(0xB, || Ok(0xB)).expect("b");
        let c = reg.acquire::<()>(0xC, || Ok(0xC)).expect("c");
        assert_eq!(reg.tracked_slot_count(), 3);
        assert_eq!(reg.live_device_count(), 3);

        // Drop `a` and `b`: strong counts hit 0, leaving 2 dead weak entries until next acquire.
        drop(a);
        drop(b);
        assert_eq!(reg.live_device_count(), 1);
        assert_eq!(reg.tracked_slot_count(), 3);

        // Acquiring a new device `0xD` prunes dead weak entries `0xA` and `0xB` from the map.
        let d = reg.acquire::<()>(0xD, || Ok(0xD)).expect("d");
        assert_eq!(reg.live_device_count(), 2);
        assert_eq!(
            reg.tracked_slot_count(),
            2,
            "dead weak entries must be pruned on acquire"
        );

        // Drop `c` and invalidate `d`: both `d` and dead weak entry `c` are evicted completely.
        drop(c);
        reg.invalidate(0xD, &d);
        assert_eq!(reg.live_device_count(), 0);
        assert_eq!(
            reg.tracked_slot_count(),
            0,
            "dead weak entries must also be pruned on invalidate"
        );
        drop(d);
    }

    #[test]
    fn pipeline_cache_keys_discriminate_format_blend_msaa_and_shader_content() {
        let mut store: SharedPipelineStore<usize, usize, usize, usize> = SharedPipelineStore::new();
        let mut next = 1usize;

        let h_a = ShaderContentHash::of_source("fragment float4 fs_main() { return float4(1.0); }");
        let h_b = ShaderContentHash::of_source("fragment float4 fs_main() { return float4(0.5); }");
        assert_ne!(h_a, h_b);
        assert_eq!(
            h_a,
            ShaderContentHash::of_source("fragment float4 fs_main() { return float4(1.0); }")
        );

        let k_bgra = QuadPipeKey {
            pixel_format: 81,
            spec: 1,
            sample_count: 1,
        };
        let k_rgba16 = QuadPipeKey {
            pixel_format: 115,
            spec: 1,
            sample_count: 1,
        };
        let k_msaa4 = QuadPipeKey {
            pixel_format: 115,
            spec: 1,
            sample_count: 4,
        };
        let p1 = store
            .get_or_insert_quad::<()>(k_bgra, |_| {
                next += 1;
                Ok(next)
            })
            .expect("bgra");
        let p2 = store
            .get_or_insert_quad::<()>(k_rgba16, |_| {
                next += 1;
                Ok(next)
            })
            .expect("rgba16");
        let p3 = store
            .get_or_insert_quad::<()>(k_msaa4, |_| {
                next += 1;
                Ok(next)
            })
            .expect("msaa4");
        assert_ne!(p1, p2);
        assert_ne!(p2, p3);
        assert_eq!(
            store
                .get_or_insert_quad::<()>(k_bgra, |_| panic!("must hit cache"))
                .expect("cached"),
            p1
        );

        let b_a = BlendedPipeCacheKey {
            shader: Some(h_a),
            pixel_format: 115,
            blend: BlendMode::SrcOver,
            uncovered: false,
            clip: false,
            sample_count: 1,
        };
        let b_b = BlendedPipeCacheKey {
            shader: Some(h_b),
            ..b_a
        };
        let b_add = BlendedPipeCacheKey {
            blend: BlendMode::Add,
            ..b_a
        };
        let pb1 = store
            .get_or_insert_blended::<()>(b_a, |_| {
                next += 1;
                Ok(next)
            })
            .expect("a");
        let pb2 = store
            .get_or_insert_blended::<()>(b_b, |_| {
                next += 1;
                Ok(next)
            })
            .expect("b");
        let pb3 = store
            .get_or_insert_blended::<()>(b_add, |_| {
                next += 1;
                Ok(next)
            })
            .expect("add");
        assert_ne!(pb1, pb2);
        assert_ne!(pb1, pb3);
    }
}
