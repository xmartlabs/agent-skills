//! What a review reads and writes outside the model: the PR and its thread,
//! the head worktree, the parsers behind the pre-existing label, the ledger,
//! posting, `compare` and the corpus. Modules ported from scripts keep their
//! differential tests against recorded goldens.

pub mod ast_bindings;
pub mod compare;
pub mod corpus;
pub mod exec;
pub mod fetch_pr_context;
pub mod head_worktree;
pub mod import_adjacency;
pub mod inflight;
pub mod ledger;
pub mod local_context;
pub mod operator;
pub mod post_footer;
pub mod post_review;
pub mod proc;
pub mod ts_scan;
