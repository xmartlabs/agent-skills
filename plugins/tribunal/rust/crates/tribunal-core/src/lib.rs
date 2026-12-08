//! The tribunal review engine: the pipeline's decision logic, ported from the
//! marked regions of `workflow-src/tribunal.js`. Each module names the region
//! it replaces, and `tests/differential.rs` runs both on the same inputs.

pub mod evidence;
pub mod js;
pub mod lang;
pub mod lens;
pub mod profile;
pub mod report;
