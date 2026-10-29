// src/security/mod.rs
pub mod approvals;
pub mod identity;
pub mod policy;

pub use approvals::{
    canonicalize_json_str, canonicalize_json_value, sha256_hex, ApprovalChannelSource,
    ApprovalDecision, ApprovalManager, ApprovalPayload, ApprovalPreview, ApprovalVote,
    PostApprovalCheckInput,
};
pub use identity::{IdentityContext, TrustSource};
pub use policy::{
    ApprovalRequired, Capability, Denied, PolicyDecision, PolicyError, SecurityPolicy,
};