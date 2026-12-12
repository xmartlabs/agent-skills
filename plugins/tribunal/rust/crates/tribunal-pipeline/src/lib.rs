//! The plain reviewer: one reviewer per part of a pull request's diff, the
//! re-review of earlier findings, and the report.

pub mod agent_def;
pub mod context;
pub mod corpus_read;
pub mod needs_human;
pub mod plain_parts;
pub mod plain_report;
pub mod plain_rereview;
pub mod pre_existing;
pub mod schemas;
pub mod util;
