// src/security/mod.rs
pub mod approvals;
pub mod identity;
pub mod policy;

pub use approvals::{ApprovalDecision, ApprovalVote};
pub use identity::{IdentityContext, TrustSource};
pub use policy::{
    ApprovalRequired, Capability, Denied, PolicyDecision, PolicyError, SecurityPolicy,
};