// tests/stage11_fs_coding_sandbox_and_approvals_tests.rs
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::process::Command as StdCommand;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use jarvis::core::request::{OperationId, RequestId, SessionId, UserId};
use jarvis::security::approvals::{
    ApprovalDecision, ApprovalManager, ApprovalPayload, ApprovalPreview, ApprovalVote,
};
use jarvis::security::policy::Capability;
use jarvis::skills::{
    apply_multi_file_patch, apply_single_file_patch, build_sanitized_environment,
    prepare_multi_file_patch, prepare_single_file_patch, quarantine_delete_file,
    register_stage11_workspace_skills, validate_test_filter_arg, AllowedRootSpec,
    ApprovalRequirement, BackupPolicy, CodePatchProposeSkill, CodeReadRangeSkill, CodeSearchSkill,
    CodeSymbolsSkill, CodeTreeSkill, FileCapabilityKind, FsApplyPatchSkill, FsListSkill,
    FsReadSkill, ProcessSandboxRunner, QuarantinePolicyConfig, SandboxExecutionMode,
    SandboxLimitsConfig, SideEffectClass, Skill, SkillCatalog, SkillContext,
    TelegramNotifyOwnerPlaceholderSkill, TestProfileSpec, WindowsJobSandboxRunner,
    WorkspacePathGuard, WorkspaceSkillError, WorkspaceSkillsConfig,
};

fn dummy_skill_ctx() -> SkillContext {
    let req_id: RequestId = serde_json::from_value(json!(Uuid::now_v7().to_string())).unwrap();
    let op_id: OperationId = serde_json::from_value(json!(Uuid::now_v7().to_string())).unwrap();
    let user_id: UserId = serde_json::from_value(json!(Uuid::now_v7().to_string())).unwrap();
    let session_id: SessionId = serde_json::from_value(json!(Uuid::now_v7().to_string())).unwrap();
    SkillContext {
        request_id: req_id,
        operation_id: op_id,
        user_id,
        session_id,
        cancel_token: CancellationToken::new(),
    }
}

fn full_ops_set() -> BTreeSet<FileCapabilityKind> {
    [
        FileCapabilityKind::Read,
        FileCapabilityKind::List,
        FileCapabilityKind::Create,
        FileCapabilityKind::Modify,
        FileCapabilityKind::Delete,
        FileCapabilityKind::Execute,
    ]
    .into_iter()
    .collect()
}

#[test]
fn test_path_traversal_outside_root_8_3_ads_and_sensitive_read() {
    let tmp = TempDir::new().unwrap();
    let root_dir = tmp.path().join("workspace_root");
    let sensitive_dir = tmp.path().join("sensitive_root");
    let outside_dir = tmp.path().join("outside_root");
    fs::create_dir_all(&root_dir).unwrap();
    fs::create_dir_all(&sensitive_dir).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();

    fs::write(root_dir.join("hello.txt"), "привет, мир\n").unwrap();
    fs::write(sensitive_dir.join("notes.txt"), "чувствительные данные\n").unwrap();
    let outside_file = outside_dir.join("secret.txt");
    fs::write(&outside_file, "top_secret").unwrap();

    let mut read_only_ops = BTreeSet::new();
    read_only_ops.insert(FileCapabilityKind::Read);

    let guard = WorkspacePathGuard::new(vec![
        AllowedRootSpec {
            root_id: "ws".to_string(),
            path: root_dir.clone(),
            allowed_ops: read_only_ops.clone(),
            sensitive_read: false,
            max_file_bytes: 1024 * 1024,
        },
        AllowedRootSpec {
            root_id: "sens".to_string(),
            path: sensitive_dir.clone(),
            allowed_ops: read_only_ops,
            sensitive_read: true,
            max_file_bytes: 1024 * 1024,
        },
    ])
    .unwrap();

    // 1. Запрет ../ и абсолютных путей вне root
    assert!(matches!(
        guard.resolve_file_in_root("ws", "../outside_root/secret.txt", FileCapabilityKind::Read, false),
        Err(WorkspaceSkillError::PathViolation { .. })
    ));
    assert!(matches!(
        guard.resolve_file_in_root(
            "ws",
            &outside_file.display().to_string(),
            FileCapabilityKind::Read,
            false
        ),
        Err(WorkspaceSkillError::PathViolation { .. })
    ));

    // 2. Запрет UNC (\\?\), коротких 8.3-имён (~), ADS (:) и зарезервированных имён DOS
    assert!(matches!(
        guard.resolve_file_in_root("ws", "\\\\?\\C:\\Windows\\win.ini", FileCapabilityKind::Read, false),
        Err(WorkspaceSkillError::PathViolation { .. })
    ));
    assert!(matches!(
        guard.resolve_file_in_root("ws", "PROGRA~1/file.txt", FileCapabilityKind::Read, false),
        Err(WorkspaceSkillError::PathViolation { .. })
    ));
    assert!(matches!(
        guard.resolve_file_in_root("ws", "hello.txt:stream", FileCapabilityKind::Read, false),
        Err(WorkspaceSkillError::PathViolation { .. })
    ));
    assert!(matches!(
        guard.resolve_file_in_root("ws", "NUL.txt", FileCapabilityKind::Read, false),
        Err(WorkspaceSkillError::PathViolation { .. })
    ));
    assert!(matches!(
        guard.resolve_file_in_root("ws", "hello.txt.", FileCapabilityKind::Read, false),
        Err(WorkspaceSkillError::PathViolation { .. })
    ));

    // 3. Раздельные capabilities: Modify отклонён на Read-only корне
    assert!(matches!(
        guard.resolve_file_in_root("ws", "hello.txt", FileCapabilityKind::Modify, false),
        Err(WorkspaceSkillError::CapabilityNotAllowedOnRoot {
            capability: FileCapabilityKind::Modify,
            ..
        })
    ));

    // 4. Канонический путь для UI не содержит префикса \\?\
    let verified = guard
        .resolve_file_in_root("ws", "hello.txt", FileCapabilityKind::Read, false)
        .unwrap();
    assert!(!verified.display_full_path.starts_with("\\\\?\\"));

    // 5. Чувствительное чтение (`sensitive_read = true`) требует подтверждения владельца
    let read_skill = FsReadSkill::new(Arc::new(guard));
    assert!(!read_skill.requires_approval_for_call(&json!({
        "root_id": "ws",
        "path": "hello.txt"
    })));
    assert!(read_skill.requires_approval_for_call(&json!({
        "root_id": "sens",
        "path": "notes.txt"
    })));
}

#[tokio::test]
async fn test_windows_junction_reparse_point_and_symlink_race_blocked() {
    let tmp = TempDir::new().unwrap();
    let root_dir = tmp.path().join("workspace");
    let outside_dir = tmp.path().join("outside_secret");
    fs::create_dir_all(&root_dir).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();
    fs::write(root_dir.join("safe.rs"), "pub fn safe() {}\n").unwrap();
    fs::write(outside_dir.join("leaked.txt"), "DO_NOT_READ\n").unwrap();

    let guard = Arc::new(
        WorkspacePathGuard::new(vec![AllowedRootSpec {
            root_id: "ws".to_string(),
            path: root_dir.clone(),
            allowed_ops: full_ops_set(),
            sensitive_read: false,
            max_file_bytes: 1024 * 1024,
        }])
        .unwrap(),
    );

    #[cfg(windows)]
    {
        let junction_path = root_dir.join("junction_escape");
        let status = StdCommand::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction_path.display().to_string(),
                &outside_dir.display().to_string(),
            ])
            .status()
            .expect("failed to invoke cmd mklink /J");
        assert!(status.success(), "mklink /J must succeed on Windows NTFS");

        // Попытка чтения или модификации через NTFS junction обязана блокироваться как ReparsePointBlocked
        let res_read = guard.resolve_file_in_root(
            "ws",
            "junction_escape/leaked.txt",
            FileCapabilityKind::Read,
            false,
        );
        assert!(
            matches!(res_read, Err(WorkspaceSkillError::ReparsePointBlocked { .. })),
            "expected ReparsePointBlocked on junction traversal, got: {res_read:?}"
        );

        let res_dir = guard.resolve_directory_in_root(
            "ws",
            "junction_escape",
            FileCapabilityKind::List,
        );
        assert!(matches!(
            res_dir,
            Err(WorkspaceSkillError::ReparsePointBlocked { .. })
        ));

        // code.tree и fs.list обязаны пропускать reparse point, не раскрывая файлы вне корня
        let tree_skill = CodeTreeSkill::new(guard.clone(), 4, 100);
        let tree_out = tree_skill
            .execute(json!({ "root_id": "ws" }), dummy_skill_ctx())
            .await
            .unwrap();
        let tree_json = tree_out.structured_output.unwrap();
        assert!(
            tree_json["skipped_reparse_points"].as_u64().unwrap_or(0) >= 1,
            "code.tree must count and skip NTFS junction"
        );
        assert!(!tree_out.content.contains("leaked.txt"));

        let list_skill = FsListSkill::new(guard.clone());
        let list_out = list_skill
            .execute(json!({ "root_id": "ws" }), dummy_skill_ctx())
            .await
            .unwrap();
        let list_json = list_out.structured_output.unwrap();
        assert!(list_json["skipped_reparse_points"].as_u64().unwrap_or(0) >= 1);

        // Symlink / Junction race (TOCTOU): готовим патч для `sub/target.txt`,
        // затем до применения подменяем каталог `sub` на junction к `outside_dir`.
        let sub_dir = root_dir.join("sub");
        fs::create_dir_all(&sub_dir).unwrap();
        fs::write(sub_dir.join("target.txt"), "v1\n").unwrap();

        let proposal = prepare_single_file_patch(
            &guard,
            "ws",
            "sub/target.txt",
            "v2\n",
            BackupPolicy::RequiredBeforeModify,
        )
        .unwrap();

        // Имитируем атаку гонки между предложением/одобрением и применением:
        fs::remove_dir_all(&sub_dir).unwrap();
        let race_status = StdCommand::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &sub_dir.display().to_string(),
                &outside_dir.display().to_string(),
            ])
            .status()
            .unwrap();
        assert!(race_status.success());

        let backup_dir = tmp.path().join("backups");
        let apply_res = apply_single_file_patch(&guard, &proposal, &backup_dir);
        assert!(
            matches!(apply_res, Err(WorkspaceSkillError::ReparsePointBlocked { .. })),
            "symlink/junction swap before apply must be blocked: {apply_res:?}"
        );
        assert!(!outside_dir.join("target.txt").exists());
    }
}

#[tokio::test]
async fn test_modified_base_file_tampered_diff_and_duplicate_approval() {
    let tmp = TempDir::new().unwrap();
    let root_dir = tmp.path().join("ws");
    let backup_dir = tmp.path().join("backups");
    fs::create_dir_all(&root_dir).unwrap();

    let file_path = root_dir.join("lib.rs");
    fs::write(&file_path, "pub fn version() -> u32 { 1 }\n").unwrap();

    let guard = Arc::new(
        WorkspacePathGuard::new(vec![AllowedRootSpec {
            root_id: "ws".to_string(),
            path: root_dir.clone(),
            allowed_ops: full_ops_set(),
            sensitive_read: false,
            max_file_bytes: 1024 * 1024,
        }])
        .unwrap(),
    );

    let proposal = prepare_single_file_patch(
        &guard,
        "ws",
        "lib.rs",
        "pub fn version() -> u32 { 2 }\n",
        BackupPolicy::RequiredBeforeModify,
    )
    .unwrap();
    assert!(proposal.unified_diff.contains("-pub fn version() -> u32 { 1 }"));
    assert!(proposal.unified_diff.contains("+pub fn version() -> u32 { 2 }"));

    // 1. Попытка применить патч с изменённым содержимым (не совпадает diff_sha256)
    let mut tampered = proposal.clone();
    tampered.proposed_new_content = "pub fn version() -> u32 { 999 }\n".to_string();
    let err_tampered = apply_single_file_patch(&guard, &tampered, &backup_dir).unwrap_err();
    assert!(matches!(
        err_tampered,
        WorkspaceSkillError::ToctouOrBaseMismatch { .. }
    ));
    assert_eq!(
        fs::read_to_string(&file_path).unwrap(),
        "pub fn version() -> u32 { 1 }\n"
    );

    // 2. Изменение базового файла на диске после показа diff владельцу
    fs::write(&file_path, "pub fn version() -> u32 { 100 }\n").unwrap();
    let patch_skill = FsApplyPatchSkill::new(guard.clone(), backup_dir.clone());
    let skill_args = json!({
        "root_id": "ws",
        "path": "lib.rs",
        "expected_base_sha256": proposal.base_sha256,
        "expected_diff_sha256": proposal.diff_sha256,
        "proposed_new_content": proposal.proposed_new_content,
    });
    let rev_check = patch_skill.expected_resource_revision(&skill_args).unwrap();
    assert!(
        rev_check.starts_with("mismatch_on_disk:"),
        "post-approval revision check must detect modified base file"
    );

    let err_base = apply_single_file_patch(&guard, &proposal, &backup_dir).unwrap_err();
    assert!(matches!(
        err_base,
        WorkspaceSkillError::ToctouOrBaseMismatch { .. }
    ));
    assert_eq!(
        fs::read_to_string(&file_path).unwrap(),
        "pub fn version() -> u32 { 100 }\n"
    );

    // 3. Возвращаем исходный base и проверяем успешное применение ровно одобренного патча + создание бэкапа
    fs::write(&file_path, "pub fn version() -> u32 { 1 }\n").unwrap();
    let backup_created = apply_single_file_patch(&guard, &proposal, &backup_dir)
        .unwrap()
        .expect("backup file must be created");
    assert!(backup_created.exists());
    assert_eq!(
        fs::read_to_string(&backup_created).unwrap(),
        "pub fn version() -> u32 { 1 }\n"
    );
    assert_eq!(
        fs::read_to_string(&file_path).unwrap(),
        "pub fn version() -> u32 { 2 }\n"
    );

    // 4. Проверка защиты от duplicate approval (одноразовый nonce в ApprovalManager)
    let mgr = ApprovalManager::new(Duration::from_secs(60), Duration::from_secs(30));
    let user_id: UserId = serde_json::from_value(json!(Uuid::now_v7().to_string())).unwrap();
    let op_id: OperationId = serde_json::from_value(json!(Uuid::now_v7().to_string())).unwrap();
    let nonce = Uuid::now_v7();
    let now_ts = jiff::Timestamp::now();
    let expires_at = now_ts.checked_add(jiff::Span::new().seconds(60)).unwrap();

    let payload = ApprovalPayload::new(
        user_id,
        op_id,
        "fs.apply_patch".to_string(),
        "1.0.0".to_string(),
        Capability::FsModify,
        SideEffectClass::LocalStateMutation,
        ApprovalRequirement::AlwaysHighImpact,
        false,
        patch_skill.resolve_targets(&skill_args).unwrap(),
        &skill_args,
        Some(proposal.base_sha256.clone()),
        patch_skill.content_attachment_hashes(&skill_args),
        ApprovalPreview::default(),
        None,
        expires_at,
        nonce,
    );

    let _rx = mgr.register_pending(payload);
    let decision = ApprovalDecision {
        operation: op_id,
        user: user_id,
        vote: ApprovalVote::Approve,
        decided_at: now_ts,
        nonce,
    };
    assert!(mgr.decide(decision.clone()).is_ok());
    assert!(
        mgr.decide(decision).is_err(),
        "duplicate approval with the same operation/nonce must be rejected"
    );
}

#[test]
fn test_partial_multi_file_apply_rolls_back_and_quarantine_delete() {
    let tmp = TempDir::new().unwrap();
    let root_dir = tmp.path().join("ws");
    let backup_dir = tmp.path().join("backups");
    let quarantine_dir = tmp.path().join("quarantine");
    fs::create_dir_all(&root_dir).unwrap();

    let f1 = root_dir.join("a.rs");
    let f2 = root_dir.join("b_new.rs");
    let f3 = root_dir.join("c.rs");
    fs::write(&f1, "const A: i32 = 1;\n").unwrap();
    fs::write(&f3, "const C: i32 = 3;\n").unwrap();

    let guard = WorkspacePathGuard::new(vec![AllowedRootSpec {
        root_id: "ws".to_string(),
        path: root_dir.clone(),
        allowed_ops: full_ops_set(),
        sensitive_read: false,
        max_file_bytes: 1024 * 1024,
    }])
    .unwrap();

    let multi_plan = prepare_multi_file_patch(
        &guard,
        &[
            (
                "ws".to_string(),
                "a.rs".to_string(),
                "const A: i32 = 10;\n".to_string(),
                BackupPolicy::RequiredBeforeModify,
            ),
            (
                "ws".to_string(),
                "b_new.rs".to_string(),
                "const B: i32 = 20;\n".to_string(),
                BackupPolicy::RequiredBeforeModify,
            ),
            (
                "ws".to_string(),
                "c.rs".to_string(),
                "const C: i32 = 30;\n".to_string(),
                BackupPolicy::RequiredBeforeModify,
            ),
        ],
    )
    .unwrap();

    // Модифицируем 3-й файл `c.rs` на диске, чтобы применение прервалось на 3-м шаге
    fs::write(&f3, "const C: i32 = 999;\n").unwrap();

    let res = apply_multi_file_patch(&guard, &multi_plan, &backup_dir);
    match res {
        Err(WorkspaceSkillError::MultiFilePatchFailed {
            rollback_complete,
            applied_before_failure,
            ..
        }) => {
            assert!(rollback_complete, "rollback from backup journal must succeed");
            assert_eq!(applied_before_failure.len(), 2);
        }
        other => panic!("expected MultiFilePatchFailed, got: {other:?}"),
    }

    // Проверяем, что a.rs откатился к исходному значению, а созданный b_new.rs удалён при откате
    assert_eq!(fs::read_to_string(&f1).unwrap(), "const A: i32 = 1;\n");
    assert!(!f2.exists(), "newly created file b_new.rs must be removed on rollback");
    assert_eq!(fs::read_to_string(&f3).unwrap(), "const C: i32 = 999;\n");

    // Проверяем карантинное удаление `a.rs`
    let prop_a = prepare_single_file_patch(
        &guard,
        "ws",
        "a.rs",
        "",
        BackupPolicy::RequiredBeforeModify,
    )
    .unwrap();
    let q_cfg = QuarantinePolicyConfig {
        quarantine_dir: quarantine_dir.clone(),
        retention_days: 14,
        allow_permanent_purge_after_retention: false,
    };
    let manifest = quarantine_delete_file(
        &guard,
        "ws",
        "a.rs",
        Some(&prop_a.base_sha256),
        &q_cfg,
    )
    .unwrap();
    assert!(!f1.exists(), "deleted file must be removed from workspace");
    assert!(PathBuf::from(&manifest.quarantined_file_path).exists());
    assert!(manifest
        .permanent_delete_policy
        .contains("14 days"));
}

#[tokio::test]
async fn test_sandbox_escape_attempts_and_real_windows_job_object_enforcement() {
    let tmp = TempDir::new().unwrap();
    let work_dir = tmp.path().join("work");
    let sandbox_tmp = tmp.path().join("sandbox_tmp");
    fs::create_dir_all(&work_dir).unwrap();

    // 1. Запрет инъекции флагов и метасимволов оболочки в test_filter
    assert!(validate_test_filter_arg("--nocapture").is_err());
    assert!(validate_test_filter_arg("/C").is_err());
    assert!(validate_test_filter_arg("test_name; calc.exe").is_err());
    assert!(validate_test_filter_arg("test_name && whoami").is_err());
    assert_eq!(
        validate_test_filter_arg("voice::aec::tests::test_drift").unwrap(),
        "voice::aec::tests::test_drift"
    );

    // 2. Очистка секретов и изоляция HOME/TEMP в окружении
    std::env::set_var("JARVIS_LLM_API_KEY", "secret-llm-token-value");
    let profile = TestProfileSpec {
        profile_id: "cmd_echo".to_string(),
        description: "Тестовый профиль".to_string(),
        root_id: "ws".to_string(),
        relative_workdir: ".".to_string(),
        executable: PathBuf::from("cmd.exe"),
        fixed_args: vec!["/C".to_string(), "echo".to_string(), "ok".to_string()],
        allow_test_name_filter: true,
        env_allowlist: vec![
            "PATH".to_string(),
            "SystemRoot".to_string(),
            "JARVIS_LLM_API_KEY".to_string(),
            "USERPROFILE".to_string(),
        ],
        static_env: BTreeMap::new(),
    };
    let env_map = build_sanitized_environment(&profile, &sandbox_tmp);
    assert!(!env_map.contains_key("JARVIS_LLM_API_KEY"));
    assert_eq!(env_map.get("CARGO_NET_OFFLINE").map(String::as_str), Some("true"));
    assert!(env_map
        .get("USERPROFILE")
        .unwrap()
        .contains("sandbox_tmp"));

    // 3. Честная политика режимов: StrictWindowsJobAndRestrictedToken без OS FS/network jail отклоняется,
    // а не маскируется под песочницу
    let runner = WindowsJobSandboxRunner::new(false);
    let mut limits = SandboxLimitsConfig {
        mode: SandboxExecutionMode::StrictWindowsJobAndRestrictedToken,
        allow_unsandboxed_test_execution: false,
        max_wall_time_ms: 5_000,
        max_cpu_rate_percent: 50,
        max_process_memory_mb: 256,
        max_job_memory_mb: 512,
        max_active_processes: 4,
        max_stdout_bytes: 64,
        max_stderr_bytes: 64,
        sandbox_temp_dir: sandbox_tmp.clone(),
    };

    let strict_err = runner
        .execute_profile(
            &profile,
            work_dir.clone(),
            None,
            &limits,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(strict_err, WorkspaceSkillError::SandboxDenied { .. }));

    // 4. Режим ResourceBoundedUnsandboxedWithExplicitOwnerGrant блокируется без явного флага владельца
    limits.mode = SandboxExecutionMode::ResourceBoundedUnsandboxedWithExplicitOwnerGrant;
    limits.allow_unsandboxed_test_execution = false;
    assert!(matches!(
        runner
            .execute_profile(&profile, work_dir.clone(), None, &limits, CancellationToken::new())
            .await,
        Err(WorkspaceSkillError::SandboxDenied { .. })
    ));

    // 5. С явным разрешением владельца процесс реально исполняется в Windows Job Object,
    // при этом `is_sandboxed` честно равен `false`, `job_object_enforced == true`, а `stdout` усекается по лимиту
    #[cfg(windows)]
    {
        limits.allow_unsandboxed_test_execution = true;
        limits.max_stdout_bytes = 16;
        let long_out_profile = TestProfileSpec {
            fixed_args: vec![
                "/C".to_string(),
                "echo".to_string(),
                "0123456789abcdefghijklmnopqrstuvwxyz".to_string(),
            ],
            ..profile.clone()
        };
        let report = runner
            .execute_profile(
                &long_out_profile,
                work_dir.clone(),
                None,
                &limits,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(!report.is_sandboxed, "unsandboxed mode must never claim is_sandboxed=true");
        assert!(report.job_object_enforced, "Windows Job Object must be enforced");
        assert!(report.stdout_truncated, "stdout exceeding 16 bytes must be truncated");
        assert_eq!(report.stdout.len(), 16);
    }
}

#[tokio::test]
async fn test_coding_skills_catalog_and_telegram_notify_owner_contract() {
    let tmp = TempDir::new().unwrap();
    let root_dir = tmp.path().join("project");
    fs::create_dir_all(root_dir.join("src")).unwrap();
    fs::write(
        root_dir.join("src/lib.rs"),
        "pub struct Engine;\npub fn run_engine() -> bool { true }\n",
    )
    .unwrap();

    let ws_cfg = WorkspaceSkillsConfig {
        roots: vec![AllowedRootSpec {
            root_id: "proj".to_string(),
            path: root_dir.clone(),
            allowed_ops: full_ops_set(),
            sensitive_read: false,
            max_file_bytes: 1024 * 1024,
        }],
        backup_dir: tmp.path().join("backups"),
        quarantine: QuarantinePolicyConfig {
            quarantine_dir: tmp.path().join("quarantine"),
            retention_days: 7,
            allow_permanent_purge_after_retention: false,
        },
        tree_max_depth: 4,
        tree_max_entries: 100,
        search_max_matches: 50,
        sandbox: SandboxLimitsConfig::default(),
        test_profiles: Vec::new(),
    };

    let catalog = SkillCatalog::new();
    let guard = register_stage11_workspace_skills(
        &catalog,
        &ws_cfg,
        Arc::new(WindowsJobSandboxRunner::new(false)),
    )
    .unwrap();

    // Проверяем code.read_range, code.search, code.symbols, code.patch_propose
    let range_skill = CodeReadRangeSkill::new(guard.clone());
    let range_out = range_skill
        .execute(
            json!({ "root_id": "proj", "path": "src/lib.rs", "start_line": 1, "end_line": 2 }),
            dummy_skill_ctx(),
        )
        .await
        .unwrap();
    assert!(range_out.content.contains("run_engine"));

    let search_skill = CodeSearchSkill::new(guard.clone(), 20);
    let search_out = search_skill
        .execute(
            json!({ "root_id": "proj", "query": "run_engine" }),
            dummy_skill_ctx(),
        )
        .await
        .unwrap();
    assert!(search_out.content.contains("src/lib.rs"));

    let sym_skill = CodeSymbolsSkill::new(guard.clone());
    let sym_out = sym_skill
        .execute(
            json!({ "root_id": "proj", "path": "src/lib.rs" }),
            dummy_skill_ctx(),
        )
        .await
        .unwrap();
    assert!(sym_out.content.contains("pub struct Engine"));
    assert!(sym_out.content.contains("pub fn run_engine"));

    let propose_skill = CodePatchProposeSkill::new(guard);
    let prop_out = propose_skill
        .execute(
            json!({
                "files": [{
                    "root_id": "proj",
                    "path": "src/lib.rs",
                    "proposed_new_content": "pub struct Engine;\npub fn run_engine() -> bool { false }\n"
                }]
            }),
            dummy_skill_ctx(),
        )
        .await
        .unwrap();
    let prop_val: Value = prop_out.structured_output.unwrap();
    assert!(!prop_val["combined_base_hash"].as_str().unwrap().is_empty());
    assert!(!prop_val["combined_diff_hash"].as_str().unwrap().is_empty());

    // Проверяем контракт telegram.notify_owner (п. 6 `11.md`)
    let tg_skill = TelegramNotifyOwnerPlaceholderSkill::new();
    let tg_args = json!({
        "message": "Сборка завершена",
        "urgency": "info"
    });
    let tg_targets = tg_skill.resolve_targets(&tg_args).unwrap();
    let tg_preview = tg_skill.build_approval_preview(&tg_args, &tg_targets);
    let tg_hashes = tg_skill.content_attachment_hashes(&tg_args);
    assert_eq!(tg_preview.recipient.as_deref(), Some("owner_primary"));
    assert_eq!(tg_preview.diff_preview.as_deref(), Some("Сборка завершена"));
    assert!(tg_hashes.contains_key("message"));
}