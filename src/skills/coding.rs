// src/skills/coding.rs
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use ignore::WalkBuilder;
use schemars::{schema_for, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::core::request::OperationOutcome;
use crate::error::CoreError;
use crate::security::approvals::ApprovalPreview;
use crate::security::policy::Capability;
use crate::skills::file_ops::{
    apply_multi_file_patch, prepare_multi_file_patch, prepare_single_file_patch,
};
use crate::skills::path_guard::{
    is_std_metadata_reparse_or_symlink, read_verified_utf8_file, sha256_bytes_hex,
    WorkspacePathGuard,
};
use crate::skills::sandbox::validate_test_filter_arg;
use crate::skills::types::{
    truncate_utf8_bytes, ApprovalRequirement, IdempotencyCapabilities, ObservedEffect,
    ResolvedTarget, Retryability, SideEffectClass, Skill, SkillContext, SkillDescriptor,
    SkillResultLimits, SkillRetryPolicy, SkillRiskClass, SkillSmokeTestCase,
    SkillExecutionOutput,
};
use crate::skills::workspace_types::{
    BackupPolicy, FileCapabilityKind, MultiFilePatchProposal, ProcessSandboxRunner,
    SandboxExecutionMode, SandboxExecutionReport, SandboxLimitsConfig, SingleFilePatchProposal,
    SymbolBackendKind, TestProfileSpec, WorkspaceSkillsConfig,
};

fn schema_of<T: JsonSchema>() -> Value {
    serde_json::to_value(&schema_for!(T)).unwrap_or_else(|_| json!({ "type": "object" }))
}

// ============================================================================
// 1. `code.tree` — ограниченный обход дерева с `.gitignore` (`ignore` crate)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeTreeArgs {
    pub root_id: String,
    #[serde(default)]
    pub subpath: Option<String>,
    #[serde(default)]
    pub max_depth: Option<usize>,
    #[serde(default)]
    pub max_entries: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeTreeEntryDto {
    pub relative_path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeTreeResult {
    pub root_id: String,
    pub entries: Vec<CodeTreeEntryDto>,
    pub skipped_reparse_points: usize,
    pub truncated: bool,
}

pub struct CodeTreeSkill {
    descriptor: SkillDescriptor,
    guard: Arc<WorkspacePathGuard>,
    max_depth_cap: usize,
    max_entries_cap: usize,
}

impl CodeTreeSkill {
    pub fn new(guard: Arc<WorkspacePathGuard>, max_depth_cap: usize, max_entries_cap: usize) -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::FsList);
        Self {
            descriptor: SkillDescriptor {
                name: "code.tree".to_string(),
                description: "Ограниченный обход дерева файлов проекта с учётом .gitignore и пропуском симлинков/reparse points".to_string(),
                required_capability: Capability::FsList,
                risk_class: SkillRiskClass::ReadOnly,
                read_only: true,
                parameters_json_schema: schema_of::<CodeTreeArgs>(),
                id: "code.tree".to_string(),
                version: "1.0.0".to_string(),
                semantic_description: "Возвращает ограниченное дерево файлов и каталогов внутри разрешённого корня с учётом правил .gitignore.".to_string(),
                aliases: vec!["workspace_tree".to_string(), "дерево_проекта".to_string()],
                intent_examples: vec!["покажи структуру файлов проекта".to_string()],
                result_json_schema: schema_of::<CodeTreeResult>(),
                capabilities,
                side_effect_class: SideEffectClass::ReadOnly,
                timeout_ms: 5_000,
                retry_policy: SkillRetryPolicy::no_retry(),
                idempotency: IdempotencyCapabilities::pure_read_only(),
                approval_requirement: ApprovalRequirement::Never,
                result_limits: SkillResultLimits {
                    max_output_bytes: 32 * 1024,
                    max_items: max_entries_cap.max(1),
                },
                test_cases: vec![SkillSmokeTestCase {
                    name: "valid_tree".to_string(),
                    args_json: json!({ "root_id": "workspace", "max_depth": 3 }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                }],
            },
            guard,
            max_depth_cap,
            max_entries_cap,
        }
    }
}

impl Skill for CodeTreeSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let args: CodeTreeArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        if args.root_id.trim().is_empty() {
            return Err("root_id cannot be empty".to_string());
        }
        if matches!(args.max_depth, Some(0)) || matches!(args.max_entries, Some(0)) {
            return Err("max_depth and max_entries must be > 0 when specified".to_string());
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let args: CodeTreeArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        let sub = args.subpath.as_deref().unwrap_or(".");
        let (_, canon_root, rel, _) = self
            .guard
            .resolve_directory_in_root(&args.root_id, sub, FileCapabilityKind::List)
            .map_err(|e| e.to_string())?;
        let disp = dunce::simplified(&canon_root.join(&rel)).display().to_string();
        Ok(vec![ResolvedTarget {
            kind: "workspace_directory".to_string(),
            identifier: format!("{}:{}", args.root_id, rel.display()),
            summary: format!("Обход дерева каталога {disp}"),
        }])
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let args: CodeTreeArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let sub = args.subpath.as_deref().unwrap_or(".");
            let (spec, canon_root, rel_sub, _) = self
                .guard
                .resolve_directory_in_root(&args.root_id, sub, FileCapabilityKind::List)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;

            let start_dir = canon_root.join(&rel_sub);
            let depth = args
                .max_depth
                .unwrap_or(self.max_depth_cap)
                .min(self.max_depth_cap);
            let limit = args
                .max_entries
                .unwrap_or(self.max_entries_cap)
                .min(self.max_entries_cap);

            let walker = WalkBuilder::new(&start_dir)
                .follow_links(false)
                .git_ignore(true)
                .hidden(true)
                .max_depth(Some(depth))
                .max_filesize(Some(spec.max_file_bytes as u64))
                .build();

            let mut entries = Vec::new();
            let mut skipped_reparse = 0usize;
            let mut truncated = false;

            for item in walker.flatten() {
                if ctx.cancel_token.is_cancelled() {
                    return Err(CoreError::Cancelled);
                }
                let path = item.path();
                if path == start_dir {
                    continue;
                }
                let Ok(meta) = fs::symlink_metadata(path) else {
                    continue;
                };
                if is_std_metadata_reparse_or_symlink(&meta) {
                    skipped_reparse += 1;
                    continue;
                }
                let Ok(rel) = path.strip_prefix(&canon_root) else {
                    continue;
                };
                if entries.len() >= limit {
                    truncated = true;
                    break;
                }
                entries.push(CodeTreeEntryDto {
                    relative_path: rel.to_string_lossy().replace('\\', "/"),
                    is_dir: meta.is_dir(),
                    size_bytes: if meta.is_file() { meta.len() } else { 0 },
                });
            }

            let res = CodeTreeResult {
                root_id: spec.root_id,
                entries,
                skipped_reparse_points: skipped_reparse,
                truncated,
            };
            let structured = serde_json::to_value(&res)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            Ok(SkillExecutionOutput {
                content: serde_json::to_string(&structured).unwrap_or_default(),
                contains_external_claims: false,
                structured_output: Some(structured),
                outcome: OperationOutcome::Succeeded,
                provider_reference: Some("ignore_walk_builder".to_string()),
                observed_effect: ObservedEffect::ReadItems {
                    count: res.entries.len(),
                },
                safe_summary: format!(
                    "code.tree '{}': {} элементов (skipped_reparse={}, truncated={})",
                    res.root_id,
                    res.entries.len(),
                    res.skipped_reparse_points,
                    res.truncated
                ),
                retryability: Retryability::Retryable,
                evidence: Vec::new(),
            })
        })
    }
}

// ============================================================================
// 2. `code.read_range` — целевое чтение диапазона строк с возвратом `base_sha256`
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeReadRangeArgs {
    pub root_id: String,
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeReadRangeResult {
    pub display_path: String,
    pub base_sha256: String,
    pub total_lines: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub snippet: String,
    pub disallow_automatic_external_forwarding: bool,
}

pub struct CodeReadRangeSkill {
    descriptor: SkillDescriptor,
    guard: Arc<WorkspacePathGuard>,
}

impl CodeReadRangeSkill {
    pub fn new(guard: Arc<WorkspacePathGuard>) -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::FsRead);
        Self {
            descriptor: SkillDescriptor {
                name: "code.read_range".to_string(),
                description: "Целевое чтение диапазона строк исходного файла с возвратом base_sha256".to_string(),
                required_capability: Capability::FsRead,
                risk_class: SkillRiskClass::ReadOnly,
                read_only: true,
                parameters_json_schema: schema_of::<CodeReadRangeArgs>(),
                id: "code.read_range".to_string(),
                version: "1.0.0".to_string(),
                semantic_description: "Читает указанный диапазон строк [start_line..=end_line] файла внутри разрешённого корня и возвращает base_sha256.".to_string(),
                aliases: vec!["read_lines".to_string(), "прочитать_строки_кода".to_string()],
                intent_examples: vec!["покажи строки 10..50 файла src/lib.rs".to_string()],
                result_json_schema: schema_of::<CodeReadRangeResult>(),
                capabilities,
                side_effect_class: SideEffectClass::ReadOnly,
                timeout_ms: 4_000,
                retry_policy: SkillRetryPolicy::no_retry(),
                idempotency: IdempotencyCapabilities::pure_read_only(),
                approval_requirement: ApprovalRequirement::ConditionalPolicy,
                result_limits: SkillResultLimits::default(),
                test_cases: vec![SkillSmokeTestCase {
                    name: "valid_range".to_string(),
                    args_json: json!({
                        "root_id": "workspace",
                        "path": "src/lib.rs",
                        "start_line": 1,
                        "end_line": 40
                    }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                }],
            },
            guard,
        }
    }
}

impl Skill for CodeReadRangeSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn requires_approval_for_call(&self, validated_args: &Value) -> bool {
        let root_id = validated_args
            .get("root_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        self.guard
            .get_root(root_id)
            .map(|r| r.sensitive_read)
            .unwrap_or(false)
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let args: CodeReadRangeArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        if args.start_line == 0 || args.end_line < args.start_line {
            return Err("start_line must be >= 1 and end_line >= start_line".to_string());
        }
        if args.end_line - args.start_line > 400 {
            return Err("line range cannot exceed 400 lines per call".to_string());
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let args: CodeReadRangeArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        let verified = self
            .guard
            .resolve_file_in_root(&args.root_id, &args.path, FileCapabilityKind::Read, false)
            .map_err(|e| e.to_string())?;
        Ok(vec![ResolvedTarget {
            kind: "workspace_code_range".to_string(),
            identifier: format!(
                "{}:{}:{}-{}",
                verified.root_id, verified.normalized_relative_str, args.start_line, args.end_line
            ),
            summary: format!(
                "Чтение строк {}..={} из {}",
                args.start_line, args.end_line, verified.display_full_path
            ),
        }])
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        _ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let args: CodeReadRangeArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let verified = self
                .guard
                .resolve_file_in_root(&args.root_id, &args.path, FileCapabilityKind::Read, false)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let (content, sha, _) = read_verified_utf8_file(&verified)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;

            let lines: Vec<&str> = content.lines().collect();
            let total_lines = lines.len();
            let start_idx = args.start_line.saturating_sub(1).min(total_lines);
            let end_idx = args.end_line.min(total_lines);
            let snippet = if start_idx < end_idx {
                lines[start_idx..end_idx].join("\n")
            } else {
                String::new()
            };

            let res = CodeReadRangeResult {
                display_path: verified.display_full_path,
                base_sha256: sha,
                total_lines,
                start_line: args.start_line,
                end_line: end_idx.max(args.start_line),
                snippet,
                disallow_automatic_external_forwarding: true,
            };
            let structured = serde_json::to_value(&res)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            Ok(SkillExecutionOutput {
                content: serde_json::to_string(&structured).unwrap_or_default(),
                contains_external_claims: false,
                structured_output: Some(structured),
                outcome: OperationOutcome::Succeeded,
                provider_reference: Some(format!("sha256:{}", res.base_sha256)),
                observed_effect: ObservedEffect::ReadItems { count: 1 },
                safe_summary: format!(
                    "code.read_range '{}': строки {}..={}",
                    res.display_path, res.start_line, res.end_line
                ),
                retryability: Retryability::Retryable,
                evidence: Vec::new(),
            })
        })
    }
}

// ============================================================================
// 3. `code.search` и 4. `code.symbols`
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeSearchArgs {
    pub root_id: String,
    pub query: String,
    #[serde(default)]
    pub max_matches: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeSearchMatchDto {
    pub relative_path: String,
    pub line_number: usize,
    pub line_excerpt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeSearchResult {
    pub matches: Vec<CodeSearchMatchDto>,
    pub truncated: bool,
}

pub struct CodeSearchSkill {
    descriptor: SkillDescriptor,
    guard: Arc<WorkspacePathGuard>,
    max_matches_cap: usize,
}

impl CodeSearchSkill {
    pub fn new(guard: Arc<WorkspacePathGuard>, max_matches_cap: usize) -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::FsList);
        capabilities.insert(Capability::FsRead);
        Self {
            descriptor: SkillDescriptor {
                name: "code.search".to_string(),
                description: "Ограниченный поиск подстроки или идентификатора по файлам кода внутри разрешённого корня".to_string(),
                required_capability: Capability::FsRead,
                risk_class: SkillRiskClass::ReadOnly,
                read_only: true,
                parameters_json_schema: schema_of::<CodeSearchArgs>(),
                id: "code.search".to_string(),
                version: "1.0.0".to_string(),
                semantic_description: "Ищет вхождения строки в текстовых файлах проекта с учётом .gitignore и пропуском симлинков.".to_string(),
                aliases: vec!["grep_code".to_string(), "поиск_по_коду".to_string()],
                intent_examples: vec!["найди в коде использование функции".to_string()],
                result_json_schema: schema_of::<CodeSearchResult>(),
                capabilities,
                side_effect_class: SideEffectClass::ReadOnly,
                timeout_ms: 6_000,
                retry_policy: SkillRetryPolicy::no_retry(),
                idempotency: IdempotencyCapabilities::pure_read_only(),
                approval_requirement: ApprovalRequirement::ConditionalPolicy,
                result_limits: SkillResultLimits::default(),
                test_cases: vec![SkillSmokeTestCase {
                    name: "valid_code_search".to_string(),
                    args_json: json!({ "root_id": "workspace", "query": "CoreHandle" }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                }],
            },
            guard,
            max_matches_cap,
        }
    }
}

impl Skill for CodeSearchSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn requires_approval_for_call(&self, validated_args: &Value) -> bool {
        let root_id = validated_args
            .get("root_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        self.guard
            .get_root(root_id)
            .map(|r| r.sensitive_read)
            .unwrap_or(false)
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let args: CodeSearchArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        if args.query.trim().is_empty() {
            return Err("query cannot be empty".to_string());
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let args: CodeSearchArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        let _ = self
            .guard
            .resolve_directory_in_root(&args.root_id, ".", FileCapabilityKind::Read)
            .map_err(|e| e.to_string())?;
        Ok(vec![ResolvedTarget {
            kind: "workspace_code_search".to_string(),
            identifier: format!("{}:{}", args.root_id, args.query.trim()),
            summary: format!("Поиск '{}' в корне '{}'", args.query.trim(), args.root_id),
        }])
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let args: CodeSearchArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let (spec, canon_root, _, _) = self
                .guard
                .resolve_directory_in_root(&args.root_id, ".", FileCapabilityKind::Read)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;

            let max_m = args
                .max_matches
                .unwrap_or(self.max_matches_cap)
                .min(self.max_matches_cap);
            let needle = args.query.trim();
            let walker = WalkBuilder::new(&canon_root)
                .follow_links(false)
                .git_ignore(true)
                .hidden(true)
                .max_filesize(Some(spec.max_file_bytes as u64))
                .build();

            let mut matches = Vec::new();
            let mut truncated = false;

            'walk: for entry in walker.flatten() {
                if ctx.cancel_token.is_cancelled() {
                    return Err(CoreError::Cancelled);
                }
                let path = entry.path();
                let Ok(meta) = fs::symlink_metadata(path) else {
                    continue;
                };
                if is_std_metadata_reparse_or_symlink(&meta) || !meta.is_file() {
                    continue;
                }
                let Ok(raw_bytes) = fs::read(path) else {
                    continue;
                };
                if raw_bytes.contains(&0) {
                    continue;
                }
                let Ok(text) = String::from_utf8(raw_bytes) else {
                    continue;
                };
                let Ok(rel) = path.strip_prefix(&canon_root) else {
                    continue;
                };
                let rel_str = rel.to_string_lossy().replace('\\', "/");

                for (idx, line) in text.lines().enumerate() {
                    if line.contains(needle) {
                        if matches.len() >= max_m {
                            truncated = true;
                            break 'walk;
                        }
                        matches.push(CodeSearchMatchDto {
                            relative_path: rel_str.clone(),
                            line_number: idx + 1,
                            line_excerpt: truncate_utf8_bytes(line.trim(), 200),
                        });
                    }
                }
            }

            let res = CodeSearchResult { matches, truncated };
            let structured = serde_json::to_value(&res)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            Ok(SkillExecutionOutput {
                content: serde_json::to_string(&structured).unwrap_or_default(),
                contains_external_claims: false,
                structured_output: Some(structured),
                outcome: OperationOutcome::Succeeded,
                provider_reference: Some("local_code_search".to_string()),
                observed_effect: ObservedEffect::ReadItems {
                    count: res.matches.len(),
                },
                safe_summary: format!("code.search: найдено {} совпадений", res.matches.len()),
                retryability: Retryability::Retryable,
                evidence: Vec::new(),
            })
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeSymbolsArgs {
    pub root_id: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeSymbolItemDto {
    pub kind: String,
    pub signature: String,
    pub line_number: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeSymbolsResult {
    pub backend: SymbolBackendKind,
    pub base_sha256: String,
    pub symbols: Vec<CodeSymbolItemDto>,
}

pub struct CodeSymbolsSkill {
    descriptor: SkillDescriptor,
    guard: Arc<WorkspacePathGuard>,
}

impl CodeSymbolsSkill {
    pub fn new(guard: Arc<WorkspacePathGuard>) -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::FsRead);
        Self {
            descriptor: SkillDescriptor {
                name: "code.symbols".to_string(),
                description: "Извлечение списка определений символов (struct, enum, trait, fn, impl) из файла кода".to_string(),
                required_capability: Capability::FsRead,
                risk_class: SkillRiskClass::ReadOnly,
                read_only: true,
                parameters_json_schema: schema_of::<CodeSymbolsArgs>(),
                id: "code.symbols".to_string(),
                version: "1.0.0".to_string(),
                semantic_description: "Возвращает оглавление символов исходного файла и его base_sha256.".to_string(),
                aliases: vec!["list_symbols".to_string(), "символы_файла".to_string()],
                intent_examples: vec!["покажи все структуры и функции в файле".to_string()],
                result_json_schema: schema_of::<CodeSymbolsResult>(),
                capabilities,
                side_effect_class: SideEffectClass::ReadOnly,
                timeout_ms: 4_000,
                retry_policy: SkillRetryPolicy::no_retry(),
                idempotency: IdempotencyCapabilities::pure_read_only(),
                approval_requirement: ApprovalRequirement::ConditionalPolicy,
                result_limits: SkillResultLimits::default(),
                test_cases: vec![SkillSmokeTestCase {
                    name: "valid_symbols".to_string(),
                    args_json: json!({ "root_id": "workspace", "path": "src/lib.rs" }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                }],
            },
            guard,
        }
    }
}

impl Skill for CodeSymbolsSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn requires_approval_for_call(&self, validated_args: &Value) -> bool {
        let root_id = validated_args
            .get("root_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        self.guard
            .get_root(root_id)
            .map(|r| r.sensitive_read)
            .unwrap_or(false)
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let args: CodeSymbolsArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        let verified = self
            .guard
            .resolve_file_in_root(&args.root_id, &args.path, FileCapabilityKind::Read, false)
            .map_err(|e| e.to_string())?;
        Ok(vec![ResolvedTarget {
            kind: "workspace_code_symbols".to_string(),
            identifier: format!("{}:{}", verified.root_id, verified.normalized_relative_str),
            summary: format!("Символы файла {}", verified.display_full_path),
        }])
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        _ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let args: CodeSymbolsArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let verified = self
                .guard
                .resolve_file_in_root(&args.root_id, &args.path, FileCapabilityKind::Read, false)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let (content, sha, _) = read_verified_utf8_file(&verified)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;

            let mut symbols = Vec::new();
            for (idx, line) in content.lines().enumerate() {
                let t = line.trim();
                for (prefix, kind) in [
                    ("pub struct ", "struct"),
                    ("struct ", "struct"),
                    ("pub enum ", "enum"),
                    ("enum ", "enum"),
                    ("pub trait ", "trait"),
                    ("trait ", "trait"),
                    ("pub async fn ", "fn"),
                    ("async fn ", "fn"),
                    ("pub fn ", "fn"),
                    ("fn ", "fn"),
                    ("impl ", "impl"),
                    ("impl<", "impl"),
                ] {
                    if t.starts_with(prefix) {
                        symbols.push(CodeSymbolItemDto {
                            kind: kind.to_string(),
                            signature: t.trim_end_matches('{').trim().to_string(),
                            line_number: idx + 1,
                        });
                        break;
                    }
                }
            }

            let res = CodeSymbolsResult {
                backend: SymbolBackendKind::LexicalRustAndCommonParser,
                base_sha256: sha,
                symbols,
            };
            let structured = serde_json::to_value(&res)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            Ok(SkillExecutionOutput {
                content: serde_json::to_string(&structured).unwrap_or_default(),
                contains_external_claims: false,
                structured_output: Some(structured),
                outcome: OperationOutcome::Succeeded,
                provider_reference: Some("lexical_rust_parser".to_string()),
                observed_effect: ObservedEffect::ReadItems {
                    count: res.symbols.len(),
                },
                safe_summary: format!("code.symbols: извлечено {} символов", res.symbols.len()),
                retryability: Retryability::Retryable,
                evidence: Vec::new(),
            })
        })
    }
}

// ============================================================================
// 5. `code.patch_propose` и 6. `code.patch_apply`
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodePatchFileInput {
    pub root_id: String,
    pub path: String,
    pub proposed_new_content: String,
    #[serde(default)]
    pub expected_base_sha256: Option<String>,
    #[serde(default)]
    pub expected_diff_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodePatchProposeArgs {
    pub files: Vec<CodePatchFileInput>,
}

pub struct CodePatchProposeSkill {
    descriptor: SkillDescriptor,
    guard: Arc<WorkspacePathGuard>,
}

impl CodePatchProposeSkill {
    pub fn new(guard: Arc<WorkspacePathGuard>) -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::FsRead);
        Self {
            descriptor: SkillDescriptor {
                name: "code.patch_propose".to_string(),
                description: "Подготовка предложения патча (вычисление base_sha256, unified diff и diff_sha256 без изменения диска)".to_string(),
                required_capability: Capability::FsRead,
                risk_class: SkillRiskClass::ReadOnly,
                read_only: true,
                parameters_json_schema: schema_of::<CodePatchProposeArgs>(),
                id: "code.patch_propose".to_string(),
                version: "1.0.0".to_string(),
                semantic_description: "Строит точный unified diff и вычисляет base_sha256 и diff_sha256 для последующего подтверждения и применения через code.patch_apply.".to_string(),
                aliases: vec!["propose_patch".to_string(), "предложить_патч".to_string()],
                intent_examples: vec!["подготовь diff для изменения файла".to_string()],
                result_json_schema: schema_of::<MultiFilePatchProposal>(),
                capabilities,
                side_effect_class: SideEffectClass::ReadOnly,
                timeout_ms: 6_000,
                retry_policy: SkillRetryPolicy::no_retry(),
                idempotency: IdempotencyCapabilities::pure_read_only(),
                approval_requirement: ApprovalRequirement::ConditionalPolicy,
                result_limits: SkillResultLimits::default(),
                test_cases: vec![SkillSmokeTestCase {
                    name: "valid_propose".to_string(),
                    args_json: json!({
                        "files": [{
                            "root_id": "workspace",
                            "path": "src/lib.rs",
                            "proposed_new_content": "// updated\n"
                        }]
                    }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                }],
            },
            guard,
        }
    }
}
impl Skill for CodePatchProposeSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn requires_approval_for_call(&self, validated_args: &Value) -> bool {
        let Ok(args) = serde_json::from_value::<CodePatchProposeArgs>(validated_args.clone())
        else {
            return false;
        };
        args.files.iter().any(|f| {
            self.guard
                .get_root(&f.root_id)
                .map(|r| r.sensitive_read)
                .unwrap_or(false)
        })
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let args: CodePatchProposeArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        if args.files.is_empty() || args.files.len() > 16 {
            return Err("files list must contain 1..=16 entries".to_string());
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let args: CodePatchProposeArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        let mut out = Vec::with_capacity(args.files.len());
        for f in &args.files {
            out.push(ResolvedTarget {
                kind: "patch_proposal_target".to_string(),
                identifier: format!("{}:{}", f.root_id, f.path),
                summary: format!("Подготовка diff для {}:{}", f.root_id, f.path),
            });
        }
        Ok(out)
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        _ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let args: CodePatchProposeArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let items: Vec<(String, String, String, BackupPolicy)> = args
                .files
                .into_iter()
                .map(|f| {
                    (
                        f.root_id,
                        f.path,
                        f.proposed_new_content,
                        BackupPolicy::RequiredBeforeModify,
                    )
                })
                .collect();
            let proposal = prepare_multi_file_patch(&self.guard, &items)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let structured = serde_json::to_value(&proposal)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            Ok(SkillExecutionOutput {
                content: serde_json::to_string(&structured).unwrap_or_default(),
                contains_external_claims: false,
                structured_output: Some(structured),
                outcome: OperationOutcome::Succeeded,
                provider_reference: Some(format!("diff_sha256:{}", proposal.combined_diff_hash)),
                observed_effect: ObservedEffect::ReadItems {
                    count: proposal.files.len(),
                },
                safe_summary: format!(
                    "code.patch_propose: подготовлен diff для {} файлов (combined_diff={})",
                    proposal.files.len(),
                    &proposal.combined_diff_hash[..12]
                ),
                retryability: Retryability::Retryable,
                evidence: Vec::new(),
            })
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodePatchApplyArgs {
    pub files: Vec<CodePatchFileInput>,
    pub expected_combined_base_hash: String,
    pub expected_combined_diff_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodePatchApplyResult {
    pub applied_files: Vec<String>,
    pub combined_diff_hash: String,
}

pub struct CodePatchApplySkill {
    descriptor: SkillDescriptor,
    guard: Arc<WorkspacePathGuard>,
    backup_dir: PathBuf,
}

impl CodePatchApplySkill {
    pub fn new(guard: Arc<WorkspacePathGuard>, backup_dir: PathBuf) -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::FsModify);
        capabilities.insert(Capability::FsCreate);
        Self {
            descriptor: SkillDescriptor {
                name: "code.patch_apply".to_string(),
                description: "Применение одобренного владельцем одно- или многофайлового патча кода с проверкой base_sha256 и diff_sha256".to_string(),
                required_capability: Capability::FsModify,
                risk_class: SkillRiskClass::MutatingRequiresApproval,
                read_only: false,
                parameters_json_schema: schema_of::<CodePatchApplyArgs>(),
                id: "code.patch_apply".to_string(),
                version: "1.0.0".to_string(),
                semantic_description: "Применяет одобренный патч к одному или нескольким файлам с протоколом отката из бэкапа при ошибке.".to_string(),
                aliases: vec!["apply_code_patch".to_string(), "применить_патч_кода".to_string()],
                intent_examples: vec!["примени одобренный патч к коду".to_string()],
                result_json_schema: schema_of::<CodePatchApplyResult>(),
                capabilities,
                side_effect_class: SideEffectClass::LocalStateMutation,
                timeout_ms: 12_000,
                retry_policy: SkillRetryPolicy::no_retry(),
                idempotency: IdempotencyCapabilities::non_idempotent_external(),
                approval_requirement: ApprovalRequirement::AlwaysHighImpact,
                result_limits: SkillResultLimits::default(),
                test_cases: vec![SkillSmokeTestCase {
                    name: "valid_code_apply".to_string(),
                    args_json: json!({
                        "files": [{
                            "root_id": "workspace",
                            "path": "src/lib.rs",
                            "proposed_new_content": "// ok\n",
                            "expected_base_sha256": "abc",
                            "expected_diff_sha256": "def"
                        }],
                        "expected_combined_base_hash": "abc",
                        "expected_combined_diff_hash": "def"
                    }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                }],
            },
            guard,
            backup_dir,
        }
    }

    fn build_plan_from_args(
        &self,
        args: &CodePatchApplyArgs,
    ) -> Result<MultiFilePatchProposal, String> {
        let mut proposals = Vec::with_capacity(args.files.len());
        let mut base_acc = String::new();
        let mut diff_acc = String::new();

        for item in &args.files {
            let mut p: SingleFilePatchProposal = prepare_single_file_patch(
                &self.guard,
                &item.root_id,
                &item.path,
                &item.proposed_new_content,
                BackupPolicy::RequiredBeforeModify,
            )
            .map_err(|e| e.to_string())?;
            if let Some(ref exp_base) = item.expected_base_sha256 {
                p.base_sha256 = exp_base.clone();
            }
            if let Some(ref exp_diff) = item.expected_diff_sha256 {
                p.diff_sha256 = exp_diff.clone();
            }
            base_acc.push_str(&format!(
                "{}:{}:{};",
                p.root_id, p.relative_path, p.base_sha256
            ));
            diff_acc.push_str(&format!(
                "{}:{}:{};",
                p.root_id, p.relative_path, p.diff_sha256
            ));
            proposals.push(p);
        }

        Ok(MultiFilePatchProposal {
            proposal_id: "apply".to_string(),
            files: proposals,
            combined_base_hash: sha256_bytes_hex(base_acc.as_bytes()),
            combined_diff_hash: sha256_bytes_hex(diff_acc.as_bytes()),
        })
    }
}

impl Skill for CodePatchApplySkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let args: CodePatchApplyArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        if args.files.is_empty() || args.files.len() > 16 {
            return Err("files list must contain 1..=16 entries".to_string());
        }
        if args.expected_combined_base_hash.trim().is_empty()
            || args.expected_combined_diff_hash.trim().is_empty()
        {
            return Err("expected_combined_base_hash and expected_combined_diff_hash cannot be empty".to_string());
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let args: CodePatchApplyArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        let plan = self.build_plan_from_args(&args)?;
        Ok(plan
            .files
            .iter()
            .map(|f| ResolvedTarget {
                kind: "workspace_code_patch".to_string(),
                identifier: format!("{}:{}", f.root_id, f.relative_path),
                summary: format!("Патч кода {}", f.display_path),
            })
            .collect())
    }

    fn build_approval_preview(
        &self,
        validated_args: &Value,
        _resolved_targets: &[ResolvedTarget],
    ) -> ApprovalPreview {
        if let Ok(args) = serde_json::from_value::<CodePatchApplyArgs>(validated_args.clone()) {
            if let Ok(plan) = self.build_plan_from_args(&args) {
                let paths = plan
                    .files
                    .iter()
                    .map(|f| f.display_path.clone())
                    .collect::<Vec<_>>()
                    .join(", ");
                let combined_diff = plan
                    .files
                    .iter()
                    .map(|f| f.unified_diff.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                return ApprovalPreview {
                    recipient: None,
                    target_path: Some(paths.clone()),
                    diff_preview: Some(truncate_utf8_bytes(&combined_diff, 2048)),
                    scheduled_time: None,
                    timezone: None,
                    effect_summary: format!(
                        "Применение патча к {} файлам: {} [base={}, diff={}]",
                        plan.files.len(),
                        paths,
                        &args.expected_combined_base_hash
                            [..12.min(args.expected_combined_base_hash.len())],
                        &args.expected_combined_diff_hash
                            [..12.min(args.expected_combined_diff_hash.len())]
                    ),
                };
            }
        }
        ApprovalPreview {
            effect_summary: self.descriptor.description.clone(),
            ..Default::default()
        }
    }

    fn expected_resource_revision(&self, validated_args: &Value) -> Option<String> {
        let args: CodePatchApplyArgs = serde_json::from_value(validated_args.clone()).ok()?;
        let items: Vec<(String, String, String, BackupPolicy)> = args
            .files
            .iter()
            .map(|f| {
                (
                    f.root_id.clone(),
                    f.path.clone(),
                    f.proposed_new_content.clone(),
                    BackupPolicy::RequiredBeforeModify,
                )
            })
            .collect();
        let disk_plan = prepare_multi_file_patch(&self.guard, &items).ok()?;
        if disk_plan.combined_base_hash != args.expected_combined_base_hash {
            return Some(format!("disk_changed:{}", disk_plan.combined_base_hash));
        }
        Some(disk_plan.combined_base_hash)
    }

    fn content_attachment_hashes(&self, validated_args: &Value) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        if let Ok(args) = serde_json::from_value::<CodePatchApplyArgs>(validated_args.clone()) {
            map.insert(
                "combined_diff_hash".to_string(),
                args.expected_combined_diff_hash,
            );
        }
        map
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        _ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let args: CodePatchApplyArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let plan = self
                .build_plan_from_args(&args)
                .map_err(CoreError::ResourceRejected)?;

            if plan.combined_base_hash != args.expected_combined_base_hash
                || plan.combined_diff_hash != args.expected_combined_diff_hash
            {
                return Err(CoreError::ResourceRejected(
                    "combined base/diff hash does not match file entries".to_string(),
                ));
            }

            let applied = apply_multi_file_patch(&self.guard, &plan, &self.backup_dir)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;

            let res = CodePatchApplyResult {
                applied_files: applied,
                combined_diff_hash: plan.combined_diff_hash.clone(),
            };
            let structured = serde_json::to_value(&res)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            Ok(SkillExecutionOutput {
                content: serde_json::to_string(&structured).unwrap_or_default(),
                contains_external_claims: false,
                structured_output: Some(structured),
                outcome: OperationOutcome::Succeeded,
                provider_reference: Some(format!("diff:{}", res.combined_diff_hash)),
                observed_effect: ObservedEffect::ExternalAction {
                    summary: format!("Применён патч к {} файлам", res.applied_files.len()),
                },
                safe_summary: format!(
                    "code.patch_apply: успешно обновлено {} файлов",
                    res.applied_files.len()
                ),
                retryability: Retryability::RequiresNewApproval,
                evidence: Vec::new(),
            })
        })
    }
}

// ============================================================================
// 7. `code.run_test_profile` — запуск allowlisted тест-профиля через песочницу
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeRunTestProfileArgs {
    pub profile_id: String,
    #[serde(default)]
    pub test_filter: Option<String>,
}

pub struct CodeRunTestProfileSkill {
    descriptor: SkillDescriptor,
    guard: Arc<WorkspacePathGuard>,
    profiles: BTreeMap<String, TestProfileSpec>,
    limits: SandboxLimitsConfig,
    runner: Arc<dyn ProcessSandboxRunner>,
}

impl CodeRunTestProfileSkill {
    pub fn new(
        guard: Arc<WorkspacePathGuard>,
        config: &WorkspaceSkillsConfig,
        runner: Arc<dyn ProcessSandboxRunner>,
    ) -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::CodeExecute);
        let mut profiles = BTreeMap::new();
        for p in &config.test_profiles {
            profiles.insert(p.profile_id.clone(), p.clone());
        }

        Self {
            descriptor: SkillDescriptor {
                name: "code.run_test_profile".to_string(),
                description: "Запуск преднастроенного тест-профиля из allowlist в Job Object / песочнице (требует подтверждения владельца)".to_string(),
                required_capability: Capability::CodeExecute,
                risk_class: SkillRiskClass::MutatingRequiresApproval,
                read_only: false,
                parameters_json_schema: schema_of::<CodeRunTestProfileArgs>(),
                id: "code.run_test_profile".to_string(),
                version: "1.0.0".to_string(),
                semantic_description: "Исполняет строго allowlisted тест-профиль без произвольных команд оболочки. Учитывает, что cargo test может исполнять build.rs и proc-macro.".to_string(),
                aliases: vec!["run_tests".to_string(), "запустить_тесты".to_string()],
                intent_examples: vec!["запусти тестовый профиль проекта".to_string()],
                result_json_schema: schema_of::<SandboxExecutionReport>(),
                capabilities,
                side_effect_class: SideEffectClass::LocalStateMutation,
                timeout_ms: config.sandbox.max_wall_time_ms.saturating_add(5_000),
                retry_policy: SkillRetryPolicy::no_retry(),
                idempotency: IdempotencyCapabilities::non_idempotent_external(),
                approval_requirement: ApprovalRequirement::AlwaysHighImpact,
                result_limits: SkillResultLimits {
                    max_output_bytes: 128 * 1024,
                    max_items: 1,
                },
                test_cases: vec![SkillSmokeTestCase {
                    name: "valid_profile_call".to_string(),
                    args_json: json!({ "profile_id": "cargo_unit" }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                }],
            },
            guard,
            profiles,
            limits: config.sandbox.clone(),
            runner,
        }
    }
}

impl Skill for CodeRunTestProfileSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let args: CodeRunTestProfileArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        if args.profile_id.trim().is_empty() {
            return Err("profile_id cannot be empty".to_string());
        }
        if let Some(ref f) = args.test_filter {
            validate_test_filter_arg(f).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let args: CodeRunTestProfileArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        let profile = self
            .profiles
            .get(args.profile_id.trim())
            .ok_or_else(|| format!("unknown test profile '{}'", args.profile_id))?;
        let _ = self
            .guard
            .resolve_directory_in_root(
                &profile.root_id,
                &profile.relative_workdir,
                FileCapabilityKind::Execute,
            )
            .map_err(|e| e.to_string())?;
        Ok(vec![ResolvedTarget {
            kind: "test_profile_execution".to_string(),
            identifier: profile.profile_id.clone(),
            summary: format!(
                "Запуск тест-профиля '{}' ({})",
                profile.profile_id,
                profile.executable.display()
            ),
        }])
    }

    fn build_approval_preview(
        &self,
        validated_args: &Value,
        _resolved_targets: &[ResolvedTarget],
    ) -> ApprovalPreview {
        let pid = validated_args
            .get("profile_id")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let mode_warning = match self.limits.mode {
            SandboxExecutionMode::StrictWindowsJobAndRestrictedToken => {
                "РЕЖИМ: StrictWindowsJobAndRestrictedToken (песочница)"
            }
            SandboxExecutionMode::ResourceBoundedUnsandboxedWithExplicitOwnerGrant => {
                "ВНИМАНИЕ: БЕЗ ПЕСОЧНИЦЫ ФС/СЕТИ (только лимиты Job Object; build.rs/proc-macro выполняются без токен-изоляции)"
            }
            SandboxExecutionMode::Disabled => "РЕЖИМ: ОТКЛЮЧЕНО (Disabled)",
        };
        ApprovalPreview {
            recipient: None,
            target_path: Some(pid.to_string()),
            diff_preview: validated_args
                .get("test_filter")
                .and_then(Value::as_str)
                .map(|f| format!("filter={f}")),
            scheduled_time: None,
            timezone: None,
            effect_summary: format!("Запуск тест-профиля '{pid}' [{mode_warning}]"),
        }
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let args: CodeRunTestProfileArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let profile = self
                .profiles
                .get(args.profile_id.trim())
                .ok_or_else(|| {
                    CoreError::ResourceRejected(format!("unknown profile '{}'", args.profile_id))
                })?;
            let (_, canon_root, rel_dir, _) = self
                .guard
                .resolve_directory_in_root(
                    &profile.root_id,
                    &profile.relative_workdir,
                    FileCapabilityKind::Execute,
                )
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;

            let workdir = canon_root.join(rel_dir);
            let report = self
                .runner
                .execute_profile(
                    profile,
                    workdir,
                    args.test_filter,
                    &self.limits,
                    ctx.cancel_token,
                )
                .await
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;

            let outcome = if report.timed_out || report.exit_code != Some(0) {
                OperationOutcome::Failed
            } else {
                OperationOutcome::Succeeded
            };
            let structured = serde_json::to_value(&report)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            Ok(SkillExecutionOutput {
                content: serde_json::to_string(&structured).unwrap_or_default(),
                contains_external_claims: false,
                structured_output: Some(structured),
                outcome,
                provider_reference: Some(format!(
                    "sandbox:{}:is_sandboxed={}",
                    report.profile_id, report.is_sandboxed
                )),
                observed_effect: ObservedEffect::ExternalAction {
                    summary: format!(
                        "Профиль '{}' завершён (exit={:?}, is_sandboxed={})",
                        report.profile_id, report.exit_code, report.is_sandboxed
                    ),
                },
                safe_summary: format!(
                    "code.run_test_profile '{}': exit={:?}, is_sandboxed={}, timed_out={}",
                    report.profile_id, report.exit_code, report.is_sandboxed, report.timed_out
                ),
                retryability: Retryability::RequiresNewApproval,
                evidence: Vec::new(),
            })
        })
    }
}

/// Регистрирует полный набор файловых и кодовых навыков Этапа 11 в `SkillCatalog`.
pub fn register_stage11_workspace_skills(
    catalog: &crate::skills::catalog::SkillCatalog,
    config: &WorkspaceSkillsConfig,
    sandbox_runner: Arc<dyn ProcessSandboxRunner>,
) -> Result<Arc<WorkspacePathGuard>, crate::skills::types::SkillError> {
    let guard = Arc::new(
        WorkspacePathGuard::new(config.roots.clone()).map_err(|e| {
            crate::skills::types::SkillError::InvalidDescriptor {
                tool_id: "workspace_roots".to_string(),
                reason: e.to_string(),
            }
        })?,
    );

    catalog.register(Arc::new(crate::skills::file_ops::FsReadSkill::new(
        guard.clone(),
    )))?;
    catalog.register(Arc::new(crate::skills::file_ops::FsListSkill::new(
        guard.clone(),
    )))?;
    catalog.register(Arc::new(crate::skills::file_ops::FsApplyPatchSkill::new(
        guard.clone(),
        config.backup_dir.clone(),
    )))?;
    catalog.register(Arc::new(crate::skills::file_ops::FsDeleteSkill::new(
        guard.clone(),
        config.quarantine.clone(),
    )))?;
    catalog.register(Arc::new(CodeTreeSkill::new(
        guard.clone(),
        config.tree_max_depth,
        config.tree_max_entries,
    )))?;
    catalog.register(Arc::new(CodeReadRangeSkill::new(guard.clone())))?;
    catalog.register(Arc::new(CodeSearchSkill::new(
        guard.clone(),
        config.search_max_matches,
    )))?;
    catalog.register(Arc::new(CodeSymbolsSkill::new(guard.clone())))?;
    catalog.register(Arc::new(CodePatchProposeSkill::new(guard.clone())))?;
    catalog.register(Arc::new(CodePatchApplySkill::new(
        guard.clone(),
        config.backup_dir.clone(),
    )))?;
    catalog.register(Arc::new(CodeRunTestProfileSkill::new(
        guard.clone(),
        config,
        sandbox_runner,
    )))?;

    Ok(guard)
}