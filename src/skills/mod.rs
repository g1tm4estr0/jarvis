// src/skills/mod.rs
pub mod builtin;
pub mod catalog;
pub mod executor;
pub mod gate;
pub mod types;

pub use builtin::{
    register_v1_builtin_catalog, JobsListArgs, JobsListPlaceholderSkill, JobsListResult,
    SkillsSearchArgs, SkillsSearchResult, SkillsSearchSkill, TelegramNotifyOwnerArgs,
    TelegramNotifyOwnerPlaceholderSkill, TelegramNotifyOwnerResult, WebLookupExcerptDto,
    WebLookupSkill, WebLookupSkillArgs, WebLookupSkillResult, WebLookupSourceDto, WikiReadArgs,
    WikiReadResult, WikiReadSectionDto, WikiReadSkill, WikiSearchArgs, WikiSearchHitDto,
    WikiSearchResult, WikiSearchSkill,
};
pub use catalog::{
    SelectedSkillSchema, SkillCatalog, SkillCatalogSearchHit, SkillCatalogSearchRequest,
    SkillSemanticSearchAdapter,
};
pub use executor::{CompletedToolCall, SkillExecutor};
pub use gate::{GateMode, PassThroughGate};
pub use types::{
    contains_forbidden_control_or_traversal, validate_value_against_schema, ApprovalRequirement,
    EchoReadOnlyTestSkill, IdempotencyCapabilities, ObservedEffect, ResolvedTarget,
    ResponseSegment, Retryability, SideEffectClass, Skill, SkillContext, SkillDescriptor,
    SkillError, SkillEvidenceRef, SkillExecutionOutput, SkillExecutionResult, SkillResultLimits,
    SkillRetryPolicy, SkillRiskClass, SkillSmokeTestCase, SpeechPolicy, ToolCandidate,
    VerificationState,
};