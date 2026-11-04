// src/skills/mod.rs
pub mod builtin;
pub mod catalog;
pub mod coding;
pub mod executor;
pub mod file_ops;
pub mod gate;
pub mod lifecycle;
pub mod path_guard;
pub mod sandbox;
pub mod types;
pub mod verifier;
pub mod workspace_types;

pub use builtin::*;
pub use catalog::*;
pub use coding::{
    register_stage11_workspace_skills, CodePatchApplyArgs, CodePatchApplyResult,
    CodePatchApplySkill, CodePatchFileInput, CodePatchProposeArgs, CodePatchProposeSkill,
    CodeReadRangeArgs, CodeReadRangeResult, CodeReadRangeSkill, CodeRunTestProfileArgs,
    CodeRunTestProfileSkill, CodeSearchArgs, CodeSearchMatchDto, CodeSearchResult, CodeSearchSkill,
    CodeSymbolItemDto, CodeSymbolsArgs, CodeSymbolsResult, CodeSymbolsSkill, CodeTreeArgs,
    CodeTreeEntryDto, CodeTreeResult, CodeTreeSkill,
};
pub use executor::{CompletedToolCall, SkillExecutor};
pub use file_ops::{
    apply_multi_file_patch, apply_single_file_patch, compute_unified_diff,
    prepare_multi_file_patch, prepare_single_file_patch, quarantine_delete_file,
    FsApplyPatchSkill, FsDeleteSkill, FsDeleteSkillArgs, FsListEntryDto, FsListSkill,
    FsListSkillArgs, FsListSkillResult, FsPatchSkillArgs, FsPatchSkillResult, FsReadSkill,
    FsReadSkillArgs, FsReadSkillResult, EMPTY_NEW_FILE_BASE_HASH,
};
pub use gate::{GateMode, PassThroughGate, PublicationGate, ResponsePolicy};
pub use lifecycle::{
    OperationLifecycleState, OperationLifecycleStep, OperationLifecycleTracker,
};
pub use path_guard::{
    inspect_open_file_identity, is_cap_metadata_reparse_or_symlink,
    is_std_metadata_reparse_or_symlink, read_verified_utf8_file, sha256_bytes_hex,
    FileHandleIdentity, VerifiedWorkspacePath, WorkspacePathGuard,
    WINDOWS_FILE_ATTRIBUTE_REPARSE_POINT,
};
pub use sandbox::{
    build_sanitized_environment, is_forbidden_secret_or_home_env_key, validate_test_filter_arg,
    ScriptedSandboxRunner, WindowsJobSandboxRunner,
};
#[cfg(windows)]
pub use sandbox::WindowsJobObjectGuard;
pub use types::{
    contains_forbidden_control_or_traversal, validate_value_against_schema, ApprovalRequirement,
    EchoReadOnlyTestSkill, IdempotencyCapabilities, ObservedEffect, ResolvedTarget,
    ResponseSegment, Retryability, SideEffectClass, Skill, SkillContext, SkillDescriptor,
    SkillError, SkillEvidenceRef, SkillExecutionOutput, SkillExecutionResult, SkillResultLimits,
    SkillRetryPolicy, SkillRiskClass, SkillSmokeTestCase, SpeechPolicy, ToolCandidate,
    VerificationState,
};
pub use verifier::{
    ClaimVerifier, KnownSourceRecord, VerificationContext, VerificationReport,
    VerificationViolation,
};
pub use workspace_types::*;