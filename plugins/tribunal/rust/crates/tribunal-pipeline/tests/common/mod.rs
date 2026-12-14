//! What the pipeline's end-to-end tests share.

use std::path::{Path, PathBuf};

/// The recorded `gh` belongs to `tribunal-context`, so a test run of this
/// package alone (`cargo test -p tribunal-pipeline`, or cargo-mutants) does
/// not build it: it is built here once when it is missing, with the profile
/// whose directory this test runs from.
pub fn test_gh() -> PathBuf {
    static BUILT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BUILT
        .get_or_init(|| {
            let exe = std::env::current_exe().unwrap();
            let dir = exe.parent().and_then(Path::parent).unwrap();
            let gh = dir.join(format!("tribunal-test-gh{}", std::env::consts::EXE_SUFFIX));
            if !gh.exists() {
                let profile = match dir.file_name().and_then(|n| n.to_str()) {
                    Some("debug") | None => "dev",
                    Some(p) => p,
                };
                let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
                let status = std::process::Command::new(cargo)
                    .args([
                        "build",
                        "-p",
                        "tribunal-context",
                        "--bin",
                        "tribunal-test-gh",
                        "--locked",
                        "--profile",
                        profile,
                    ])
                    .status()
                    .expect("run cargo build for tribunal-test-gh");
                assert!(status.success(), "cargo build tribunal-test-gh: {status}");
                assert!(
                    gh.exists(),
                    "{} is missing after the build (a --target run puts it elsewhere): \
                     build it with the same flags as this test run",
                    gh.display()
                );
            }
            gh
        })
        .clone()
}
