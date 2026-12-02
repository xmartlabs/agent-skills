//! `--lens-mode units` through `run_review`: a scripted `gh`, a fake agent,
//! no model and no network.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::json;
use tribunal_agent::FakeAgent;
use tribunal_context::exec::Tools;
use tribunal_context::operator::OperatorEnv;
use tribunal_pipeline::context::{LensMode, RunArgs, Runtime};
use tribunal_pipeline::run::{run_review, DispatchPolicy};

fn test_gh() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.parent()
        .and_then(Path::parent)
        .unwrap()
        .join(format!("tribunal-test-gh{}", std::env::consts::EXE_SUFFIX))
}

fn runtime(name: &str, reviewer: &str) -> (Runtime, RunArgs, PathBuf) {
    let root = std::env::temp_dir().join(format!("tribunal-units-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("tmp")).unwrap();
    let profile = root.join("profile.json");
    std::fs::write(
        &profile,
        json!({
            "schemaVersion": 1, "project": "widgets", "repo": "acme/web-app",
            "reviewer": reviewer, "baseBranch": "main", "deployBranches": [],
            "foci": {
                "correctness": "correctness and logic",
                "dataContract": "data contracts",
                "security": "security and authorization",
                "performance": "performance",
                "errorHandling": "error handling",
            },
            "highRiskSurface": "auth", "riskPaths": [], "crossRepoAnchors": [],
        })
        .to_string(),
    )
    .unwrap();
    let recordings = root.join("gh.json");
    std::fs::write(
        &recordings,
        json!({"calls": [
            {"args": ["pr", "view", "7", "--repo", "acme/web-app", "--json", "baseRefName", "--jq", ".baseRefName"],
             "stdout": "main\n", "stderr": "", "code": 0},
            {"args": ["api", "repos/acme/web-app", "--jq", ".private"],
             "stdout": "true\n", "stderr": "", "code": 0},
        ]})
        .to_string(),
    )
    .unwrap();
    let rt = Runtime {
        plugin_root: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.."),
        tmpdir: root.join("tmp").to_string_lossy().into_owned(),
        tools: Tools {
            gh: test_gh().to_string_lossy().into_owned(),
            env: vec![
                (OsString::from("TRIBUNAL_TEST_GH"), OsString::new()),
                (OsString::from("GH_RECORDINGS"), recordings.into_os_string()),
            ],
            ..Tools::default()
        },
        operator: OperatorEnv {
            review_harness_config: None,
            home: root.to_string_lossy().into_owned(),
            cwd: root.clone(),
        },
        data_dir: root.join("data"),
    };
    let args = RunArgs {
        pr: "7".into(),
        repo: "acme/web-app".into(),
        profile: profile.to_string_lossy().into_owned(),
        lens_mode: LensMode::Units,
        ..RunArgs::default()
    };
    (rt, args, root)
}

#[tokio::test]
async fn a_units_run_on_a_backend_profile_stops_before_any_dispatch() {
    let (rt, args, root) = runtime("refused", "backend");
    let fake = FakeAgent::new();
    let mut logs = Vec::new();
    let err = run_review(&fake, &rt, &args, &DispatchPolicy::default(), &mut logs)
        .await
        .unwrap_err();
    assert!(err.contains("--lens-mode units"), "{err}");
    assert!(err.contains("reviewer is backend"), "{err}");
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    let _ = std::fs::remove_dir_all(&root);
}
