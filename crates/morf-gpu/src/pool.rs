//! Persistent CPU raster worker pool for `morf-gpu`.

#![allow(unsafe_code)]

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;

#[derive(Clone, Copy)]
struct ActiveJob { run: unsafe fn(*const (), usize), ctx: *const (), tasks: usize }
unsafe impl Send for ActiveJob {}
unsafe impl Sync for ActiveJob {}

struct PoolState { epoch: u64, job: Option<ActiveJob>, active_workers: usize }
struct PoolShared {
    state: Mutex<PoolState>,
    cv_work: Condvar,
    cv_done: Condvar,
    next_task: AtomicUsize,
    panic: Mutex<Option<Box<dyn Any + Send>>>,
    workers: usize,
}
struct WorkerPool { dispatch_lock: Mutex<()>, shared: Arc<PoolShared> }

#[inline] fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }

fn global_pool() -> &'static WorkerPool {
    static POOL: OnceLock<WorkerPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let workers = thread::available_parallelism().map_or(1, |n| n.get()).saturating_sub(1);
        let shared = Arc::new(PoolShared {
            state: Mutex::new(PoolState { epoch: 0, job: None, active_workers: 0 }),
            cv_work: Condvar::new(), cv_done: Condvar::new(),
            next_task: AtomicUsize::new(0), panic: Mutex::new(None), workers,
        });
        for i in 0..workers {
            let s = Arc::clone(&shared);
            let _ = thread::Builder::new().name(format!("morf-gpu-{i}")).spawn(move || worker_loop(&s));
        }
        WorkerPool { dispatch_lock: Mutex::new(()), shared }
    })
}

fn run_claimed_tasks(shared: &PoolShared, job: ActiveJob) {
    loop {
        let idx = shared.next_task.fetch_add(1, Ordering::Relaxed);
        if idx >= job.tasks { break; }
        // SAFETY: `job.ctx` is live until `ScopeGuard::drop` drains all workers.
        if let Err(payload) = catch_unwind(AssertUnwindSafe(|| unsafe { (job.run)(job.ctx, idx) })) {
            let mut slot = lock(&shared.panic);
            if slot.is_none() { *slot = Some(payload); }
        }
    }
}

fn worker_loop(shared: &PoolShared) {
    let mut seen_epoch = 0u64;
    loop {
        let job = {
            let mut st = lock(&shared.state);
            while st.epoch == seen_epoch || st.job.is_none() {
                st = shared.cv_work.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            seen_epoch = st.epoch;
            st.active_workers += 1;
            st.job.expect("checked Some")
        };
        run_claimed_tasks(shared, job);
        let mut st = lock(&shared.state);
        st.active_workers -= 1;
        if st.active_workers == 0 && st.job.is_none() { shared.cv_done.notify_one(); }
    }
}

struct ScopeGuard<'a>(&'a PoolShared);
impl Drop for ScopeGuard<'_> {
    fn drop(&mut self) {
        let mut st = lock(&self.0.state);
        st.job = None;
        while st.active_workers > 0 {
            st = self.0.cv_done.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }
}

#[inline] pub(crate) fn thread_count() -> usize { global_pool().shared.workers + 1 }

pub(crate) fn parallel_for<F: Fn(usize) + Sync>(tasks: usize, f: F) {
    if tasks <= 1 { if tasks == 1 { f(0); } return; }
    let pool = global_pool();
    let Ok(_dispatch) = (pool.shared.workers > 0).then(|| pool.dispatch_lock.try_lock()).transpose().ok().flatten().ok_or(()) else {
        for idx in 0..tasks { f(idx); }
        return;
    };
    unsafe fn trampoline<F: Fn(usize) + Sync>(ctx: *const (), idx: usize) {
        // SAFETY: `ctx` points to `&F` on caller's stack for the duration of `ScopeGuard`.
        (unsafe { &*ctx.cast::<F>() })(idx);
    }
    let job = ActiveJob { run: trampoline::<F>, ctx: (&f as *const F).cast::<()>(), tasks };
    pool.shared.next_task.store(0, Ordering::Release);
    { let mut st = lock(&pool.shared.state); st.epoch = st.epoch.wrapping_add(1); st.job = Some(job); }
    pool.shared.cv_work.notify_all();
    { let _guard = ScopeGuard(&pool.shared); run_claimed_tasks(&pool.shared, job); }
    if let Some(payload) = lock(&pool.shared.panic).take() { resume_unwind(payload); }
}

struct SendMutPtr<T>(*mut T);
impl<T> SendMutPtr<T> { #[inline] fn ptr(&self) -> *mut T { self.0 } }
unsafe impl<T: Send> Sync for SendMutPtr<T> {}
unsafe impl<T: Send> Send for SendMutPtr<T> {}

pub(crate) fn parallel_chunks_mut<T: Send, F: Fn(usize, &mut [T]) + Sync>(slice: &mut [T], chunk_len: usize, f: F) {
    if slice.is_empty() || chunk_len == 0 { return; }
    let tasks = slice.len().div_ceil(chunk_len);
    if tasks <= 1 { f(0, slice); return; }
    let (base, total_len) = (SendMutPtr(slice.as_mut_ptr()), slice.len());
    parallel_for(tasks, |idx| {
        let start = idx * chunk_len;
        // SAFETY: disjoint sub-slices indexed by unique `idx`; `slice` outlives `parallel_for`.
        let band = unsafe { std::slice::from_raw_parts_mut(base.ptr().add(start), (total_len - start).min(chunk_len)) };
        f(idx, band);
    });
}

pub(crate) fn parallel_zip_chunks<A: Sync, B: Send, F: Fn(usize, &[A], &mut [B]) + Sync>(
    input: &[A], in_chunk: usize, output: &mut [B], out_chunk: usize, f: F,
) {
    if input.is_empty() || output.is_empty() || in_chunk == 0 || out_chunk == 0 { return; }
    let tasks = input.len().div_ceil(in_chunk).min(output.len().div_ceil(out_chunk));
    let (out_total, in_len) = (output.len(), input.len().min(in_chunk));
    if tasks <= 1 { f(0, &input[..in_len], &mut output[..out_total.min(out_chunk)]); return; }
    let out_base = SendMutPtr(output.as_mut_ptr());
    parallel_for(tasks, |idx| {
        let (a0, b0) = (idx * in_chunk, idx * out_chunk);
        // SAFETY: disjoint output sub-slices indexed by unique `idx`; `output` outlives `parallel_for`.
        let out_band = unsafe { std::slice::from_raw_parts_mut(out_base.ptr().add(b0), (out_total - b0).min(out_chunk)) };
        f(idx, &input[a0..(a0 + in_chunk).min(input.len())], out_band);
    });
}
