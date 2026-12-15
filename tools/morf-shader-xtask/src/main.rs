#![forbid(unsafe_code)]

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use morf_shader_xtask::{LOCKFILE_NAME, SHADERS_DIR_NAME, check_bake_bundle, write_bake_bundle};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Bake,
    Check,
}

fn parse_args() -> Result<(Mode, PathBuf), String> {
    let mut mode = Mode::Bake;
    let mut root: Option<PathBuf> = None;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bake" => mode = Mode::Bake,
            "--check" => mode = Mode::Check,
            "--root" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--root requires a directory path".to_owned())?;
                root = Some(PathBuf::from(value));
            }
            "--help" | "-h" => {
                return Err("usage: morf-shader-xtask [--bake | --check] [--root <dir>]".to_owned());
            }
            other => {
                return Err(format!(
                    "unrecognized argument `{other}` (expected --bake, --check, or --root <dir>)"
                ));
            }
        }
    }

    let resolved_root = match root {
        Some(path) => path,
        None => {
            let cwd = env::current_dir().map_err(|err| format!("failed to read cwd: {err}"))?;
            if cwd.join(SHADERS_DIR_NAME).is_dir() {
                cwd
            } else {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            }
        }
    };

    Ok((mode, resolved_root))
}

fn main() -> ExitCode {
    let (mode, root) = match parse_args() {
        Ok(parsed) => parsed,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::FAILURE;
        }
    };

    match mode {
        Mode::Bake => match write_bake_bundle(&root) {
            Ok(bundle) => {
                println!(
                    "baked {} shader(s) ({} generated files + {LOCKFILE_NAME})",
                    bundle.shaders.len(),
                    bundle.generated_files.len(),
                );
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Mode::Check => match check_bake_bundle(&root) {
            Ok(bundle) => {
                println!(
                    "shader check clean: {} shader(s) ({} files + {LOCKFILE_NAME})",
                    bundle.shaders.len(),
                    bundle.generated_files.len(),
                );
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
    }
}
