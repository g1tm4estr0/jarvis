// src/skills/file_ops.rs
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use cap_std::fs::OpenOptions as CapOpenOptions;
use schemars::{schema_for, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use similar::TextDiff;
use uuid::Uuid;

use crate::core::request::OperationOutcome;
use crate::error::CoreError;
use crate::security::approvals::ApprovalPreview;
use crate::security::policy::Capability;
use crate::skills::path_guard::{
    inspect_open_file_identity, is_cap_metadata_reparse_or_symlink, read_verified_utf8_file,
    sha256_bytes_hex, WorkspacePathGuard,
};
use crate::skills::types::{
    truncate_utf8_bytes, ApprovalRequirement, IdempotencyCapabilities, ObservedEffect,
    ResolvedTarget, Retryability, SideEffectClass, Skill, SkillContext, SkillDescriptor,
    SkillEvidenceRef, SkillExecutionOutput, SkillResultLimits, SkillRetryPolicy, SkillRiskClass,
    SkillSmokeTestCase, VerificationState,
};
use crate::skills::workspace_types::{
    BackupPolicy, FileCapabilityKind, FileContentKind, MultiFilePatchProposal,
    QuarantineEntryManifest, QuarantinePolicyConfig, SingleFilePatchProposal, WorkspaceSkillError,
};

pub const EMPTY_NEW_FILE_BASE_HASH: &str = "new_file_absent";

fn schema_value<T: JsonSchema>() -> Value {
    serde_json::to_value(&schema_for!(T)).unwrap_or_else(|_| json!({ "type": "object" }))
}

/// Строит unified diff (`similar`) и вычисляет его SHA-256.
pub fn compute_unified_diff(
    display_path: &str,
    base_content: &str,
    proposed_content: &str,
) -> (String, String) {
    let old_header = format!("a/{display_path}");
    let new_header = format!("b/{display_path}");
    let diff = TextDiff::from_lines(base_content, proposed_content)
        .unified_diff()
        .context_radius(3)
        .header(&old_header, &new_header)
        .to_string();
    let diff_sha = sha256_bytes_hex(diff.as_bytes());
    (diff, diff_sha)
}

/// Подготавливает предложение изменения одного файла (`SingleFilePatchProposal`, п. 3 `11.md`).
pub fn prepare_single_file_patch(
    guard: &WorkspacePathGuard,
    root_id: &str,
    relative_path: &str,
    proposed_new_content: &str,
    backup_policy: BackupPolicy,
) -> Result<SingleFilePatchProposal, WorkspaceSkillError> {
    if proposed_new_content.as_bytes().contains(&0) {
        return Err(WorkspaceSkillError::BinaryFileRejected {
            path: relative_path.to_string(),
        });
    }

    // Разрешаем как Modify, либо как Create если файла ещё нет
    let verified = match guard.resolve_file_in_root(
        root_id,
        relative_path,
        FileCapabilityKind::Modify,
        false,
    ) {
        Ok(v) => v,
        Err(WorkspaceSkillError::CapabilityNotAllowedOnRoot { .. })
        | Err(WorkspaceSkillError::PathViolation { .. }) => {
            guard.resolve_file_in_root(root_id, relative_path, FileCapabilityKind::Create, true)?
        }
        Err(e) => return Err(e),
    };

    if proposed_new_content.len() > verified.max_file_bytes {
        return Err(WorkspaceSkillError::FileTooLarge {
            path: verified.display_full_path.clone(),
            size_bytes: proposed_new_content.len() as u64,
            max_bytes: verified.max_file_bytes,
        });
    }

    let exists = verified
        .parent_dir
        .symlink_metadata(&verified.file_name)
        .is_ok();

    let (base_text, base_sha256, base_size_bytes, content_kind) = if exists {
        if !guard
            .get_root(root_id)?
            .allowed_ops
            .contains(&FileCapabilityKind::Modify)
        {
            return Err(WorkspaceSkillError::CapabilityNotAllowedOnRoot {
                root_id: root_id.to_string(),
                capability: FileCapabilityKind::Modify,
            });
        }
        let (txt, sha, id) = read_verified_utf8_file(&verified)?;
        (txt, sha, id.size_bytes, FileContentKind::Utf8Text)
    } else {
        if !guard
            .get_root(root_id)?
            .allowed_ops
            .contains(&FileCapabilityKind::Create)
        {
            return Err(WorkspaceSkillError::CapabilityNotAllowedOnRoot {
                root_id: root_id.to_string(),
                capability: FileCapabilityKind::Create,
            });
        }
        (
            String::new(),
            EMPTY_NEW_FILE_BASE_HASH.to_string(),
            0,
            FileContentKind::EmptyNewFile,
        )
    };

    let (unified_diff, diff_sha256) = compute_unified_diff(
        &verified.normalized_relative_str,
        &base_text,
        proposed_new_content,
    );

    Ok(SingleFilePatchProposal {
        root_id: verified.root_id,
        relative_path: verified.normalized_relative_str,
        display_path: verified.display_full_path,
        file_exists: exists,
        base_sha256,
        base_size_bytes,
        proposed_size_bytes: proposed_new_content.len() as u64,
        content_kind,
        unified_diff,
        diff_sha256,
        proposed_new_content: proposed_new_content.to_string(),
        backup_policy,
    })
}

/// Подготавливает многофайловый план изменений (`MultiFilePatchProposal`, п. 3 `11.md`).
pub fn prepare_multi_file_patch(
    guard: &WorkspacePathGuard,
    items: &[(String, String, String, BackupPolicy)],
) -> Result<MultiFilePatchProposal, WorkspaceSkillError> {
    if items.is_empty() {
        return Err(WorkspaceSkillError::PathViolation {
            path: String::new(),
            reason: "multi-file patch must contain at least one file".to_string(),
        });
    }
    let mut proposals = Vec::with_capacity(items.len());
    let mut base_acc = String::new();
    let mut diff_acc = String::new();

    for (root_id, rel_path, new_content, backup_policy) in items {
        let p = prepare_single_file_patch(guard, root_id, rel_path, new_content, *backup_policy)?;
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
        proposal_id: Uuid::now_v7().to_string(),
        files: proposals,
        combined_base_hash: sha256_bytes_hex(base_acc.as_bytes()),
        combined_diff_hash: sha256_bytes_hex(diff_acc.as_bytes()),
    })
}

/// Применяет одиночный одобренный патч с повторной проверкой `base_sha256` и `diff_sha256`,
/// созданием бэкапа и атомарной заменой через временный файл в том же `cap_std::fs::Dir` (п. 3 `11.md`).
pub fn apply_single_file_patch(
    guard: &WorkspacePathGuard,
    proposal: &SingleFilePatchProposal,
    backup_dir: &Path,
) -> Result<Option<PathBuf>, WorkspaceSkillError> {
    // 1. Пересчитываем diff и сверяем с одобренным diff_sha256
    let required_cap = if proposal.file_exists {
        FileCapabilityKind::Modify
    } else {
        FileCapabilityKind::Create
    };
    let verified = guard.resolve_file_in_root(
        &proposal.root_id,
        &proposal.relative_path,
        required_cap,
        !proposal.file_exists,
    )?;

    if proposal.proposed_new_content.len() > verified.max_file_bytes {
        return Err(WorkspaceSkillError::FileTooLarge {
            path: verified.display_full_path.clone(),
            size_bytes: proposal.proposed_new_content.len() as u64,
            max_bytes: verified.max_file_bytes,
        });
    }

    // 2. Повторно проверяем текущее состояние базового файла через открытый дескриптор каталога
    let current_meta = verified.parent_dir.symlink_metadata(&verified.file_name);
    let (current_base_text, current_base_sha, pre_identity) = match current_meta {
        Ok(meta) => {
            if is_cap_metadata_reparse_or_symlink(&meta) {
                return Err(WorkspaceSkillError::ReparsePointBlocked {
                    path: verified.display_full_path.clone(),
                });
            }
            if !proposal.file_exists || proposal.base_sha256 == EMPTY_NEW_FILE_BASE_HASH {
                return Err(WorkspaceSkillError::ToctouOrBaseMismatch {
                    path: verified.display_full_path.clone(),
                    reason: "file was created concurrently after patch proposal".to_string(),
                });
            }
            let (txt, sha, id) = read_verified_utf8_file(&verified)?;
            (txt, sha, Some(id))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if proposal.file_exists || proposal.base_sha256 != EMPTY_NEW_FILE_BASE_HASH {
                return Err(WorkspaceSkillError::ToctouOrBaseMismatch {
                    path: verified.display_full_path.clone(),
                    reason: "base file was deleted after patch proposal".to_string(),
                });
            }
            (String::new(), EMPTY_NEW_FILE_BASE_HASH.to_string(), None)
        }
        Err(e) => {
            return Err(WorkspaceSkillError::Io {
                path: verified.display_full_path.clone(),
                reason: e.to_string(),
            });
        }
    };

    if current_base_sha != proposal.base_sha256 {
        return Err(WorkspaceSkillError::ToctouOrBaseMismatch {
            path: verified.display_full_path.clone(),
            reason: format!(
                "base_sha256 changed: approved '{}', found '{}'",
                proposal.base_sha256, current_base_sha
            ),
        });
    }

    let (_, recomputed_diff_sha) = compute_unified_diff(
        &verified.normalized_relative_str,
        &current_base_text,
        &proposal.proposed_new_content,
    );
    if recomputed_diff_sha != proposal.diff_sha256 {
        return Err(WorkspaceSkillError::ToctouOrBaseMismatch {
            path: verified.display_full_path.clone(),
            reason: format!(
                "diff_sha256 mismatch: approved '{}', recomputed '{}'",
                proposal.diff_sha256, recomputed_diff_sha
            ),
        });
    }

    // 3. Создаём резервную копию существующего файла согласно BackupPolicy
    let backup_path = if proposal.file_exists
        && proposal.backup_policy == BackupPolicy::RequiredBeforeModify
    {
        fs::create_dir_all(backup_dir).map_err(|e| WorkspaceSkillError::Io {
            path: backup_dir.display().to_string(),
            reason: e.to_string(),
        })?;
        let b_name = format!(
            "{}_{}_{}.bak",
            proposal.root_id,
            &proposal.base_sha256[..12.min(proposal.base_sha256.len())],
            Uuid::now_v7()
        );
        let b_path = backup_dir.join(b_name);
        fs::write(&b_path, current_base_text.as_bytes()).map_err(|e| WorkspaceSkillError::Io {
            path: b_path.display().to_string(),
            reason: e.to_string(),
        })?;
        Some(b_path)
    } else {
        None
    };

    // 4. Записываем новое содержимое во временный файл в том же родительском дескрипторе
    let temp_name = format!(".jarvis_tmp_{}_{}", verified.file_name, Uuid::now_v7());
    {
        let mut tmp_file = verified
            .parent_dir
            .open_with(
                &temp_name,
                CapOpenOptions::new().write(true).create_new(true),
            )
            .map_err(|e| WorkspaceSkillError::Io {
                path: verified.display_full_path.clone(),
                reason: format!("failed to create temp file '{temp_name}': {e}"),
            })?;
        tmp_file
            .write_all(proposal.proposed_new_content.as_bytes())
            .and_then(|_| tmp_file.sync_all())
            .map_err(|e| {
                let _ = verified.parent_dir.remove_file(&temp_name);
                WorkspaceSkillError::Io {
                    path: verified.display_full_path.clone(),
                    reason: format!("failed to write/sync temp file: {e}"),
                }
            })?;
    }

    // 5. Финальная сверка дескриптора целевого файла непосредственно перед rename (против гонки TOCTOU)
    if let Some(expected_id) = pre_identity {
        let recheck_meta = verified
            .parent_dir
            .symlink_metadata(&verified.file_name)
            .map_err(|e| {
                let _ = verified.parent_dir.remove_file(&temp_name);
                WorkspaceSkillError::ToctouOrBaseMismatch {
                    path: verified.display_full_path.clone(),
                    reason: format!("target vanished before atomic rename: {e}"),
                }
            })?;
        if is_cap_metadata_reparse_or_symlink(&recheck_meta) {
            let _ = verified.parent_dir.remove_file(&temp_name);
            return Err(WorkspaceSkillError::ReparsePointBlocked {
                path: verified.display_full_path.clone(),
            });
        }
        let open_check = verified
            .parent_dir
            .open(&verified.file_name)
            .map_err(|e| {
                let _ = verified.parent_dir.remove_file(&temp_name);
                WorkspaceSkillError::ToctouOrBaseMismatch {
                    path: verified.display_full_path.clone(),
                    reason: e.to_string(),
                }
            })?;
        let now_id = inspect_open_file_identity(&open_check, &verified.display_full_path)?;
        drop(open_check);
        if now_id != expected_id {
            let _ = verified.parent_dir.remove_file(&temp_name);
            return Err(WorkspaceSkillError::ToctouOrBaseMismatch {
                path: verified.display_full_path.clone(),
                reason: "target file identity changed right before rename".to_string(),
            });
        }
    } else if verified
        .parent_dir
        .symlink_metadata(&verified.file_name)
        .is_ok()
    {
        let _ = verified.parent_dir.remove_file(&temp_name);
        return Err(WorkspaceSkillError::ToctouOrBaseMismatch {
            path: verified.display_full_path.clone(),
            reason: "target file appeared concurrently before rename".to_string(),
        });
    }

    verified
        .parent_dir
        .rename(&temp_name, &verified.parent_dir, &verified.file_name)
        .map_err(|e| {
            let _ = verified.parent_dir.remove_file(&temp_name);
            WorkspaceSkillError::Io {
                path: verified.display_full_path.clone(),
                reason: format!("atomic rename failed: {e}"),
            }
        })?;

    Ok(backup_path)
}

struct AppliedRollbackRecord {
    root_id: String,
    relative_path: String,
    existed_before: bool,
    original_content: String,
}

/// Применяет многофайловый патч с предпроверкой всех баз и протоколом отката из памяти/бэкапа
/// при сбое на промежуточном файле (п. 3 `11.md` — честная обработка partial multi-file apply).
pub fn apply_multi_file_patch(
    guard: &WorkspacePathGuard,
    plan: &MultiFilePatchProposal,
    backup_dir: &Path,
) -> Result<Vec<String>, WorkspaceSkillError> {
    let mut rollback_journal: Vec<AppliedRollbackRecord> = Vec::new();
    let mut applied_paths: Vec<String> = Vec::new();

    for file_prop in &plan.files {
        let original_snapshot = if file_prop.file_exists {
            let v = guard.resolve_file_in_root(
                &file_prop.root_id,
                &file_prop.relative_path,
                FileCapabilityKind::Modify,
                false,
            );
            match v.and_then(|ver| read_verified_utf8_file(&ver)) {
                Ok((txt, sha, _)) if sha == file_prop.base_sha256 => txt,
                Ok((_, sha, _)) => {
                    let rollback_ok = rollback_applied_steps(guard, &rollback_journal);
                    return Err(WorkspaceSkillError::MultiFilePatchFailed {
                        failed_path: file_prop.display_path.clone(),
                        reason: format!(
                            "base_sha256 mismatch: expected '{}', found '{sha}'",
                            file_prop.base_sha256
                        ),
                        rollback_complete: rollback_ok,
                        applied_before_failure: applied_paths,
                    });
                }
                Err(err) => {
                    let rollback_ok = rollback_applied_steps(guard, &rollback_journal);
                    return Err(WorkspaceSkillError::MultiFilePatchFailed {
                        failed_path: file_prop.display_path.clone(),
                        reason: err.to_string(),
                        rollback_complete: rollback_ok,
                        applied_before_failure: applied_paths,
                    });
                }
            }
        } else {
            String::new()
        };

        match apply_single_file_patch(guard, file_prop, backup_dir) {
            Ok(_) => {
                rollback_journal.push(AppliedRollbackRecord {
                    root_id: file_prop.root_id.clone(),
                    relative_path: file_prop.relative_path.clone(),
                    existed_before: file_prop.file_exists,
                    original_content: original_snapshot,
                });
                applied_paths.push(file_prop.display_path.clone());
            }
            Err(err) => {
                let rollback_ok = rollback_applied_steps(guard, &rollback_journal);
                return Err(WorkspaceSkillError::MultiFilePatchFailed {
                    failed_path: file_prop.display_path.clone(),
                    reason: err.to_string(),
                    rollback_complete: rollback_ok,
                    applied_before_failure: applied_paths,
                });
            }
        }
    }

    Ok(applied_paths)
}

fn rollback_applied_steps(
    guard: &WorkspacePathGuard,
    steps: &[AppliedRollbackRecord],
) -> bool {
    let mut all_ok = true;
    for step in steps.iter().rev() {
        if step.existed_before {
            if let Ok(ver) = guard.resolve_file_in_root(
                &step.root_id,
                &step.relative_path,
                FileCapabilityKind::Modify,
                false,
            ) {
                if ver
                    .parent_dir
                    .write(&ver.file_name, step.original_content.as_bytes())
                    .is_err()
                {
                    all_ok = false;
                }
            } else {
                all_ok = false;
            }
        } else if let Ok(ver) = guard.resolve_file_in_root(
            &step.root_id,
            &step.relative_path,
            FileCapabilityKind::Create,
            false,
        ) {
            if ver.parent_dir.remove_file(&ver.file_name).is_err() {
                all_ok = false;
            }
        } else {
            all_ok = false;
        }
    }
    all_ok
}

/// Безопасное удаление файла путём перемещения в карантин с манифестом и политикой хранения (п. 3 `11.md`).
pub fn quarantine_delete_file(
    guard: &WorkspacePathGuard,
    root_id: &str,
    relative_path: &str,
    expected_base_sha256: Option<&str>,
    quarantine_cfg: &QuarantinePolicyConfig,
) -> Result<QuarantineEntryManifest, WorkspaceSkillError> {
    let verified =
        guard.resolve_file_in_root(root_id, relative_path, FileCapabilityKind::Delete, false)?;
    let (content, actual_sha, id) = read_verified_utf8_file(&verified)?;

    if let Some(expected) = expected_base_sha256 {
        if expected != actual_sha {
            return Err(WorkspaceSkillError::ToctouOrBaseMismatch {
                path: verified.display_full_path.clone(),
                reason: format!(
                    "delete base_sha256 mismatch: expected '{expected}', found '{actual_sha}'"
                ),
            });
        }
    }

    fs::create_dir_all(&quarantine_cfg.quarantine_dir).map_err(|e| WorkspaceSkillError::Io {
        path: quarantine_cfg.quarantine_dir.display().to_string(),
        reason: e.to_string(),
    })?;

    let entry_id = Uuid::now_v7().to_string();
    let q_file_path = quarantine_cfg
        .quarantine_dir
        .join(format!("{entry_id}.quarantine"));
    let q_meta_path = quarantine_cfg
        .quarantine_dir
        .join(format!("{entry_id}.json"));

    fs::write(&q_file_path, content.as_bytes()).map_err(|e| WorkspaceSkillError::Io {
        path: q_file_path.display().to_string(),
        reason: e.to_string(),
    })?;

    let now_ts = jiff::Timestamp::now();
    let purge_after = now_ts
        .checked_add(jiff::Span::new().hours(quarantine_cfg.retention_days as i64 * 24))
        .unwrap_or(now_ts);

    let policy_desc = if quarantine_cfg.allow_permanent_purge_after_retention {
        format!(
            "Quarantine retention {} days; eligible for automatic purge after {}",
            quarantine_cfg.retention_days, purge_after
        )
    } else {
        format!(
            "Quarantine retention {} days; permanent deletion requires explicit owner action",
            quarantine_cfg.retention_days
        )
    };

    let manifest = QuarantineEntryManifest {
        entry_id: entry_id.clone(),
        root_id: verified.root_id.clone(),
        original_relative_path: verified.normalized_relative_str.clone(),
        original_display_path: verified.display_full_path.clone(),
        quarantined_file_path: dunce::simplified(&q_file_path).display().to_string(),
        content_sha256: actual_sha,
        size_bytes: id.size_bytes,
        deleted_at_utc: now_ts.to_string(),
        purge_eligible_after_utc: purge_after.to_string(),
        permanent_delete_policy: policy_desc,
    };

    let manifest_json =
        serde_json::to_string_pretty(&manifest).map_err(|e| WorkspaceSkillError::Io {
            path: q_meta_path.display().to_string(),
            reason: e.to_string(),
        })?;
    fs::write(&q_meta_path, manifest_json.as_bytes()).map_err(|e| WorkspaceSkillError::Io {
        path: q_meta_path.display().to_string(),
        reason: e.to_string(),
    })?;

    verified
        .parent_dir
        .remove_file(&verified.file_name)
        .map_err(|e| WorkspaceSkillError::Io {
            path: verified.display_full_path.clone(),
            reason: format!("failed to remove file after quarantine copy: {e}"),
        })?;

    Ok(manifest)
}

// ============================================================================
// Навыки `fs.read`, `fs.list`, `fs.propose_patch`, `fs.apply_patch`, `fs.delete`
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FsReadSkillArgs {
    pub root_id: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FsReadSkillResult {
    pub root_id: String,
    pub relative_path: String,
    pub display_path: String,
    pub base_sha256: String,
    pub size_bytes: u64,
    pub content: String,
    pub disallow_automatic_external_forwarding: bool,
}

pub struct FsReadSkill {
    descriptor: SkillDescriptor,
    guard: Arc<WorkspacePathGuard>,
}

impl FsReadSkill {
    pub fn new(guard: Arc<WorkspacePathGuard>) -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::FsRead);
        Self {
            descriptor: SkillDescriptor {
                name: "fs.read".to_string(),
                description: "Чтение UTF-8 файла внутри разрешённого рабочего корня с возвратом base_sha256".to_string(),
                required_capability: Capability::FsRead,
                risk_class: SkillRiskClass::ReadOnly,
                read_only: true,
                parameters_json_schema: schema_value::<FsReadSkillArgs>(),
                id: "fs.read".to_string(),
                version: "1.0.0".to_string(),
                semantic_description: "Безопасное дескрипторное чтение текстового файла внутри разрешённого корня. Результат не пересылается во внешние каналы автоматически.".to_string(),
                aliases: vec!["read_file".to_string(), "прочитать_файл".to_string()],
                intent_examples: vec!["прочитай файл в рабочем каталоге".to_string()],
                result_json_schema: schema_value::<FsReadSkillResult>(),
                capabilities,
                side_effect_class: SideEffectClass::ReadOnly,
                timeout_ms: 5_000,
                retry_policy: SkillRetryPolicy::no_retry(),
                idempotency: IdempotencyCapabilities::pure_read_only(),
                approval_requirement: ApprovalRequirement::ConditionalPolicy,
                result_limits: SkillResultLimits {
                    max_output_bytes: 64 * 1024,
                    max_items: 1,
                },
                test_cases: vec![SkillSmokeTestCase {
                    name: "valid_fs_read".to_string(),
                    args_json: json!({ "root_id": "workspace", "path": "README.md" }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                }],
            },
            guard,
        }
    }

    pub fn requires_sensitive_approval(&self, validated_args: &Value) -> bool {
        let root_id = validated_args
            .get("root_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        self.guard
            .get_root(root_id)
            .map(|r| r.sensitive_read)
            .unwrap_or(false)
    }
}

impl Skill for FsReadSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn requires_approval_for_call(&self, validated_args: &Value) -> bool {
        self.requires_sensitive_approval(validated_args)
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let args: FsReadSkillArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        if args.root_id.trim().is_empty() || args.path.trim().is_empty() {
            return Err("root_id and path must not be empty".to_string());
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let args: FsReadSkillArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        let verified = self
            .guard
            .resolve_file_in_root(&args.root_id, &args.path, FileCapabilityKind::Read, false)
            .map_err(|e| e.to_string())?;
        Ok(vec![ResolvedTarget {
            kind: if verified.sensitive_read {
                "sensitive_workspace_file".to_string()
            } else {
                "workspace_file".to_string()
            },
            identifier: format!("{}:{}", verified.root_id, verified.normalized_relative_str),
            summary: format!("Чтение файла {}", verified.display_full_path),
        }])
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        _ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let args: FsReadSkillArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let verified = self
                .guard
                .resolve_file_in_root(&args.root_id, &args.path, FileCapabilityKind::Read, false)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let (content, sha, id) = read_verified_utf8_file(&verified)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let res = FsReadSkillResult {
                root_id: verified.root_id,
                relative_path: verified.normalized_relative_str,
                display_path: verified.display_full_path.clone(),
                base_sha256: sha.clone(),
                size_bytes: id.size_bytes,
                content,
                disallow_automatic_external_forwarding: true,
            };
            let structured = serde_json::to_value(&res)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            Ok(SkillExecutionOutput {
                content: serde_json::to_string(&structured).unwrap_or_default(),
                contains_external_claims: false,
                structured_output: Some(structured),
                outcome: OperationOutcome::Succeeded,
                provider_reference: Some(format!("sha256:{sha}")),
                observed_effect: ObservedEffect::ReadItems { count: 1 },
                safe_summary: format!(
                    "fs.read '{}': {} байт (base_sha256={})",
                    res.display_path,
                    res.size_bytes,
                    &sha[..12]
                ),
                retryability: Retryability::Retryable,
                evidence: vec![SkillEvidenceRef {
                    evidence_id: format!("fs:{}:{}", res.root_id, res.relative_path),
                    source_id: res.display_path,
                    locator_summary: format!("sha256:{sha}"),
                    verification_state: VerificationState::Supported,
                }],
            })
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FsPatchSkillArgs {
    pub root_id: String,
    pub path: String,
    pub expected_base_sha256: String,
    pub expected_diff_sha256: String,
    pub proposed_new_content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FsPatchSkillResult {
    pub applied: bool,
    pub display_path: String,
    pub new_sha256: String,
    pub backup_path: Option<String>,
}

pub struct FsApplyPatchSkill {
    descriptor: SkillDescriptor,
    guard: Arc<WorkspacePathGuard>,
    backup_dir: PathBuf,
}

impl FsApplyPatchSkill {
    pub fn new(guard: Arc<WorkspacePathGuard>, backup_dir: PathBuf) -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::FsModify);
        capabilities.insert(Capability::FsCreate);
        Self {
            descriptor: SkillDescriptor {
                name: "fs.apply_patch".to_string(),
                description: "Применение одобренного владельцем изменения файла со строгой проверкой base_sha256 и diff_sha256".to_string(),
                required_capability: Capability::FsModify,
                risk_class: SkillRiskClass::MutatingRequiresApproval,
                read_only: false,
                parameters_json_schema: schema_value::<FsPatchSkillArgs>(),
                id: "fs.apply_patch".to_string(),
                version: "1.0.0".to_string(),
                semantic_description: "Применяет патч к файлу внутри разрешённого корня только если текущий base_sha256 и diff_sha256 совпадают с одобренными владельцем.".to_string(),
                aliases: vec!["apply_file_patch".to_string(), "изменить_файл".to_string()],
                intent_examples: vec!["примени одобренный патч к файлу".to_string()],
                result_json_schema: schema_value::<FsPatchSkillResult>(),
                capabilities,
                side_effect_class: SideEffectClass::LocalStateMutation,
                timeout_ms: 10_000,
                retry_policy: SkillRetryPolicy::no_retry(),
                idempotency: IdempotencyCapabilities::non_idempotent_external(),
                approval_requirement: ApprovalRequirement::AlwaysHighImpact,
                result_limits: SkillResultLimits::default(),
                test_cases: vec![SkillSmokeTestCase {
                    name: "valid_patch_args".to_string(),
                    args_json: json!({
                        "root_id": "workspace",
                        "path": "src/main.rs",
                        "expected_base_sha256": "new_file_absent",
                        "expected_diff_sha256": "0123456789abcdef",
                        "proposed_new_content": "fn main() {}\n"
                    }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                }],
            },
            guard,
            backup_dir,
        }
    }
}

impl Skill for FsApplyPatchSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let args: FsPatchSkillArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        if args.root_id.trim().is_empty()
            || args.path.trim().is_empty()
            || args.expected_base_sha256.trim().is_empty()
            || args.expected_diff_sha256.trim().is_empty()
        {
            return Err(
                "root_id, path, expected_base_sha256, and expected_diff_sha256 must not be empty"
                    .to_string(),
            );
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let args: FsPatchSkillArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        let proposal = prepare_single_file_patch(
            &self.guard,
            &args.root_id,
            &args.path,
            &args.proposed_new_content,
            BackupPolicy::RequiredBeforeModify,
        )
        .map_err(|e| e.to_string())?;
        Ok(vec![ResolvedTarget {
            kind: "workspace_file_patch".to_string(),
            identifier: format!("{}:{}", proposal.root_id, proposal.relative_path),
            summary: format!("Патч файла {}", proposal.display_path),
        }])
    }

    fn build_approval_preview(
        &self,
        validated_args: &Value,
        _resolved_targets: &[ResolvedTarget],
    ) -> ApprovalPreview {
        let args: Result<FsPatchSkillArgs, _> = serde_json::from_value(validated_args.clone());
        if let Ok(a) = args {
            if let Ok(prop) = prepare_single_file_patch(
                &self.guard,
                &a.root_id,
                &a.path,
                &a.proposed_new_content,
                BackupPolicy::RequiredBeforeModify,
            ) {
                return ApprovalPreview {
                    recipient: None,
                    target_path: Some(prop.display_path.clone()),
                    diff_preview: Some(truncate_utf8_bytes(&prop.unified_diff, 2048)),
                    scheduled_time: None,
                    timezone: None,
                    effect_summary: format!(
                        "Изменение файла {} (base={}, diff={}, backup={:?})",
                        prop.display_path,
                        &prop.base_sha256[..12.min(prop.base_sha256.len())],
                        &prop.diff_sha256[..12.min(prop.diff_sha256.len())],
                        prop.backup_policy
                    ),
                };
            }
        }
        ApprovalPreview {
            recipient: None,
            target_path: validated_args
                .get("path")
                .and_then(Value::as_str)
                .map(str::to_string),
            diff_preview: None,
            scheduled_time: None,
            timezone: None,
            effect_summary: self.descriptor.description.clone(),
        }
    }

    /// Возвращает актуальный `base_sha256` файла с диска: если файл изменился во время ожидания подтверждения,
    /// `ApprovalManager::verify_post_approval_integrity` отклонит операцию (п. 3 `11.md`, N10).
    fn expected_resource_revision(&self, validated_args: &Value) -> Option<String> {
        let args: FsPatchSkillArgs = serde_json::from_value(validated_args.clone()).ok()?;
        let prop = prepare_single_file_patch(
            &self.guard,
            &args.root_id,
            &args.path,
            &args.proposed_new_content,
            BackupPolicy::RequiredBeforeModify,
        )
        .ok()?;
        if prop.base_sha256 != args.expected_base_sha256 {
            return Some(format!("mismatch_on_disk:{}", prop.base_sha256));
        }
        Some(prop.base_sha256)
    }

    fn content_attachment_hashes(&self, validated_args: &Value) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        if let Ok(args) = serde_json::from_value::<FsPatchSkillArgs>(validated_args.clone()) {
            map.insert("diff_sha256".to_string(), args.expected_diff_sha256);
            map.insert(
                "proposed_new_content".to_string(),
                sha256_bytes_hex(args.proposed_new_content.as_bytes()),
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
            let args: FsPatchSkillArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;

            let current_prop = prepare_single_file_patch(
                &self.guard,
                &args.root_id,
                &args.path,
                &args.proposed_new_content,
                BackupPolicy::RequiredBeforeModify,
            )
            .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;

            if current_prop.base_sha256 != args.expected_base_sha256 {
                return Err(CoreError::ResourceRejected(format!(
                    "base_sha256 mismatch before apply: expected '{}', actual '{}'",
                    args.expected_base_sha256, current_prop.base_sha256
                )));
            }
            if current_prop.diff_sha256 != args.expected_diff_sha256 {
                return Err(CoreError::ResourceRejected(format!(
                    "diff_sha256 mismatch before apply: expected '{}', actual '{}'",
                    args.expected_diff_sha256, current_prop.diff_sha256
                )));
            }

            let backup = apply_single_file_patch(&self.guard, &current_prop, &self.backup_dir)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;

            let new_sha = sha256_bytes_hex(args.proposed_new_content.as_bytes());
            let res = FsPatchSkillResult {
                applied: true,
                display_path: current_prop.display_path.clone(),
                new_sha256: new_sha.clone(),
                backup_path: backup.map(|p| dunce::simplified(&p).display().to_string()),
            };
            let structured = serde_json::to_value(&res)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            Ok(SkillExecutionOutput {
                content: serde_json::to_string(&structured).unwrap_or_default(),
                contains_external_claims: false,
                structured_output: Some(structured),
                outcome: OperationOutcome::Succeeded,
                provider_reference: Some(format!("sha256:{new_sha}")),
                observed_effect: ObservedEffect::ExternalAction {
                    summary: format!("Применён патч к {}", res.display_path),
                },
                safe_summary: format!(
                    "fs.apply_patch '{}': успешно (new_sha256={})",
                    res.display_path,
                    &new_sha[..12]
                ),
                retryability: Retryability::RequiresNewApproval,
                evidence: Vec::new(),
            })
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FsDeleteSkillArgs {
    pub root_id: String,
    pub path: String,
    pub expected_base_sha256: String,
}

pub struct FsDeleteSkill {
    descriptor: SkillDescriptor,
    guard: Arc<WorkspacePathGuard>,
    quarantine_cfg: QuarantinePolicyConfig,
}

impl FsDeleteSkill {
    pub fn new(guard: Arc<WorkspacePathGuard>, quarantine_cfg: QuarantinePolicyConfig) -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::FsDelete);
        Self {
            descriptor: SkillDescriptor {
                name: "fs.delete".to_string(),
                description: "Удаление файла внутри разрешённого корня через помещение в карантин с манифестом".to_string(),
                required_capability: Capability::FsDelete,
                risk_class: SkillRiskClass::MutatingRequiresApproval,
                read_only: false,
                parameters_json_schema: schema_value::<FsDeleteSkillArgs>(),
                id: "fs.delete".to_string(),
                version: "1.0.0".to_string(),
                semantic_description: "Перемещает удаляемый файл в локальный карантин с проверкой expected_base_sha256 и записью политики окончательного удаления.".to_string(),
                aliases: vec!["delete_file".to_string(), "удалить_файл".to_string()],
                intent_examples: vec!["удали файл в карантин".to_string()],
                result_json_schema: schema_value::<QuarantineEntryManifest>(),
                capabilities,
                side_effect_class: SideEffectClass::LocalStateMutation,
                timeout_ms: 8_000,
                retry_policy: SkillRetryPolicy::no_retry(),
                idempotency: IdempotencyCapabilities::non_idempotent_external(),
                approval_requirement: ApprovalRequirement::AlwaysHighImpact,
                result_limits: SkillResultLimits::default(),
                test_cases: vec![SkillSmokeTestCase {
                    name: "valid_delete_args".to_string(),
                    args_json: json!({
                        "root_id": "workspace",
                        "path": "obsolete.txt",
                        "expected_base_sha256": "0123456789abcdef"
                    }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                }],
            },
            guard,
            quarantine_cfg,
        }
    }
}

impl Skill for FsDeleteSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let args: FsDeleteSkillArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        if args.root_id.trim().is_empty()
            || args.path.trim().is_empty()
            || args.expected_base_sha256.trim().is_empty()
        {
            return Err("root_id, path, and expected_base_sha256 must not be empty".to_string());
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let args: FsDeleteSkillArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        let verified = self
            .guard
            .resolve_file_in_root(&args.root_id, &args.path, FileCapabilityKind::Delete, false)
            .map_err(|e| e.to_string())?;
        Ok(vec![ResolvedTarget {
            kind: "workspace_file_delete".to_string(),
            identifier: format!("{}:{}", verified.root_id, verified.normalized_relative_str),
            summary: format!("Удаление файла в карантин: {}", verified.display_full_path),
        }])
    }

    fn expected_resource_revision(&self, validated_args: &Value) -> Option<String> {
        let args: FsDeleteSkillArgs = serde_json::from_value(validated_args.clone()).ok()?;
        let verified = self
            .guard
            .resolve_file_in_root(&args.root_id, &args.path, FileCapabilityKind::Delete, false)
            .ok()?;
        let (_, actual_sha, _) = read_verified_utf8_file(&verified).ok()?;
        if actual_sha != args.expected_base_sha256 {
            return Some(format!("mismatch_on_disk:{actual_sha}"));
        }
        Some(actual_sha)
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        _ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let args: FsDeleteSkillArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let manifest = quarantine_delete_file(
                &self.guard,
                &args.root_id,
                &args.path,
                Some(&args.expected_base_sha256),
                &self.quarantine_cfg,
            )
            .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let structured = serde_json::to_value(&manifest)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            Ok(SkillExecutionOutput {
                content: serde_json::to_string(&structured).unwrap_or_default(),
                contains_external_claims: false,
                structured_output: Some(structured),
                outcome: OperationOutcome::Succeeded,
                provider_reference: Some(format!("quarantine:{}", manifest.entry_id)),
                observed_effect: ObservedEffect::ExternalAction {
                    summary: format!(
                        "Файл {} перемещён в карантин ({})",
                        manifest.original_display_path, manifest.permanent_delete_policy
                    ),
                },
                safe_summary: format!(
                    "fs.delete '{}': перемещён в карантин {}",
                    manifest.original_display_path, manifest.entry_id
                ),
                retryability: Retryability::NonRetryable,
                evidence: Vec::new(),
            })
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FsListSkillArgs {
    pub root_id: String,
    #[serde(default)]
    pub subpath: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FsListEntryDto {
    pub name: String,
    pub is_dir: bool,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FsListSkillResult {
    pub root_id: String,
    pub display_dir: String,
    pub entries: Vec<FsListEntryDto>,
    pub skipped_reparse_points: usize,
    pub disallow_automatic_external_forwarding: bool,
}

pub struct FsListSkill {
    descriptor: SkillDescriptor,
    guard: Arc<WorkspacePathGuard>,
}

impl FsListSkill {
    pub fn new(guard: Arc<WorkspacePathGuard>) -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::FsList);
        Self {
            descriptor: SkillDescriptor {
                name: "fs.list".to_string(),
                description: "Список файлов и подкаталогов одного уровня внутри разрешённого корня без перехода по симлинкам".to_string(),
                required_capability: Capability::FsList,
                risk_class: SkillRiskClass::ReadOnly,
                read_only: true,
                parameters_json_schema: schema_value::<FsListSkillArgs>(),
                id: "fs.list".to_string(),
                version: "1.0.0".to_string(),
                semantic_description: "Возвращает содержимое каталога внутри разрешённого корня через cap_std::fs::Dir.".to_string(),
                aliases: vec!["list_dir".to_string(), "список_файлов".to_string()],
                intent_examples: vec!["покажи файлы в каталоге".to_string()],
                result_json_schema: schema_value::<FsListSkillResult>(),
                capabilities,
                side_effect_class: SideEffectClass::ReadOnly,
                timeout_ms: 4_000,
                retry_policy: SkillRetryPolicy::no_retry(),
                idempotency: IdempotencyCapabilities::pure_read_only(),
                approval_requirement: ApprovalRequirement::Never,
                result_limits: SkillResultLimits::default(),
                test_cases: vec![SkillSmokeTestCase {
                    name: "valid_fs_list".to_string(),
                    args_json: json!({ "root_id": "workspace" }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                }],
            },
            guard,
        }
    }
}

impl Skill for FsListSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let args: FsListSkillArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        if args.root_id.trim().is_empty() {
            return Err("root_id cannot be empty".to_string());
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let args: FsListSkillArgs =
            serde_json::from_value(validated_args.clone()).map_err(|e| e.to_string())?;
        let sub = args.subpath.as_deref().unwrap_or(".");
        let (_, canon_root, rel, _) = self
            .guard
            .resolve_directory_in_root(&args.root_id, sub, FileCapabilityKind::List)
            .map_err(|e| e.to_string())?;
        let disp = dunce::simplified(&canon_root.join(&rel)).display().to_string();
        Ok(vec![ResolvedTarget {
            kind: "workspace_dir_list".to_string(),
            identifier: format!("{}:{}", args.root_id, rel.display()),
            summary: format!("Чтение списка файлов каталога {disp}"),
        }])
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        _ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let args: FsListSkillArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let sub = args.subpath.as_deref().unwrap_or(".");
            let (spec, canon_root, rel, dir) = self
                .guard
                .resolve_directory_in_root(&args.root_id, sub, FileCapabilityKind::List)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;

            let mut entries = Vec::new();
            let mut skipped_reparse = 0usize;
            let read_dir = dir
                .entries()
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            for entry_res in read_dir {
                let Ok(entry) = entry_res else { continue };
                let name = entry.file_name().to_string_lossy().into_owned();
                let Ok(meta) = dir.symlink_metadata(&name) else {
                    continue;
                };
                if is_cap_metadata_reparse_or_symlink(&meta) {
                    skipped_reparse += 1;
                    continue;
                }
                entries.push(FsListEntryDto {
                    name,
                    is_dir: meta.is_dir(),
                    size_bytes: if meta.is_file() { meta.len() } else { 0 },
                });
            }
            entries.sort_by(|a, b| a.name.cmp(&b.name));

            let disp = dunce::simplified(&canon_root.join(&rel)).display().to_string();
            let res = FsListSkillResult {
                root_id: spec.root_id,
                display_dir: disp.clone(),
                entries,
                skipped_reparse_points: skipped_reparse,
                disallow_automatic_external_forwarding: true,
            };
            let structured = serde_json::to_value(&res)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            Ok(SkillExecutionOutput {
                content: serde_json::to_string(&structured).unwrap_or_default(),
                contains_external_claims: false,
                structured_output: Some(structured),
                outcome: OperationOutcome::Succeeded,
                provider_reference: Some("cap_std_dir_entries".to_string()),
                observed_effect: ObservedEffect::ReadItems {
                    count: res.entries.len(),
                },
                safe_summary: format!("fs.list '{}': {} записей", disp, res.entries.len()),
                retryability: Retryability::Retryable,
                evidence: Vec::new(),
            })
        })
    }
}