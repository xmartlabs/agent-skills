//! The context phase of a review: the repo's profile, conventions and
//! methodology, the PR and its thread, the incremental baseline and the
//! dependents block. Each module ports one script from
//! `skills/review-pr/scripts/` or `lib/`, and its differential test runs the
//! script and the port against the same recorded `gh`.

pub mod ast_bindings;
pub mod attention_facts;
pub mod blast_radius;
pub mod compare;
pub mod corpus;
pub mod exec;
pub mod fetch_pr_context;
pub mod head_worktree;
pub mod import_adjacency;
pub mod inflight;
pub mod js_engine;
pub mod ledger;
pub mod operator;
pub mod post_footer;
pub mod post_review;
pub mod proc;
pub mod typescript_fallback;
