//! Plugins onboarded with no code in them: [`detect`] reads a plugin crate
//! (its framework, its MORF crates, its editor), [`adapter`] builds a
//! generated adapter around it that hosts its real editor headless
//! (`morf::host::headless`, `morf_motion_bridge::run_headless`), against the
//! MORF tree morf-cut itself was built from.
//!
//! The adapter is its own small Cargo workspace under the cache
//! ([`cache`]`/adapters/<package>`): it depends on the plugin by path,
//! copies the plugin's `Cargo.lock` (so everything but MORF stays at the
//! plugin's versions) and its non-MORF `[patch]`es, and builds with
//! `--config patch.<MORF>.<crate>.path=…` for every MORF crate the plugin
//! uses. It updates the copied lockfile only for those git MORF packages,
//! then rejects remaining incompatible git MORF packages. The plugin's
//! checkout, `Cargo.lock` included, is only read.
//!
//! Frameworks: moose plugins (`moose::plugin!` makes `crate::cli::Plugin`),
//! nice-plug (the type `nice_export_clap!` names, public at the crate root),
//! and plain MORF crates, which export
//! `pub fn morf_editor() -> (morf::Ui, (u32, u32), impl morf::host::View + Send + 'static)`
//! and, for sound, `pub fn morf_audio(sample_rate: f32) -> impl FnMut(&[(u8, u8)], &mut [[f32; 2]]) + Send + 'static`.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

use crate::cli::Result;

/// MORF's git URL, as plugins depend on it.
pub const MORF_GIT: &str = "https://github.com/Matari-Audio/MORF";

/// How a plugin makes its editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Framework {
    Moose,
    NicePlug,
    /// No plugin framework: MORF alone.
    Morf,
}

impl Framework {
    /// The crate a plugin depends on to be one; `None` for plain MORF.
    fn krate(self) -> Option<&'static str> {
        match self {
            Framework::Moose => Some("moose"),
            Framework::NicePlug => Some("nice-plug"),
            Framework::Morf => None,
        }
    }
    pub fn name(self) -> &'static str {
        self.krate().unwrap_or("morf")
    }
}

/// The framework of a package from its dependencies (`cargo metadata`'s
/// `dependencies`): the first plugin framework, or plain MORF.
pub fn framework(deps: &[Value]) -> Option<Framework> {
    let has = |n: &str| deps.iter().any(|d| d["name"] == n);
    [Framework::Moose, Framework::NicePlug]
        .into_iter()
        .find(|f| f.krate().is_some_and(has))
        .or_else(|| has("morf").then_some(Framework::Morf))
}

/// What [`detect`] found in a plugin crate.
#[derive(Clone, Debug)]
pub struct Plugin {
    /// The package's directory.
    pub dir: PathBuf,
    pub package: String,
    pub framework: Framework,
    /// The framework dependency, as `cargo metadata` lists it.
    framework_dep: Option<Value>,
    /// The type the adapter opens: `Plugin` (moose) or nice-plug's.
    pub entry: String,
    /// The MORF crates it uses, from its dependencies and its lock.
    pub morf: Vec<String>,
    /// MORF dependencies pinned to a `rev` (see [`pinned`]).
    pub pinned: Vec<String>,
    /// Where its editor is made: `src/editor.rs:232`.
    pub editor: Option<String>,
    /// What it lacks for the generic adapter, each an exact instruction.
    pub missing: Vec<String>,
    /// A plain MORF crate with sound: it exports `morf_audio`.
    pub audio: bool,
    workspace_root: PathBuf,
}

impl Plugin {
    /// The report `morf-cut add` prints and `plugin_add` returns.
    pub fn report(&self) -> Value {
        json!({
            "package": self.package,
            "dir": self.dir,
            "framework": self.framework.name(),
            "entry": self.entry,
            "editor": self.editor,
            "morf": self.morf,
            "pinned": self.pinned,
            "missing": self.missing,
            "audio": self.audio,
        })
    }
}

/// Read the plugin crate at `dir` (a package, or a workspace with one
/// plugin package in it).
pub fn detect(dir: &Path) -> Result<Plugin> {
    let dir = dir
        .canonicalize()
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let manifest = dir.join("Cargo.toml");
    let out = cargo(&dir)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--manifest-path",
        ])
        .arg(&manifest)
        .output()
        .map_err(|e| format!("cargo: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cargo metadata {}: {}",
            manifest.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let meta: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    let packages = meta["packages"].as_array().cloned().unwrap_or_default();
    let deps = |p: &Value| p["dependencies"].as_array().cloned().unwrap_or_default();
    // The package at `dir`, or the one plugin among the workspace's.
    let pkg = if let Some(p) = packages
        .iter()
        .find(|p| Path::new(p["manifest_path"].as_str().unwrap_or("")) == manifest)
    {
        p.clone()
    } else {
        let plugins: Vec<&Value> = packages
            .iter()
            .filter(|p| framework(&deps(p)).is_some())
            .collect();
        match plugins[..] {
            [one] => one.clone(),
            [] => return Err(format!("{}: no package uses MORF", dir.display())),
            _ => {
                let names: Vec<&str> = plugins.iter().filter_map(|p| p["name"].as_str()).collect();
                return Err(format!(
                    "{}: several plugins ({}); add one's folder",
                    dir.display(),
                    names.join(", ")
                ));
            }
        }
    };
    let pkg_deps = deps(&pkg);
    let package = pkg["name"].as_str().unwrap_or_default().to_owned();
    let fw = framework(&pkg_deps).ok_or_else(|| format!("`{package}` does not use MORF"))?;
    let pkg_dir = Path::new(pkg["manifest_path"].as_str().unwrap_or(""))
        .parent()
        .unwrap_or(&dir)
        .to_path_buf();
    let workspace_root = PathBuf::from(meta["workspace_root"].as_str().unwrap_or(""));
    let mut missing = Vec::new();
    let lib = pkg["targets"].as_array().into_iter().flatten().find(|t| {
        t["kind"]
            .as_array()
            .is_some_and(|k| k.iter().any(|k| k == "lib" || k == "rlib"))
    });
    if lib.is_none() {
        missing.push(format!(
            "`{package}` has no linkable library: add `\"rlib\"` to `[lib] crate-type` in its Cargo.toml"
        ));
    }
    let src = sources(&pkg_dir.join("src"));
    let (entry, editor) = entry(fw, &src, &mut missing);
    let lock = std::fs::read_to_string(workspace_root.join("Cargo.lock")).unwrap_or_default();
    // Its MORF dependencies, the MORF crates its lock names, and those its
    // workspace path-patches (a path source is not in the lock as MORF's)
    // that this tree has, which the adapter builds from here.
    let root_manifest =
        std::fs::read_to_string(workspace_root.join("Cargo.toml")).unwrap_or_default();
    let local = local_crates(&morf_root());
    let mut morf: Vec<String> = pkg_deps
        .iter()
        .filter(|d| is_morf(d["source"].as_str().unwrap_or("")))
        .filter_map(|d| d["name"].as_str().map(str::to_owned))
        .chain(locked_morf(&lock))
        .chain(
            morf_patches(&root_manifest)
                .into_iter()
                .filter(|c| local.contains_key(c)),
        )
        .collect();
    morf.sort();
    morf.dedup();
    let pinned = std::fs::read_to_string(pkg_dir.join("Cargo.toml")).map_or_default(|t| pinned(&t));
    Ok(Plugin {
        dir: pkg_dir,
        package,
        framework: fw,
        framework_dep: fw
            .krate()
            .and_then(|k| pkg_deps.iter().find(|d| d["name"] == k).cloned()),
        entry,
        morf,
        pinned,
        editor,
        missing,
        audio: fw == Framework::Morf && find(&src, &["pub fn morf_audio("]).is_some(),
        workspace_root,
    })
}

fn is_morf(source: &str) -> bool {
    source
        .strip_prefix("git+")
        .and_then(|s| s.strip_prefix(MORF_GIT))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['?', '#', '/']) || rest == ".git")
}

/// The MORF packages a `Cargo.lock` names.
fn locked_morf(lock: &str) -> Vec<String> {
    lock.split("[[package]]")
        .filter(|b| {
            b.lines()
                .any(|l| l.strip_prefix("source = \"").is_some_and(is_morf))
        })
        .filter_map(|b| {
            b.lines()
                .find_map(|l| l.strip_prefix("name = \"")?.strip_suffix('"'))
                .map(str::to_owned)
        })
        .collect()
}

/// Fully qualified package selectors for the copied git MORF lock entries.
fn locked_morf_specs(lock: &str) -> Vec<String> {
    lock.split("[[package]]")
        .filter_map(|block| {
            let field = |name: &str| {
                block
                    .lines()
                    .find_map(|line| line.strip_prefix(name)?.strip_suffix('"'))
            };
            let source = field("source = \"")?;
            if !is_morf(source) {
                return None;
            }
            let source = source.split('#').next()?;
            Some(format!(
                "{}#{}@{}",
                source,
                field("name = \"")?,
                field("version = \"")?
            ))
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// The MORF dependencies a manifest pins with `rev =`: plugins follow MORF's
/// main branch (`tools/morf-sync`), and a pin freezes one in the past.
pub fn pinned(manifest: &str) -> Vec<String> {
    manifest
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#') && l.contains(MORF_GIT) && l.contains("rev"))
        .filter(|l| {
            l.split([',', '{'])
                .any(|kv| kv.split('=').next().is_some_and(|k| k.trim() == "rev"))
        })
        .filter_map(|l| l.split('=').next().map(|k| k.trim().to_owned()))
        .collect()
}

/// Every `.rs` under `dir`, with its text: `(path relative to the
/// package, text)`.
fn sources(dir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "rs")
                && let Ok(text) = std::fs::read_to_string(&p)
            {
                let rel = p
                    .strip_prefix(dir.parent().unwrap_or(dir))
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .into_owned();
                out.push((rel, text));
            }
        }
    }
    out.sort();
    out
}

/// The first line of `src` where one of `needles` appears: `file:line`.
fn find(src: &[(String, String)], needles: &[&str]) -> Option<String> {
    src.iter().find_map(|(f, text)| {
        text.lines()
            .position(|l| needles.iter().any(|n| l.contains(n)))
            .map(|i| format!("{f}:{}", i + 1))
    })
}

/// The type the adapter opens, and where the editor is made; what is
/// missing goes to `missing`.
fn entry(
    fw: Framework,
    src: &[(String, String)],
    missing: &mut Vec<String>,
) -> (String, Option<String>) {
    let editor = find(
        src,
        &[
            "MorfEditor::new",
            "morf_baseview::open",
            "window::open(",
            "fn morf_editor(",
        ],
    );
    let lib = src
        .iter()
        .find(|(f, _)| f == "src/lib.rs")
        .map_or("", |(_, t)| t.as_str());
    let entry = match fw {
        Framework::Moose => {
            // moose's `plugin! { plugin: .. }` makes `PluginShell`; the
            // older `plugin! { logic: .. }` (moose before the rename, which
            // a pinned plugin may still use) made `Plugin`. Each macro
            // takes only its own form, so the form names the type.
            let mac = format!("{}::plugin!", fw.name());
            let call = src
                .iter()
                .find_map(|(_, t)| Some(&t[t.find(&mac)? + mac.len()..]));
            let args = call.map(|c| c.split('}').next().unwrap_or(c));
            match args {
                Some(a) if a.contains("logic:") => "Plugin",
                Some(_) => "PluginShell",
                None => {
                    missing.push(format!(
                        "no `{mac} {{ plugin: …, params: … }}`: it makes the `PluginShell` type the adapter opens"
                    ));
                    "PluginShell"
                }
            }
            .to_owned()
        }
        Framework::NicePlug => {
            // `nice_export_clap!(Type)`, in src/lib.rs or a module: the
            // type, public at the crate root.
            let ty = std::iter::once(lib)
                .chain(src.iter().map(|(_, t)| t.as_str()))
                .flat_map(str::lines)
                .find_map(|l| {
                    let rest = l.trim().strip_prefix("nice_export_clap!(")?;
                    Some(rest.split(')').next()?.trim().to_owned())
                });
            match ty {
                Some(ty) if ty.contains("::") || !public(lib, &ty) => {
                    let last = ty.rsplit("::").next().unwrap_or(&ty).to_owned();
                    missing.push(format!(
                        "make the plugin type public at the crate root: `pub use {}{ty};` in src/lib.rs",
                        if ty.starts_with("crate::cli::") { "" } else { "crate::cli::" },
                    ));
                    last
                }
                Some(ty) => ty,
                None => {
                    missing.push("no `nice_export_clap!(Type)` in src/".into());
                    String::new()
                }
            }
        }
        Framework::Morf => {
            if find(src, &["pub fn morf_editor("]).is_none() {
                missing.push(
                    "export the editor from src/lib.rs: `pub fn morf_editor() -> (morf::Ui, (u32, u32), impl morf::host::View + Send + 'static)` (its Ui, its size in points, its view)"
                        .into(),
                );
            }
            "morf_editor".to_owned()
        }
    };
    (entry, editor)
}

/// Whether `lib` makes `ty` public at its root.
fn public(lib: &str, ty: &str) -> bool {
    lib.lines().map(str::trim).any(|l| {
        (l.starts_with("pub struct ") || l.starts_with("pub enum "))
            && l.split_whitespace()
                .nth(2)
                .is_some_and(|n| n.trim_end_matches(['{', ';', '(']) == ty)
            || l.starts_with("pub use ")
                && (l.ends_with(&format!(" as {ty};")) || l.ends_with(&format!("::{ty};")))
    })
}

/// This MORF tree: `MORF_ROOT`, or the one morf-cut was built from.
pub fn morf_root() -> PathBuf {
    let root = std::env::var_os("MORF_ROOT").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
        PathBuf::from,
    );
    // Cargo finds a path dependency's workspace by its path: no `..`.
    root.canonicalize().unwrap_or(root)
}

/// Every package in the MORF tree, by name: `crates/*`, `media/*` and
/// `vendor/*` (a git dependency on MORF finds those too).
pub fn local_crates(root: &Path) -> BTreeMap<String, PathBuf> {
    let mut out = BTreeMap::new();
    for group in ["crates", "media", "vendor"] {
        let Ok(rd) = std::fs::read_dir(root.join(group)) else {
            continue;
        };
        for e in rd.flatten() {
            let Ok(text) = std::fs::read_to_string(e.path().join("Cargo.toml")) else {
                continue;
            };
            let name = text
                .split("[package]")
                .nth(1)
                .and_then(|s| s.lines().find_map(|l| l.trim().strip_prefix("name = \"")))
                .and_then(|n| n.strip_suffix('"'));
            if let Some(n) = name {
                out.insert(n.to_owned(), e.path());
            }
        }
    }
    out
}

/// MORF crates deleted with Vello's GPU path. A plugin pinned to an older MORF
/// still lists them in its lock; once its `morf-vello` is patched to this tree
/// nothing depends on them, so they need no patch (and have none to get).
const RETIRED: [&str; 2] = ["vello", "vello_encoding"];

/// The `--config` values that send each of `used` to the local tree.
pub fn patch_config(used: &[String], local: &BTreeMap<String, PathBuf>) -> Result<Vec<String>> {
    used.iter()
        .filter(|c| !RETIRED.contains(&c.as_str()))
        .map(|c| {
            let dir = local.get(c).ok_or_else(|| {
                format!("the plugin uses MORF crate `{c}`, which this MORF tree lacks")
            })?;
            let dir = dir.canonicalize().unwrap_or_else(|_| dir.clone());
            Ok(format!(
                "patch.\"{MORF_GIT}\".{c}.path={}",
                Value::from(dir.to_string_lossy())
            ))
        })
        .collect()
}

/// morf-cut's cache: `MORF_CUT_CACHE`, or `$XDG_CACHE_HOME/morf-cut`.
pub fn cache() -> PathBuf {
    let env = |k| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    env("MORF_CUT_CACHE")
        .or_else(|| env("XDG_CACHE_HOME").map(|d| d.join("morf-cut")))
        .or_else(|| env("HOME").map(|d| d.join(".cache/morf-cut")))
        .unwrap_or_else(|| PathBuf::from(".morf-cut-cache"))
}

/// Whether a source names a git repository rather than a folder.
pub fn is_git(s: &str) -> bool {
    s.contains("://") || s.starts_with("git@")
}

/// A git repository's checkout under the cache, cloned on first use;
/// `update` pulls it to the remote's latest.
pub fn checkout(url: &str, update: bool) -> Result<PathBuf> {
    let name = url
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .rsplit(['/', ':'])
        .next()
        .unwrap_or("plugin");
    let dir = cache().join("src").join(format!(
        "{name}-{:08x}",
        crate::plugin::fnv(crate::plugin::FNV_OFFSET, url.as_bytes()) as u32
    ));
    let git = |args: &[&str], cwd: &Path| -> Result<()> {
        let out = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .map_err(|e| format!("git: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(format!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    };
    if !dir.join(".git").is_dir() {
        std::fs::create_dir_all(dir.parent().unwrap_or(&dir)).map_err(|e| e.to_string())?;
        let d = dir.to_string_lossy();
        git(
            &["clone", "--depth", "1", url, &d],
            dir.parent().unwrap_or(&dir),
        )?;
    } else if update {
        git(&["pull", "--ff-only", "--depth", "1"], &dir)?;
    }
    Ok(dir)
}

/// The plugin a source's `plugin` names: a folder relative to `project_dir`,
/// or a git URL.
pub fn resolve(plugin: &str, project_dir: &Path) -> Result<PathBuf> {
    if is_git(plugin) {
        checkout(plugin, false)
    } else {
        Ok(project_dir.join(plugin))
    }
}

/// Build the generic adapter for the plugin a source names, with the
/// plugin's `features` on; its executable.
pub fn adapter(plugin: &str, features: &[String], project_dir: &Path) -> Result<PathBuf> {
    let p = detect(&resolve(plugin, project_dir)?)?;
    if !p.missing.is_empty() {
        return Err(format!(
            "`{}` needs, for the generic adapter:\n  - {}",
            p.package,
            p.missing.join("\n  - ")
        ));
    }
    let root = morf_root();
    let local = local_crates(&root);
    let mut used = p.morf.clone();
    // The adapter's own MORF (the headless hook is in it): this tree wins.
    used.push("morf".into());
    used.sort();
    used.dedup();
    let config = patch_config(&used, &local)?;
    let name = adapter_name(&p, &root, features);
    let dir = cache().join("adapters").join(&name);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let lock_path = dir.join(".build.lock");
    let build_lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("{}: {e}", lock_path.display()))?;
    // Cargo's lock starts after our generated inputs have already been written.
    // Keep this file alive through generation, resolution and the complete build.
    build_lock
        .lock()
        .map_err(|e| format!("{}: {e}", lock_path.display()))?;
    write_adapter(&dir, &p, &root, &used, features)?;
    let specs = std::fs::read_to_string(dir.join("Cargo.lock"))
        .map_or_default(|lock| locked_morf_specs(&lock));
    if !specs.is_empty() {
        let mut update = cargo(&dir);
        update.arg("update").args(&specs);
        for c in &config {
            update.args(["--config", c]);
        }
        let out = update.output().map_err(|e| format!("cargo update: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "resolving MORF for `{}` failed:\n{}",
                p.package,
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        let lock = std::fs::read_to_string(dir.join("Cargo.lock"))
            .map_err(|e| format!("reading adapter lockfile: {e}"))?;
        let remaining = locked_morf_specs(&lock);
        if !remaining.is_empty() {
            return Err(format!(
                "`{}` requires MORF packages incompatible with this tree: {}",
                p.package,
                remaining.join(", ")
            ));
        }
    }
    let mut cmd = cargo(&dir);
    cmd.args([
        "build",
        "--message-format=json-render-diagnostics",
        "--bin",
        &name,
        "--manifest-path",
    ])
    .arg(dir.join("Cargo.toml"));
    for c in &config {
        cmd.args(["--config", c]);
    }
    // Never the caller's CARGO_TARGET_DIR: morf-cut is a cdylib too, so
    // its rlib has no hash in its name and a workspace building another
    // morf-cut there overwrites the adapter's (E0053, two serde_jsons).
    cmd.arg("--target-dir").arg(cache().join("target"));
    eprintln!(
        "morf-cut: building the adapter for `{}` against {}",
        p.package,
        root.display()
    );
    let out = cmd
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("cargo: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "building the adapter for `{}` failed:\n{}",
            p.package,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|m| m["reason"] == "compiler-artifact" && m["target"]["name"] == name.as_str())
        .find_map(|m| m["executable"].as_str().map(PathBuf::from))
        .ok_or_else(|| "cargo built no adapter".into())
}

/// Cargo in `dir`, with the toolchain `dir` asks for rather than the one
/// morf-cut runs under.
fn cargo(dir: &Path) -> Command {
    let mut c = Command::new("cargo");
    c.current_dir(dir).env_remove("RUSTUP_TOOLCHAIN");
    c
}

/// The adapter's package, binary and directory name for one build configuration.
fn adapter_name(p: &Plugin, root: &Path, features: &[String]) -> String {
    let mut features = features.to_vec();
    features.sort();
    features.dedup();
    let inputs = json!([p.dir.to_string_lossy(), root.to_string_lossy(), features]);
    let hash = crate::plugin::fnv(crate::plugin::FNV_OFFSET, inputs.to_string().as_bytes());
    format!("adapter-{}-{hash:016x}", p.package)
}

/// Write the adapter workspace while its build lock is held.
fn write_adapter(
    dir: &Path,
    p: &Plugin,
    root: &Path,
    patched: &[String],
    features: &[String],
) -> Result<()> {
    let write = |name: &str, text: &str| {
        let f = dir.join(name);
        // Unchanged files keep their times: Cargo rebuilds nothing.
        if std::fs::read_to_string(&f).ok().as_deref() == Some(text) {
            return Ok(());
        }
        std::fs::write(&f, text).map_err(|e| format!("{}: {e}", f.display()))
    };
    write("Cargo.toml", &manifest(p, root, patched, features)?)?;
    write("main.rs", &main_rs(p))?;
    // The plugin's versions for everything but MORF.
    if let Ok(text) = std::fs::read_to_string(p.workspace_root.join("Cargo.lock")) {
        write("Cargo.lock", &text)?;
    }
    // Its toolchain: the adapter builds outside the plugin's tree, where
    // rustup cannot see a monorepo's root pin, so the file comes along.
    let pinned = toolchain(&p.workspace_root);
    for f in TOOLCHAIN_FILES {
        match &pinned {
            Some((name, text)) if *name == f => write(f, text)?,
            _ => {
                let _ = std::fs::remove_file(dir.join(f));
            }
        }
    }
    Ok(())
}

/// rustup's toolchain files, in the order it prefers them in one directory.
const TOOLCHAIN_FILES: [&str; 2] = ["rust-toolchain", "rust-toolchain.toml"];

/// The toolchain file rustup would use for `dir`: the nearest one in it or
/// an ancestor, as its name and text.
fn toolchain(dir: &Path) -> Option<(&'static str, String)> {
    dir.ancestors().find_map(|d| {
        TOOLCHAIN_FILES
            .into_iter()
            .find_map(|f| Some((f, std::fs::read_to_string(d.join(f)).ok()?)))
    })
}

fn toml_str(s: &str) -> String {
    Value::from(s).to_string()
}

/// The adapter's Cargo.toml.
fn manifest(p: &Plugin, root: &Path, patched: &[String], features: &[String]) -> Result<String> {
    let path = |d: &Path| toml_str(&d.to_string_lossy());
    let mut deps = vec![
        format!(
            "plugin = {{ package = {}, path = {}, features = [{}] }}",
            toml_str(&p.package),
            path(&p.dir),
            features
                .iter()
                .map(|f| toml_str(f))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        format!(
            // `cut`: `morf-cut render` hands the whole render to the adapter,
            // which draws the plugin in-process (no capture).
            "morf-motion-bridge = {{ path = {}, features = [\"cut\"] }}",
            path(&root.join("media/morf-motion-bridge"))
        ),
        "serde_json = \"1\"".into(),
    ];
    if let Some(d) = &p.framework_dep {
        deps.push(format!(
            "{} = {}",
            d["name"].as_str().unwrap_or(""),
            dep_spec(d, p)?
        ));
    }
    let root_manifest =
        std::fs::read_to_string(p.workspace_root.join("Cargo.toml")).unwrap_or_default();
    Ok(format!(
        "# Generated by morf-cut for `{pkg}` ({dir}); rewritten on every build.\n\
         [package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
         [[bin]]\nname = \"{name}\"\npath = \"main.rs\"\n\n\
         [dependencies]\n{deps}\n\n\
         [workspace]\n\n\
         # Optimised dependencies (the capture rasterises on the CPU), no debug info.\n\
         [profile.dev]\ndebug = 0\n[profile.dev.package.\"*\"]\nopt-level = 3\n\n{patches}",
        pkg = p.package,
        name = adapter_name(p, root, features),
        dir = p.dir.display(),
        deps = deps.join("\n"),
        patches = patches(&root_manifest, &p.workspace_root, patched),
    ))
}

/// A dependency as `cargo metadata` lists it, as a Cargo.toml table:
/// the same source and version, no default features.
fn dep_spec(d: &Value, p: &Plugin) -> Result<String> {
    let mut kv = vec!["default-features = false".to_owned()];
    if let Some(path) = d["path"].as_str() {
        kv.push(format!("path = {}", toml_str(path)));
    } else if let Some(git) = d["source"].as_str().and_then(|s| s.strip_prefix("git+")) {
        let (url, query) = git.split_once('?').unwrap_or((git, ""));
        kv.push(format!(
            "git = {}",
            toml_str(url.split('#').next().unwrap_or(url))
        ));
        for q in query.split(['&', '#']).filter(|q| !q.is_empty()) {
            if let Some((k @ ("rev" | "branch" | "tag"), v)) = q.split_once('=') {
                kv.push(format!("{k} = {}", toml_str(v)));
            }
        }
    } else if let Some(req) = d["req"].as_str() {
        kv.push(format!("version = {}", toml_str(req)));
    } else {
        return Err(format!(
            "`{}`: cannot read its `{}` dependency",
            p.package, d["name"]
        ));
    }
    Ok(format!("{{ {} }}", kv.join(", ")))
}

/// The workspace's `[patch.*]` tables, paths made absolute, less the MORF
/// crates the local tree replaces.
fn patches(manifest: &str, root: &Path, patched: &[String]) -> String {
    let mut out = String::new();
    let mut section: Option<bool> = None; // Some(is a MORF patch)
    for line in manifest.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            section = t.starts_with("[patch").then(|| t.contains(MORF_GIT));
            if section.is_some() {
                out.push_str(t);
                out.push('\n');
            }
            continue;
        }
        let Some(morf) = section else { continue };
        let key = t.split('=').next().unwrap_or("").trim();
        if t.is_empty() || t.starts_with('#') || morf && patched.iter().any(|c| c == key) {
            continue;
        }
        out.push_str(&absolute_paths(t, root));
        out.push('\n');
    }
    out
}

/// The crates a manifest's `[patch."<MORF>"]` table replaces.
fn morf_patches(manifest: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut inside = false;
    for t in manifest.lines().map(str::trim) {
        if t.starts_with('[') {
            inside = t.starts_with("[patch") && t.contains(MORF_GIT);
        } else if inside && !t.is_empty() && !t.starts_with('#') {
            out.extend(t.split('=').next().map(|k| k.trim().to_owned()));
        }
    }
    out
}

/// `path = "rel"` inside `line`, made absolute against `root`.
fn absolute_paths(line: &str, root: &Path) -> String {
    let Some(i) = line.find("path = \"") else {
        return line.to_owned();
    };
    let start = i + "path = \"".len();
    let Some(len) = line[start..].find('"') else {
        return line.to_owned();
    };
    let rel = &line[start..start + len];
    let abs = root.join(rel);
    format!(
        "{}path = {}{}",
        &line[..i],
        toml_str(&abs.to_string_lossy()),
        &line[start + len + 1..]
    )
}

/// A plugin's own adapter `main.rs`, used instead of its framework's
/// template (a fork whose API the template does not fit).
pub const OWN_ADAPTER: &str = "morf-cut-adapter.rs";

/// The adapter's `main.rs` for `p`'s framework, or the plugin's own.
fn main_rs(p: &Plugin) -> String {
    let own = std::fs::read_to_string(p.dir.join(OWN_ADAPTER)).ok();
    let body = own.as_deref().unwrap_or(match p.framework {
        Framework::Moose => include_str!("adapter/moose.rs"),
        Framework::NicePlug => include_str!("adapter/nice.rs"),
        Framework::Morf => include_str!("adapter/morf.rs"),
    });
    format!(
        "//! Generated by morf-cut: `{pkg}`'s editor, headless, for morf-cut.\n{}",
        body.replace("FRAMEWORK", &p.framework.name().replace('-', "_"))
            .replace("ENTRY", &p.entry)
            .replace("NAME", &p.package)
            .replace(
                "SOUND_OR_NONE",
                if p.audio {
                    "Some(plugin::morf_audio(rate))"
                } else {
                    "None::<fn(&[(u8, u8)], &mut [[f32; 2]])>"
                }
            ),
        pkg = p.package,
    )
}

/// `morf-cut add`, up to the project: read the plugin at `from` (a folder,
/// relative to `base`, or a git URL, pulled to its latest) and make its
/// `sources` entry for a project in `project_dir`, named `id` or after
/// the package, unique among `taken`. `(entry, report)`; an error says
/// what the plugin lacks.
pub fn onboard(
    from: &str,
    base: &Path,
    project_dir: &Path,
    id: Option<&str>,
    taken: &[&str],
) -> Result<(Value, Value)> {
    let (dir, plugin) = if is_git(from) {
        (checkout(from, true)?, from.to_owned())
    } else {
        let dir = base.join(from);
        let rel = relative(&dir, project_dir)?;
        (dir, rel)
    };
    let p = detect(&dir)?;
    if !p.missing.is_empty() {
        return Err(format!(
            "`{}` ({}) needs, for morf-cut:\n  - {}",
            p.package,
            p.framework.name(),
            p.missing.join("\n  - ")
        ));
    }
    let stem = id.unwrap_or(&p.package).to_owned();
    let mut id = stem.clone();
    let mut n = 2;
    while taken.contains(&id.as_str()) {
        id = format!("{stem} {n}");
        n += 1;
    }
    let entry = json!({"id": id, "kind": "plugin", "source": {"plugin": plugin}});
    Ok((entry, p.report()))
}

/// `to` from `from` (both folders), with `..` where needed.
fn relative(to: &Path, from: &Path) -> Result<String> {
    let abs = |p: &Path| {
        p.canonicalize()
            .map_err(|e| format!("{}: {e}", p.display()))
    };
    let (to, from) = (abs(to)?, abs(from)?);
    let common = to
        .components()
        .zip(from.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut out = PathBuf::new();
    for _ in from.components().skip(common) {
        out.push("..");
    }
    out.extend(to.components().skip(common));
    let s = out.to_string_lossy().replace('\\', "/");
    Ok(if s.is_empty() { ".".into() } else { s })
}

/// Add the plugin at `from` to the project at `project` (written), build
/// its adapter and capture it: the report, with the source's `id` and its
/// discovered part tree (`parts`).
pub fn add(project: &Path, from: &str, base: &Path, id: Option<&str>) -> Result<Value> {
    let text =
        std::fs::read_to_string(project).map_err(|e| format!("{}: {e}", project.display()))?;
    let mut raw: Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", project.display()))?;
    let dir = project
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let p = crate::Project::load(&text)?;
    let all = p.all_sources();
    let taken: Vec<&str> = all.iter().map(|m| m.id.as_str()).collect();
    let (entry, mut report) = onboard(from, base, dir, id, &taken)?;
    raw.as_object_mut()
        .ok_or("the project is not an object")?
        .entry("sources")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or("`sources` is not a list")?
        .push(entry.clone());
    let p = crate::Project::load(&raw.to_string())?;
    crate::cli::write_atomic(project, &p.to_json())?;
    report["id"] = entry["id"].clone();
    report["source"] = entry["source"].clone();
    report["parts"] = parts(&p, project, entry["id"].as_str().unwrap_or(""))?;
    // Built by now: its path, for a wall-clock host (tools/film).
    let source: crate::plugin::Source =
        serde_json::from_value(entry["source"].clone()).map_err(|e| e.to_string())?;
    report["adapter"] = json!(crate::cli::host::executable(&source, dir)?.0);
    Ok(report)
}

/// A plugin source's part tree, capturing it first if needed.
pub fn parts(p: &crate::Project, project: &Path, id: &str) -> Result<Value> {
    let errs = crate::cli::host::capture_sources(p, project);
    let all = p.all_sources();
    let m = all
        .iter()
        .find(|m| m.id == id)
        .ok_or_else(|| format!("no source `{id}`"))?;
    let state = m.state().ok_or_else(|| format!("`{id}` is not a plugin"))?;
    let file = project
        .parent()
        .unwrap_or(Path::new("."))
        .join(crate::plugin::CACHE)
        .join(format!("{state}.json"));
    let cap: crate::Capture = std::fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| format!("`{id}` was added but not captured:\n{}", errs.join("\n")))?;
    Ok(crate::plugin::home_tree(&cap, &state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_each_used_crate_to_the_local_tree() {
        let root = morf_root();
        let local = local_crates(&root);
        assert!(local.contains_key("morf") && local.contains_key("morf-baseview"));
        let cfg = patch_config(&["morf".into(), "morf-text".into()], &local).unwrap();
        let morf = local["morf"].canonicalize().unwrap();
        assert_eq!(
            cfg[0],
            format!(
                "patch.\"https://github.com/Matari-Audio/MORF\".morf.path=\"{}\"",
                morf.display()
            )
        );
        assert!(cfg[1].contains(".morf-text.path="));
        let e = patch_config(&["morf-nope".into()], &local).unwrap_err();
        assert!(e.contains("morf-nope"), "{e}");
    }

    #[test]
    fn adapter_cache_separates_framework_roots_and_feature_sets() {
        let root = morf_root();
        let plugin = detect(&root.join("media/morf-cut/tests/fixtures/plain")).unwrap();
        let base = adapter_name(&plugin, &root, &[]);
        assert_ne!(base, adapter_name(&plugin, &root.join("other"), &[]));
        assert_ne!(base, adapter_name(&plugin, &root, &["cpu".into()]));
        assert_eq!(
            adapter_name(&plugin, &root, &["cpu".into(), "gpu".into()]),
            adapter_name(&plugin, &root, &["gpu".into(), "cpu".into(), "cpu".into()]),
        );
    }

    #[test]
    fn finds_morf_crates_in_a_lock_and_rev_pins_in_a_manifest() {
        let lock = "[[package]]\nname = \"morf\"\nversion = \"0.4.0\"\nsource = \"git+https://github.com/Matari-Audio/MORF#abc\"\n\n\
                    [[package]]\nname = \"moose\"\nversion = \"0.1.0\"\nsource = \"git+https://github.com/Matari-Audio/moose#def\"\n\n\
                    [[package]]\nname = \"morf-baseview\"\nversion = \"0.4.0\"\nsource = \"git+https://github.com/Matari-Audio/MORF?rev=48dde27#48dde27\"\n";
        assert_eq!(locked_morf(lock), ["morf", "morf-baseview"]);
        assert_eq!(
            locked_morf_specs(lock),
            [
                "git+https://github.com/Matari-Audio/MORF#morf@0.4.0",
                "git+https://github.com/Matari-Audio/MORF?rev=48dde27#morf-baseview@0.4.0",
            ]
        );
        let manifest = r#"
morf = { git = "https://github.com/Matari-Audio/MORF", rev = "48dde277444db4c4b9fa1099ecd52f997a18402a", features = ["cpu"] }
morf-text = { git = "https://github.com/Matari-Audio/MORF" }
# morf-old = { git = "https://github.com/Matari-Audio/MORF", rev = "1" }
moose = { git = "https://github.com/Matari-Audio/moose", rev = "48879b1" }
morf-baseview = { git = "https://github.com/Matari-Audio/MORF", branch = "revamp" }
"#;
        assert_eq!(pinned(manifest), ["morf"]);
    }

    #[test]
    fn copies_the_plugins_patches_but_not_over_local_morf() {
        let manifest = "[package]\nname = \"k\"\n\n[patch.\"https://github.com/Matari-Audio/moose\"]\nmoose-morf = { path = \"vendor/moose-morf\" }\n\n\
                        # a fork\n[patch.\"https://github.com/Matari-Audio/MORF\"]\nvello = { path = \"vendor/vello\" }\nmorf-baseview = { path = \"vendor/morf-baseview\" }\n\n[workspace]\nmembers = [\".\"]\n";
        assert_eq!(morf_patches(manifest), ["vello", "morf-baseview"]);
        let out = patches(manifest, Path::new("/k"), &["morf-baseview".into()]);
        assert_eq!(
            out,
            "[patch.\"https://github.com/Matari-Audio/moose\"]\nmoose-morf = { path = \"/k/vendor/moose-morf\" }\n\
             [patch.\"https://github.com/Matari-Audio/MORF\"]\nvello = { path = \"/k/vendor/vello\" }\n"
        );
    }

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name)
    }

    #[test]
    fn detects_each_framework_and_what_it_lacks() {
        for (dir, fw, entry) in [
            ("moose", Framework::Moose, "PluginShell"),
            ("nice", Framework::NicePlug, "Synth"),
            ("plain", Framework::Morf, "morf_editor"),
        ] {
            let p = detect(&fixture(dir)).unwrap_or_else(|e| panic!("{dir}: {e}"));
            assert_eq!((p.framework, p.entry.as_str()), (fw, entry), "{dir}");
            assert!(p.missing.is_empty(), "{dir}: {:?}", p.missing);
            assert!(p.morf.contains(&"morf".to_owned()), "{dir}: {:?}", p.morf);
            assert!(p.editor.is_some(), "{dir}");
        }
        // A plugin pinned to moose before the rename: `plugin! { logic: .. }`
        // made `Plugin`.
        assert_eq!(detect(&fixture("moose-tone")).unwrap().entry, "Plugin");
        // A nice-plug type behind a private path, and a plain crate without
        // its one function: each says exactly what to add.
        let p = detect(&fixture("nice-private")).unwrap();
        assert_eq!(
            p.missing,
            [
                "make the plugin type public at the crate root: `pub use crate::cli::synth::Synth;` in src/lib.rs"
            ]
        );
        let p = detect(&fixture("plain-bare")).unwrap();
        assert!(
            p.missing[0].contains("pub fn morf_editor()"),
            "{:?}",
            p.missing
        );
        // A plugin's own adapter replaces the template.
        let own = main_rs(&detect(&fixture("nice-own")).unwrap());
        assert!(
            own.contains("fn main() {} // fixture-nice-own opens Synth"),
            "{own}"
        );
        assert!(!main_rs(&detect(&fixture("nice")).unwrap()).contains("fn main() {} //"));
        // A MORF crate the plugin path-patches is one the adapter builds
        // from this tree: it is in the list.
        let p = detect(&fixture("patched")).unwrap();
        assert!(p.morf.contains(&"morf-baseview".to_owned()), "{:?}", p.morf);
        let deps =
            |names: &[&str]| -> Vec<Value> { names.iter().map(|n| json!({"name": n})).collect() };
        assert_eq!(framework(&deps(&["serde"])), None);
        assert_eq!(framework(&deps(&["morf", "moose"])), Some(Framework::Moose));
    }

    /// A plugin in a monorepo builds on the root's pinned toolchain: the
    /// adapter carries the nearest toolchain file at or above the plugin's
    /// workspace, and a plugin's own pin wins over the root's.
    #[test]
    fn adapter_takes_the_nearest_toolchain_up_to_the_monorepo_root() {
        let tmp = std::env::temp_dir().join(format!("morf-cut-toolchain-{}", std::process::id()));
        let (repo, out) = (tmp.join("repo"), tmp.join("adapter"));
        let ws = repo.join("plugins/p");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        let root_pin = "[toolchain]\nchannel = \"nightly-root\"\n";
        std::fs::write(repo.join("rust-toolchain.toml"), root_pin).unwrap();
        let mut p = detect(&fixture("moose")).unwrap();
        p.workspace_root = ws.clone();
        let root = morf_root();
        let pinned = |p: &Plugin| {
            write_adapter(&out, p, &root, &[], &[]).unwrap();
            std::fs::read_to_string(out.join("rust-toolchain.toml")).ok()
        };
        assert_eq!(pinned(&p).as_deref(), Some(root_pin));
        let own_pin = "[toolchain]\nchannel = \"nightly-own\"\n";
        std::fs::write(ws.join("rust-toolchain.toml"), own_pin).unwrap();
        assert_eq!(pinned(&p).as_deref(), Some(own_pin));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
