//! Where a review runs.

use std::path::PathBuf;

use tribunal_context::exec::Tools;
use tribunal_context::operator::OperatorEnv;

/// Where the run executes.
#[derive(Debug, Clone)]
pub struct Runtime {
    pub plugin_root: PathBuf,
    pub tmpdir: String,
    pub tools: Tools,
    pub operator: OperatorEnv,
    /// Where `metrics.jsonl` lives.
    pub data_dir: PathBuf,
}
