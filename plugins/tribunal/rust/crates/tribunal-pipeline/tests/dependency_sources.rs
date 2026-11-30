//! A profile's `dependencySources` reaches the methodology every reviewer
//! reads and the row records it; a profile without it changes neither.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tribunal_context::exec::Tools;
use tribunal_context::load_profile::sha256_hex_bytes;
use tribunal_context::operator::OperatorEnv;
use tribunal_pipeline::context::{add_dependency_sources, Runtime};
use tribunal_pipeline::metrics::{metrics_row, MetricsScope};

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch(tag: &str) -> Scratch {
    let d = std::env::temp_dir().join(format!("tribunal-depsrc-it-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Scratch(d)
}

fn runtime(root: &Path, tools: Tools) -> Runtime {
    Runtime {
        plugin_root: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.."),
        tmpdir: root.join("tmp").to_string_lossy().into_owned(),
        tools,
        operator: OperatorEnv {
            review_harness_config: None,
            home: root.to_string_lossy().into_owned(),
            cwd: root.to_path_buf(),
        },
        data_dir: root.join("data"),
    }
}

fn profile(deps: Option<Value>) -> Value {
    let mut p = json!({"schemaVersion": 1, "project": "Acme", "repo": "acme/web-app", "reviewer": "python"});
    if let Some(d) = deps {
        p["dependencySources"] = d;
    }
    p
}

const METHODOLOGY: &str = "# Methodology\n\nRead the diff.\n";

#[tokio::test]
async fn without_the_field_nothing_changes() {
    let s = scratch("none");
    let m = s.0.join("reviewer-method.txt");
    std::fs::write(&m, METHODOLOGY).unwrap();
    let rt = runtime(
        &s.0,
        Tools {
            curl: "/nonexistent/curl".into(),
            ..Tools::default()
        },
    );
    let mut logs = Vec::new();
    let pin = json!({"ok": true, "path": s.0.to_string_lossy()});
    let got = add_dependency_sources(
        &rt,
        &profile(None),
        &pin,
        &m.to_string_lossy(),
        ("acme/web-app", "7"),
        &mut logs,
    )
    .await
    .unwrap();
    assert_eq!(got, None);
    assert_eq!(std::fs::read_to_string(&m).unwrap(), METHODOLOGY);
    assert!(logs.is_empty());
    let row = metrics_row(&MetricsScope::default()).unwrap();
    assert!(
        row.get("dependencySources").is_none(),
        "absent from the row"
    );
}

#[tokio::test]
async fn without_a_pinned_checkout_the_row_says_so_and_the_methodology_stays() {
    let s = scratch("nopin");
    let m = s.0.join("reviewer-method.txt");
    std::fs::write(&m, METHODOLOGY).unwrap();
    let rt = runtime(&s.0, Tools::default());
    let mut logs = Vec::new();
    let deps = json!({"lockfile": "uv.lock", "packages": ["examplesdk"]});
    let got = add_dependency_sources(
        &rt,
        &profile(Some(deps)),
        &json!({"ok": false, "path": null}),
        &m.to_string_lossy(),
        ("acme/web-app", "7"),
        &mut logs,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(got["reason"], json!("no-pinned-checkout"));
    assert_eq!(std::fs::read_to_string(&m).unwrap(), METHODOLOGY);
}

/// A one-entry stored zip.
fn wheel(name: &str, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(0x0403_4b50u32.to_le_bytes());
    out.extend([20, 0, 0, 0, 0, 0]);
    out.extend([0; 8]);
    out.extend((data.len() as u32).to_le_bytes());
    out.extend((data.len() as u32).to_le_bytes());
    out.extend((name.len() as u16).to_le_bytes());
    out.extend([0, 0]);
    out.extend(name.as_bytes());
    out.extend(data);
    let at = out.len() as u32;
    let mut c = Vec::new();
    c.extend(0x0201_4b50u32.to_le_bytes());
    c.extend([20, 0, 20, 0, 0, 0, 0, 0]);
    c.extend([0; 8]);
    c.extend((data.len() as u32).to_le_bytes());
    c.extend((data.len() as u32).to_le_bytes());
    c.extend((name.len() as u16).to_le_bytes());
    c.extend([0; 12]);
    c.extend(0u32.to_le_bytes());
    c.extend(name.as_bytes());
    out.extend(&c);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0, 0, 0, 0, 1, 0, 1, 0]);
    out.extend((c.len() as u32).to_le_bytes());
    out.extend(at.to_le_bytes());
    out.extend([0, 0]);
    out
}

/// A stand-in `gh` that answers the base commit and serves `base` as the lock
/// at that commit, logging each call.
#[cfg(unix)]
fn fake_gh(dir: &Path, base: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let gh = dir.join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in *baseRefOid*) echo b0b0;; *contents/uv.lock?ref=b0b0*) cat '{}' || exit 1;; *) exit 1;; esac\n",
            dir.join("gh.calls").display(),
            base.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    gh.to_string_lossy().into_owned()
}

#[cfg(unix)]
#[tokio::test]
async fn a_named_package_is_unpacked_and_the_methodology_points_at_it() {
    use std::os::unix::fs::PermissionsExt;
    let s = scratch("named");
    let head = s.0.join("head");
    std::fs::create_dir_all(&head).unwrap();
    let z = wheel(
        "examplesdk/model.py",
        b"class ListRequest:\n    marker = None\n",
    );
    let sha = sha256_hex_bytes(&z);
    let lock = format!(
        "version = 1\n\n[[package]]\nname = \"examplesdk\"\nversion = \"1.0\"\nwheels = [\n    {{ url = \"https://files.pythonhosted.org/packages/x/examplesdk-1.0-py3-none-any.whl\", hash = \"sha256:{sha}\", size = {} }},\n]\n",
        z.len()
    );
    std::fs::write(head.join("uv.lock"), lock).unwrap();
    let file = s.0.join("w.whl");
    std::fs::write(&file, &z).unwrap();
    let curl = s.0.join("curl");
    std::fs::write(
        &curl,
        format!(
            "#!/bin/sh\nwhile [ $# -gt 1 ]; do if [ \"$1\" = --output ]; then out=\"$2\"; fi; shift; done\ncp '{}' \"$out\"\n",
            file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o755)).unwrap();
    let base = s.0.join("base.lock");
    std::fs::copy(head.join("uv.lock"), &base).unwrap();
    let rt = runtime(
        &s.0,
        Tools {
            curl: curl.to_string_lossy().into_owned(),
            gh: fake_gh(&s.0, &base),
            ..Tools::default()
        },
    );
    let m = s.0.join("reviewer-method.txt");
    std::fs::write(&m, METHODOLOGY).unwrap();
    let mut logs = Vec::new();
    let deps = json!({"lockfile": "uv.lock", "packages": ["examplesdk"]});
    let row = add_dependency_sources(
        &rt,
        &profile(Some(deps)),
        &json!({"ok": true, "path": head.to_string_lossy()}),
        &m.to_string_lossy(),
        ("acme/web-app", "7"),
        &mut logs,
    )
    .await
    .unwrap()
    .unwrap();
    let fetched = row["fetched"].as_array().unwrap();
    assert_eq!(fetched.len(), 1, "{row}");
    let path = fetched[0]["path"].as_str().unwrap();
    assert!(path.starts_with(&*rt.data_dir.join("dependency-sources").to_string_lossy()));
    assert!(
        std::fs::read_to_string(Path::new(path).join("examplesdk/model.py"))
            .unwrap()
            .contains("marker = None")
    );
    let text = std::fs::read_to_string(&m).unwrap();
    assert!(
        text.starts_with(METHODOLOGY),
        "the methodology is kept and extended"
    );
    assert!(text.contains("DEPENDENCY SOURCES: "));
    assert!(text.contains(&format!("- examplesdk 1.0 at {path}")));
    let out = metrics_row(&MetricsScope {
        dependency_sources: row.clone(),
        ..MetricsScope::default()
    })
    .unwrap();
    assert_eq!(out["dependencySources"], row);
}

#[cfg(unix)]
#[tokio::test]
async fn without_the_base_lock_nothing_is_made_readable() {
    let s = scratch("nobase");
    let head = s.0.join("head");
    std::fs::create_dir_all(&head).unwrap();
    std::fs::write(
        head.join("uv.lock"),
        "version = 1\n\n[[package]]\nname = \"examplesdk\"\nversion = \"1.0\"\n",
    )
    .unwrap();
    let rt = runtime(
        &s.0,
        Tools {
            curl: "/nonexistent/curl".into(),
            gh: fake_gh(&s.0, &s.0.join("no-such.lock")),
            ..Tools::default()
        },
    );
    let m = s.0.join("reviewer-method.txt");
    std::fs::write(&m, METHODOLOGY).unwrap();
    let mut logs = Vec::new();
    let deps = json!({"lockfile": "uv.lock", "packages": ["examplesdk"]});
    let row = add_dependency_sources(
        &rt,
        &profile(Some(deps)),
        &json!({"ok": true, "path": head.to_string_lossy()}),
        &m.to_string_lossy(),
        ("acme/web-app", "7"),
        &mut logs,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(row["baseLock"], json!("unread"), "{row}");
    assert_eq!(std::fs::read_to_string(&m).unwrap(), METHODOLOGY);
    assert!(
        logs.iter()
            .any(|l| l.contains("could not be read at the PR's base")),
        "{logs:?}"
    );
}

#[tokio::test]
async fn a_malformed_field_is_ignored_with_a_warning() {
    let s = scratch("invalid");
    let m = s.0.join("reviewer-method.txt");
    std::fs::write(&m, METHODOLOGY).unwrap();
    let rt = runtime(
        &s.0,
        Tools {
            curl: "/nonexistent/curl".into(),
            gh: "/nonexistent/gh".into(),
            ..Tools::default()
        },
    );
    let mut logs = Vec::new();
    let deps = json!({"lockfile": "../uv.lock", "packages": ["examplesdk"]});
    let row = add_dependency_sources(
        &rt,
        &profile(Some(deps)),
        &json!({"ok": true, "path": s.0.to_string_lossy()}),
        &m.to_string_lossy(),
        ("acme/web-app", "7"),
        &mut logs,
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        row["invalid"][0].as_str().unwrap().contains("lockfile"),
        "{row}"
    );
    assert_eq!(std::fs::read_to_string(&m).unwrap(), METHODOLOGY);
    assert!(
        logs.iter()
            .any(|l| l.starts_with("dependencySources ignored")),
        "{logs:?}"
    );
}
