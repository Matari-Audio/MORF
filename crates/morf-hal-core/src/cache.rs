//! Shared atomic binary cache persistence, CRLF-normalized FNV-1a hashing, and bounded
//! retry-suppression tracking shared across Vulkan, Metal, and Direct3D 11 shader/pipeline caches.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Standard 64-bit FNV-1a offset basis.
pub const FNV1A_64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_64_PRIME: u64 = 0x0000_0100_0000_01b3;

static CACHE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static NEXT_THREAD_TAG: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static THREAD_TAG: u64 = NEXT_THREAD_TAG.fetch_add(1, Ordering::Relaxed);
}

/// Mixes `bytes` into an FNV-1a 64-bit state `h` with a final domain-separator fold (`^ 0xff`).
#[inline]
#[must_use]
pub const fn fnv1a_mix(mut h: u64, bytes: &[u8]) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        h = (h ^ bytes[i] as u64).wrapping_mul(FNV1A_64_PRIME);
        i += 1;
    }
    h ^ 0xff
}

/// Mixes `bytes` into an FNV-1a 64-bit state `h` while skipping `b'\r'` so LF and CRLF shader
/// source checkouts always produce identical cache fingerprints across operating systems.
#[inline]
#[must_use]
pub const fn fnv1a_mix_lf(mut h: u64, bytes: &[u8]) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\r' {
            h = (h ^ bytes[i] as u64).wrapping_mul(FNV1A_64_PRIME);
        }
        i += 1;
    }
    h ^ 0xff
}

/// Generates a process-, thread-, and sequence-unique sibling temp file path
/// `<filename>.tmp.<pid>.<tid>.<seq>` so concurrent plugin instances saving pipeline caches
/// inside one host process never race on atomic rename.
#[must_use]
pub fn unique_cache_tmp_path(path: &Path) -> PathBuf {
    let pid = std::process::id();
    let tid = THREAD_TAG.with(|&id| id);
    let seq = CACHE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut name = path
        .file_name()
        .map(OsString::from)
        .unwrap_or_else(|| OsString::from("morf-cache"));
    name.push(format!(".tmp.{pid}.{tid}.{seq}"));
    path.with_file_name(name)
}

/// Returns `true` when `a` and `b` both exist as regular files and hold identical bytes.
#[must_use]
fn cache_files_identical(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    if !ma.is_file() || !mb.is_file() || ma.len() != mb.len() {
        return false;
    }
    let (Ok(bytes_a), Ok(bytes_b)) = (std::fs::read(a), std::fs::read(b)) else {
        return false;
    };
    bytes_a == bytes_b
}

/// Atomically replaces `dest` with `tmp`, or removes `tmp` without touching `dest` when both
/// files already contain identical bytes.
///
/// Cleans up `tmp` on any failure without disturbing an existing `dest` file.
///
/// Returns `Ok(true)` when `dest` was updated, `Ok(false)` when `tmp` matched `dest` and was
/// discarded, or `Err` if replacement failed.
pub fn commit_cache_file_if_changed(tmp: &Path, dest: &Path) -> std::io::Result<bool> {
    if cache_files_identical(tmp, dest) {
        let _ = std::fs::remove_file(tmp);
        return Ok(false);
    }
    rename_atomic_replace(tmp, dest)?;
    Ok(true)
}

/// Atomically writes `bytes` to `path` only when `path` does not already contain identical bytes.
///
/// Same-length modified content IS overwritten (byte-for-byte identity, never length-only).
/// Cleans up the sibling temp file if writing or renaming fails.
///
/// Returns `Ok(true)` when `path` was written, `Ok(false)` when on-disk bytes already matched.
pub fn write_cache_atomic_if_changed(path: &Path, bytes: &[u8]) -> std::io::Result<bool> {
    if existing_file_matches_bytes(path, bytes) {
        return Ok(false);
    }
    write_cache_atomic_with(path, bytes, |tmp, data| std::fs::write(tmp, data))?;
    Ok(true)
}

fn existing_file_matches_bytes(path: &Path, bytes: &[u8]) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() != bytes.len() as u64 {
        return false;
    }
    std::fs::read(path).is_ok_and(|existing| existing == bytes)
}

fn rename_atomic_replace(tmp: &Path, dest: &Path) -> std::io::Result<()> {
    if let Err(err) = std::fs::rename(tmp, dest) {
        let _ = std::fs::remove_file(tmp);
        return Err(err);
    }
    Ok(())
}

fn write_cache_atomic_with(
    path: &Path,
    bytes: &[u8],
    write_fn: impl FnOnce(&Path, &[u8]) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = unique_cache_tmp_path(path);
    if let Err(err) = write_fn(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    rename_atomic_replace(&tmp, path)
}

/// Tracks pipeline/shader cache dirty state and the last attempted flush generation so a failed
/// disk save (e.g. full disk or read-only cache directory) is not retried on every UI frame
/// until new pipelines or shaders are compiled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheSaveTracker {
    generation: u64,
    saved_generation: u64,
    last_attempted_generation: u64,
}

impl CacheSaveTracker {
    /// Creates a clean tracker with no pending disk writes.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            generation: 0,
            saved_generation: 0,
            last_attempted_generation: 0,
        }
    }

    /// Marks a new or updated cache entry, advancing the dirty generation so the next flush runs.
    #[inline]
    pub fn mark_dirty(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    /// Returns `Some(generation)` when unsaved entries exist that have not yet been attempted
    /// for the current generation.
    #[inline]
    #[must_use]
    pub const fn pending_generation(&self) -> Option<u64> {
        if self.generation != self.saved_generation
            && self.generation != self.last_attempted_generation
        {
            Some(self.generation)
        } else {
            None
        }
    }

    /// Returns `Some(generation)` whenever unsaved entries exist, ignoring
    /// `last_attempted_generation`, for a final shutdown flush on teardown.
    #[inline]
    #[must_use]
    pub const fn pending_generation_force(&self) -> Option<u64> {
        if self.generation != self.saved_generation {
            Some(self.generation)
        } else {
            None
        }
    }

    /// Records the outcome of attempting to persist `attempted_gen`.
    ///
    /// On success, marks `attempted_gen` saved. On failure, records `attempted_gen` as attempted
    /// so subsequent frames do not retry disk I/O until [`Self::mark_dirty`] advances the
    /// generation again.
    #[inline]
    pub fn finish_attempt(&mut self, attempted_gen: u64, wrote_ok: bool) {
        self.last_attempted_generation = attempted_gen;
        if wrote_ok {
            self.saved_generation = attempted_gen;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    fn fresh_temp_dir(tag: &str) -> PathBuf {
        let seq = CACHE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "morf-hal-core-cache-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn fnv1a_mix_lf_has_crlf_and_lf_parity() {
        let lf = b"void main() {\n    return;\n}\n";
        let crlf = b"void main() {\r\n    return;\r\n}\r\n";
        let h_lf = fnv1a_mix_lf(FNV1A_64_OFFSET_BASIS, lf);
        let h_crlf = fnv1a_mix_lf(FNV1A_64_OFFSET_BASIS, crlf);
        assert_eq!(h_lf, fnv1a_mix(FNV1A_64_OFFSET_BASIS, lf));
        assert_eq!(h_lf, h_crlf, "CRLF and LF sources must hash identically");
        assert_ne!(
            fnv1a_mix(FNV1A_64_OFFSET_BASIS, lf),
            fnv1a_mix(FNV1A_64_OFFSET_BASIS, crlf),
            "raw fnv1a_mix must remain byte-exact"
        );
    }

    #[test]
    fn unique_cache_tmp_paths_are_unique_across_threads() {
        let base = PathBuf::from("/tmp/morf-cache-test/pipeline-v1.bin");
        let pid_tag = format!(".tmp.{}.", std::process::id());
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let b = base.clone();
                std::thread::spawn(move || {
                    (0..16)
                        .map(|_| unique_cache_tmp_path(&b))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut seen = std::collections::HashSet::new();
        for h in handles {
            for p in h.join().expect("thread") {
                assert_eq!(p.parent(), base.parent());
                let name = p.file_name().expect("file_name").to_string_lossy();
                assert!(name.starts_with("pipeline-v1.bin.tmp."), "got {name}");
                assert!(name.contains(&pid_tag), "missing pid in {name}");
                let suffix = name.split_once(".tmp.").expect(".tmp.").1;
                let parts: Vec<_> = suffix.split('.').collect();
                assert_eq!(parts.len(), 3, "expected <pid>.<tid>.<seq>, got {suffix}");
                assert!(parts.iter().all(|s| s.parse::<u64>().is_ok()));
                assert!(seen.insert(p), "duplicate temp path generated");
            }
        }
        assert_eq!(seen.len(), 64);
    }

    #[test]
    fn commit_cache_file_if_changed_preserves_existing_dest_when_tmp_missing_or_rename_fails() {
        let dir = fresh_temp_dir("preserve-dest");
        let dest = dir.join("pipeline.cache");
        std::fs::write(&dest, b"valid-existing-cache").expect("seed dest");

        // 1. Missing `tmp` (ENOENT) must return Err AND leave `dest` completely intact.
        let missing_tmp = unique_cache_tmp_path(&dest);
        let err = commit_cache_file_if_changed(&missing_tmp, &dest)
            .expect_err("missing tmp must fail rename");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            std::fs::read(&dest).expect("existing dest must remain intact"),
            b"valid-existing-cache"
        );

        // 2. Rename onto an existing directory fails; `tmp` must be cleaned up and `dir_dest` untouched.
        let dir_dest = dir.join("cannot-replace-dir");
        std::fs::create_dir_all(&dir_dest).expect("create dir dest");
        let failing_tmp = unique_cache_tmp_path(&dir_dest);
        std::fs::write(&failing_tmp, b"new-payload").expect("write failing tmp");
        let err = commit_cache_file_if_changed(&failing_tmp, &dir_dest)
            .expect_err("renaming file over directory must fail");
        assert!(err.raw_os_error().is_some() || err.kind() != io::ErrorKind::NotFound);
        assert!(
            !failing_tmp.exists(),
            "failed atomic rename must remove temporary file"
        );
        assert!(
            dir_dest.is_dir(),
            "destination directory must remain intact"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_cache_atomic_if_changed_overwrites_same_length_modified_content() {
        let dir = fresh_temp_dir("same-len");
        let dest = dir.join("pipeline.cache");
        let initial = b"ABCD1234";
        let mutated_same_len = b"WXYZ1234";
        assert_eq!(initial.len(), mutated_same_len.len());

        assert!(
            write_cache_atomic_if_changed(&dest, initial).expect("initial write"),
            "first write must create destination"
        );
        assert!(
            !write_cache_atomic_if_changed(&dest, initial).expect("identical write"),
            "identical bytes must short-circuit without rewriting"
        );
        assert!(
            write_cache_atomic_if_changed(&dest, mutated_same_len)
                .expect("same-length modified write"),
            "same-length modified bytes MUST overwrite destination (not skip on length equality)"
        );
        assert_eq!(std::fs::read(&dest).expect("read back"), mutated_same_len);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_cache_atomic_cleans_up_temp_file_on_partial_write_error() {
        let dir = fresh_temp_dir("write-err");
        let dest = dir.join("pipeline.cache");
        std::fs::write(&dest, b"existing-good-blob").expect("seed dest");

        let err = write_cache_atomic_with(&dest, b"partial-data", |tmp, data| {
            // Simulate partial write before disk-full / I/O error.
            std::fs::write(tmp, &data[..4])?;
            Err(io::Error::other("simulated disk full"))
        })
        .expect_err("simulated write failure must return Err");
        assert_eq!(err.kind(), io::ErrorKind::Other);

        // Existing destination stays intact and zero `.tmp.` files remain.
        assert_eq!(
            std::fs::read(&dest).expect("dest preserved"),
            b"existing-good-blob"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .expect("read_dir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(
            leftovers.is_empty(),
            "failed write leaked temp files: {leftovers:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_cache_file_if_changed_handles_identical_and_changed_files() {
        let dir = fresh_temp_dir("commit");
        let dest = dir.join("archive.metallib");

        let tmp1 = unique_cache_tmp_path(&dest);
        std::fs::write(&tmp1, b"archive-v1").expect("write tmp1");
        assert!(commit_cache_file_if_changed(&tmp1, &dest).expect("commit v1"));
        assert!(!tmp1.exists());
        assert_eq!(std::fs::read(&dest).expect("read v1"), b"archive-v1");

        // Identical bytes discard tmp and return Ok(false).
        let tmp2 = unique_cache_tmp_path(&dest);
        std::fs::write(&tmp2, b"archive-v1").expect("write tmp2");
        assert!(!commit_cache_file_if_changed(&tmp2, &dest).expect("commit identical"));
        assert!(!tmp2.exists());

        // Same-length different bytes replace dest and return Ok(true).
        let tmp3 = unique_cache_tmp_path(&dest);
        std::fs::write(&tmp3, b"archive-v2").expect("write tmp3");
        assert!(commit_cache_file_if_changed(&tmp3, &dest).expect("commit v2"));
        assert!(!tmp3.exists());
        assert_eq!(std::fs::read(&dest).expect("read v2"), b"archive-v2");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_save_tracker_suppresses_retry_storm_after_failure_until_next_dirty() {
        let mut tracker = CacheSaveTracker::new();
        assert_eq!(tracker.pending_generation(), None);
        assert_eq!(tracker.pending_generation_force(), None);

        let g1 = tracker.mark_dirty();
        assert_eq!(tracker.pending_generation(), Some(g1));
        assert_eq!(tracker.pending_generation_force(), Some(g1));

        // Simulate read-only cache directory failure.
        tracker.finish_attempt(g1, false);
        assert_eq!(
            tracker.pending_generation(),
            None,
            "failed save must suppress per-frame retry storm on unchanged generation"
        );
        assert_eq!(
            tracker.pending_generation_force(),
            Some(g1),
            "shutdown force flush must still see unsaved generation"
        );

        // Compiling a new pipeline advances generation and re-enables one save attempt.
        let g2 = tracker.mark_dirty();
        assert_ne!(g2, g1);
        assert_eq!(tracker.pending_generation(), Some(g2));

        // Successful save clears both normal and forced pending flags.
        tracker.finish_attempt(g2, true);
        assert_eq!(tracker.pending_generation(), None);
        assert_eq!(tracker.pending_generation_force(), None);
    }
}
