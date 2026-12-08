//! The review pipeline: what the workflow's phases do between the decision
//! regions, run natively. Context modules come from `tribunal-context`, the
//! decisions from `tribunal-core`, and every model call goes through
//! `tribunal-agent`.

pub mod agent_def;
pub mod anchor_repair;
pub mod context;
pub mod corpus_read;
pub mod cost_report;
pub mod coverage_report;
pub mod decisions;
pub mod live;
pub mod metrics;
pub mod needs_human;
pub mod operator_override;
pub mod panel;
pub mod panel_only;
pub mod panel_prompts;
pub mod persist;
pub mod plain_parts;
pub mod plain_report;
pub mod plain_rereview;
pub mod plan;
pub mod post;
pub mod pre_decided;
pub mod pre_existing;
pub mod prompts;
pub mod questions;
pub mod review;
pub mod run;
pub mod run_metrics;
pub mod schemas;
pub mod selfcheck;
pub mod split;
pub mod synthesize;
pub mod verdict_basis;
pub mod verify;
