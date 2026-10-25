// tests/stage2b_wiki_llm_sync_tests.rs
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use futures::stream;
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use jarvis::config::{LimitsConfig, StorageConfig};
use jarvis::core::entity_lock::EntityLockManager;
use jarvis::error::LlmError;
use jarvis::llm::protocol::{FinishReason, LlmEvent, LlmRequest};
use jarvis::llm::scheduler::{LlmScheduler, SlotProfile};
use jarvis::llm::{LlmBackend, LlmEventStream};
use jarvis::skills::types::VerificationState;
use jarvis::storage::db::StorageDb;
use jarvis::wiki::markdown_export::{parse_markdown_frontmatter, render_markdown_with_frontmatter};
use jarvis::wiki::markdown_import::import_single_markdown_file;
use jarvis::wiki::models::{
    FreshnessStatus, LlmIngestInput, MarkdownFileImportStatus, PrivacyClassification, SourceKind,
    SummarySpec,
};
use jarvis::wiki::repository::{
    get_page, get_page_revision, list_claims_for_page, list_markdown_imports_for_page,
    list_unresolved_conflicts,
};
use jarvis::wiki::summaries::create_or_update_summary_page;
use jarvis::wiki::{WikiConfig, WikiEngine};

/// Тестовый детерминированный `LlmBackend` (явная тестовая заглушка по §2 п. 8 Ядра),
/// отдающий заранее подготовленные ответы или ошибки для проверки стадий 4–6, ремонта JSON и отмены.
struct ScriptedLlmBackend {
    responses: Mutex<VecDeque<Result<String, LlmError>>>,
    captured_requests: Mutex<Vec<LlmRequest>>,
}

impl ScriptedLlmBackend {
    fn new(script: Vec<Result<String, LlmError>>) -> Self {
        Self {
            responses: Mutex::new(script.into()),
            captured_requests: Mutex::new(Vec::new()),
        }
    }

    fn captured_count(&self) -> usize {
        self.captured_requests.lock().unwrap().len()
    }
}

impl LlmBackend for ScriptedLlmBackend {
    fn stream(
        &self,
        req: LlmRequest,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>>
    {
        self.captured_requests.lock().unwrap().push(req);
        let next_resp = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(LlmError::Protocol("no scripted response left".to_string())));

        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(LlmError::Cancelled);
            }
            match next_resp {
                Ok(text) => {
                    let events = vec![
                        Ok(LlmEvent::ContentDelta(text)),
                        Ok(LlmEvent::Finished {
                            reason: FinishReason::Stop,
                            tool_calls: Vec::new(),
                        }),
                    ];
                    Ok(Box::pin(stream::iter(events)) as LlmEventStream)
                }
                Err(err) => Err(err),
            }
        })
    }
}

fn default_test_limits() -> LimitsConfig {
    LimitsConfig {
        admission_queue_capacity: 32,
        control_queue_capacity: 16,
        active_interactive_queue_capacity: 16,
        user_queue_capacity: 16,
        speculative_queue_capacity: 16,
        background_queue_capacity: 16,
        aging_promote_after_streak: 3,
        max_bg_restarts_without_progress: 3,
        max_tool_steps: 4,
        max_identical_failed_args: 2,
        max_tool_result_bytes: 16384,
        max_input_tokens: 4096,
        max_output_tokens: 1024,
        max_reasoning_tokens: 512,
        max_tool_result_tokens: 1024,
        total_budget_tokens: 8192,
        tokio_worker_threads: 2,
    }
}

async fn setup_test_wiki() -> (TempDir, WikiEngine) {
    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("wiki_2b.sqlite");
    let wiki_dir = tmp.path().join("wiki_md");

    let storage_cfg = StorageConfig {
        db_path,
        writer_queue_capacity: 64,
        reader_pool_size: 2,
        busy_timeout_ms: 3000,
        enable_wal: true,
        wal_autocheckpoint_pages: 1000,
        max_wal_size_bytes: 64 * 1024 * 1024,
    };
    let storage = StorageDb::open(storage_cfg).expect("open storage");

    let wiki_cfg = WikiConfig {
        wiki_dir,
        ..WikiConfig::default()
    };
    let engine = WikiEngine::new(storage, EntityLockManager::new(), wiki_cfg);
    (tmp, engine)
}

#[tokio::test]
async fn stage2b_llm_ingest_repair_once_exact_quote_and_n12_invariant() {
    let (_tmp, engine) = setup_test_wiki().await;
    let source_text = "В проекте Джарвис каноническое хранилище знаний — SQLite в режиме WAL.";

    // 1-й ответ на стадии 4 специально повреждён (невалидный JSON),
    // 2-й ответ (попытка ремонта) валиден и содержит точную цитату,
    // 3-й ответ — стадия 6 (staged patch).
    let stage4_broken = "{ \"claims\": [ broken_json }".to_string();
    let stage4_repaired = json!({
        "claims": [
            {
                "claim_text": "SQLite в режиме WAL используется как каноническое хранилище.",
                "subject": "Хранилище знаний",
                "scope": "architecture",
                "exact_quote": "каноническое хранилище знаний — SQLite в режиме WAL",
                "candidate_page_index": -1,
                "confidence": "assumption"
            }
        ]
    })
    .to_string();

    let stage6_patch = json!({
        "updated_title": "Архитектура хранилища",
        "updated_markdown_body": "# Архитектура хранилища\n\nКаноническое хранилище — SQLite (WAL).\n",
        "summary_note": "Добавлено утверждение о SQLite WAL"
    })
    .to_string();

    let backend = Arc::new(ScriptedLlmBackend::new(vec![
        Ok(stage4_broken),
        Ok(stage4_repaired),
        Ok(stage6_patch),
    ]));
    let scheduler = LlmScheduler::new(backend.clone(), &default_test_limits(), SlotProfile::ProfileA);

    let input = LlmIngestInput {
        idempotency_key: "llm-job-1".to_string(),
        source_kind: SourceKind::LocalDocument,
        origin_uri: "file:///docs/arch.md".to_string(),
        raw_content: source_text.to_string(),
        published_at: None,
        updated_at: None,
        parser_version: "v1".to_string(),
        privacy: PrivacyClassification::Standard,
        explicit_user_consent: false,
        target_page_id: None,
        target_page_slug: "storage-arch".to_string(),
        target_page_title: "Архитектура хранилища".to_string(),
        target_page_aliases: vec!["SQLite WAL".to_string()],
        expected_base_revision: None,
        is_owner_preference_or_decision: false,
    };

    let (outcome, metrics) = engine
        .run_llm_ingest(&scheduler, input.clone(), CancellationToken::new())
        .await
        .expect("llm ingest must succeed after 1 repair");

    assert_eq!(metrics.total_llm_calls, 3);
    assert_eq!(metrics.repaired_json_count, 1);
    assert_eq!(metrics.valid_json_first_try, 1);
    assert_eq!(metrics.exact_substring_quotes_passed, 1);
    assert!((metrics.valid_json_ratio() - (2.0 / 3.0)).abs() < 0.01);
    assert!((metrics.exact_quote_ratio() - 1.0).abs() < 1e-6);

    let page_id = outcome.committed_page_id.expect("committed page_id");
    let claims = engine
        .storage()
        .execute_read(move |conn| list_claims_for_page(conn, page_id))
        .await
        .expect("list claims");
    assert_eq!(claims.len(), 1);
    assert!(claims[0].produced_by_llm);
    // Инвариант N12: LLM не может назначить себе Supported
    assert_eq!(claims[0].verification_status, VerificationState::Assumption);

    // Повторный запуск с тем же idempotency_key берёт стадии 4–6 из чекпоинтов без новых вызовов LLM
    let calls_before = backend.captured_count();
    let (outcome_replay, _) = engine
        .run_llm_ingest(&scheduler, input, CancellationToken::new())
        .await
        .expect("idempotent replay");
    assert_eq!(backend.captured_count(), calls_before);
    assert_eq!(outcome_replay.committed_revision_id, outcome.committed_revision_id);
}

#[tokio::test]
async fn stage2b_contradiction_analysis_and_supersedes_history() {
    let (_tmp, engine) = setup_test_wiki().await;

    // 1. Первая ревизия: порт веб-панели 8765
    let src1 = "Веб-интерфейс Джарвис слушает локальный адрес 127.0.0.1:8765.";
    let s4_1 = json!({
        "claims": [{
            "claim_text": "Веб-интерфейс слушает 127.0.0.1:8765.",
            "subject": "Порт веб-интерфейса",
            "scope": "network",
            "exact_quote": "слушает локальный адрес 127.0.0.1:8765",
            "candidate_page_index": -1,
            "confidence": "unverified"
        }]
    })
    .to_string();
    let s6_1 = json!({
        "updated_title": "Сетевые порты",
        "updated_markdown_body": "# Сетевые порты\n\nПорт UI: 8765.\n",
        "summary_note": "Начальная версия"
    })
    .to_string();

    // 2. Вторая ревизия: противоречащее утверждение по тому же предмету («Порт веб-интерфейса») с supersedes_existing = true
    let src2 = "По новому решению проекта порт веб-интерфейса перенесён на 127.0.0.1:8766.";
    let s4_2 = json!({
        "claims": [{
            "claim_text": "Порт веб-интерфейса перенесён на 127.0.0.1:8766.",
            "subject": "Порт веб-интерфейса",
            "scope": "network",
            "exact_quote": "порт веб-интерфейса перенесён на 127.0.0.1:8766",
            "candidate_page_index": 0,
            "confidence": "assumption"
        }]
    })
    .to_string();
    let s5_2 = json!({
        "relation": "contradicts",
        "exact_quote": "порт веб-интерфейса перенесён на 127.0.0.1:8766",
        "supersedes_existing": true
    })
    .to_string();
    let s6_2 = json!({
        "updated_title": "Сетевые порты",
        "updated_markdown_body": "# Сетевые порты\n\nПорт UI обновлён: 8766.\n",
        "summary_note": "Замена порта"
    })
    .to_string();

    let backend = Arc::new(ScriptedLlmBackend::new(vec![
        Ok(s4_1),
        Ok(s6_1),
        Ok(s4_2),
        Ok(s5_2),
        Ok(s6_2),
    ]));
    let scheduler = LlmScheduler::new(backend.clone(), &default_test_limits(), SlotProfile::ProfileA);

    let (out1, _) = engine
        .run_llm_ingest(
            &scheduler,
            LlmIngestInput {
                idempotency_key: "ports-rev1".to_string(),
                source_kind: SourceKind::LocalDocument,
                origin_uri: "file:///docs/ports1.md".to_string(),
                raw_content: src1.to_string(),
                published_at: None,
                updated_at: None,
                parser_version: "v1".to_string(),
                privacy: PrivacyClassification::Standard,
                explicit_user_consent: false,
                target_page_id: None,
                target_page_slug: "net-ports".to_string(),
                target_page_title: "Сетевые порты".to_string(),
                target_page_aliases: Vec::new(),
                expected_base_revision: None,
                is_owner_preference_or_decision: false,
            },
            CancellationToken::new(),
        )
        .await
        .expect("rev1");

    let page_id = out1.committed_page_id.unwrap();

    let (out2, _) = engine
        .run_llm_ingest(
            &scheduler,
            LlmIngestInput {
                idempotency_key: "ports-rev2".to_string(),
                source_kind: SourceKind::LocalDocument,
                origin_uri: "file:///docs/ports2.md".to_string(),
                raw_content: src2.to_string(),
                published_at: None,
                updated_at: None,
                parser_version: "v1".to_string(),
                privacy: PrivacyClassification::Standard,
                explicit_user_consent: false,
                target_page_id: Some(page_id),
                target_page_slug: "net-ports".to_string(),
                target_page_title: "Сетевые порты".to_string(),
                target_page_aliases: Vec::new(),
                expected_base_revision: Some(1),
                is_owner_preference_or_decision: false,
            },
            CancellationToken::new(),
        )
        .await
        .expect("rev2");

    assert_eq!(out2.committed_revision_number, Some(2));

    let claims = engine
        .storage()
        .execute_read(move |conn| list_claims_for_page(conn, page_id))
        .await
        .expect("claims");
    assert_eq!(claims.len(), 2);
    assert_eq!(claims[0].freshness_status, FreshnessStatus::Superseded);
    assert_eq!(claims[1].freshness_status, FreshnessStatus::Current);
    assert_eq!(claims[1].supersedes_claim_id, Some(claims[0].claim_id));
}

#[tokio::test]
async fn stage2b_markdown_import_rename_delete_and_conflict_diff() {
    let (_tmp, engine) = setup_test_wiki().await;

    // Создаём страницу и экспортируем в data/wiki/
    let backend = Arc::new(ScriptedLlmBackend::new(vec![
        Ok(json!({ "claims": [] }).to_string()),
        Ok(json!({
            "updated_title": "План релиза",
            "updated_markdown_body": "# План релиза\n\nШаг 1: базовый.\n",
            "summary_note": "init"
        })
        .to_string()),
    ]));
    let scheduler = LlmScheduler::new(backend.clone(), &default_test_limits(), SlotProfile::ProfileA);

    let (out, _) = engine
        .run_llm_ingest(
            &scheduler,
            LlmIngestInput {
                idempotency_key: "md-sync-init".to_string(),
                source_kind: SourceKind::User,
                origin_uri: "user://owner/release-plan".to_string(),
                raw_content: "Шаг 1: базовый.".to_string(),
                published_at: None,
                updated_at: None,
                parser_version: "v1".to_string(),
                privacy: PrivacyClassification::Standard,
                explicit_user_consent: true,
                target_page_id: None,
                target_page_slug: "release-plan".to_string(),
                target_page_title: "План релиза".to_string(),
                target_page_aliases: Vec::new(),
                expected_base_revision: None,
                is_owner_preference_or_decision: true,
            },
            CancellationToken::new(),
        )
        .await
        .expect("init page");

    let page_id = out.committed_page_id.unwrap();

    // 1. Сканирование сразу после экспорта пропускает собственный файл
    let scan1 = engine
        .scan_and_import_markdown_dir(CancellationToken::new())
        .await
        .expect("scan1");
    assert_eq!(scan1.skipped_own_exports, 1);

    // 2. Переименование файла на диске НЕ меняет page_id
    let old_path = engine.wiki_dir().join("release-plan.md");
    let new_path = engine.wiki_dir().join("release-roadmap.md");
    std::fs::rename(&old_path, &new_path).expect("rename file on disk");

    let scan2 = engine
        .scan_and_import_markdown_dir(CancellationToken::new())
        .await
        .expect("scan2");
    assert_eq!(scan2.renamed_pages.len(), 1);
    assert_eq!(scan2.renamed_pages[0].0, page_id);

    let page_after_rename = engine
        .storage()
        .execute_read(move |conn| get_page(conn, page_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(page_after_rename.page_id, page_id);
    assert_eq!(page_after_rename.markdown_rel_path, "release-roadmap.md");

    // 3. Ручная правка поверх актуальной ревизии 1 создаёт кандидатную ревизию и принимает ревизию 2
    let raw_on_disk = std::fs::read_to_string(&new_path).expect("read renamed");
    let (fm, _) = parse_markdown_frontmatter(&raw_on_disk).expect("parse fm");
    let manual_body = "# План релиза\n\nШаг 1: базовый.\nШаг 2: добавлен вручную в Obsidian.\n";
    let edited_content = render_markdown_with_frontmatter(&fm, manual_body);
    std::fs::write(&new_path, edited_content).expect("write manual edit");

    let import_status =
        import_single_markdown_file(&engine, "release-roadmap.md", CancellationToken::new())
            .await
            .expect("import manual edit");
    match import_status {
        MarkdownFileImportStatus::ImportedManualEdit {
            committed_revision_number,
            ..
        } => assert_eq!(committed_revision_number, 2),
        other => panic!("expected ImportedManualEdit, got {other:?}"),
    }

    let imports = engine
        .storage()
        .execute_read(move |conn| list_markdown_imports_for_page(conn, page_id))
        .await
        .unwrap();
    assert_eq!(imports.len(), 1);
    assert!(imports[0].candidate_revision_id.is_some());

    // 4. Конкурентная ручная правка со старым номером ревизии в frontmatter (revision: 1 при текущей БД = 2)
    // записывает SyncConflict с unified diff и не затирает знания
    let stale_manual_content = render_markdown_with_frontmatter(
        &fm, // fm.revision == 1, а в БД уже 2
        "# План релиза\n\nКонфликтующая правка поверх старой ревизии 1.\n",
    );
    std::fs::write(&new_path, stale_manual_content).expect("write conflicting edit");

    let conflict_status =
        import_single_markdown_file(&engine, "release-roadmap.md", CancellationToken::new())
            .await
            .expect("import conflict");
    match conflict_status {
        MarkdownFileImportStatus::ConflictRecorded { unified_diff, .. } => {
            assert!(unified_diff.contains("Конфликтующая правка"));
        }
        other => panic!("expected ConflictRecorded, got {other:?}"),
    }

    let conflicts = engine
        .storage()
        .execute_read(move |conn| list_unresolved_conflicts(conn, page_id))
        .await
        .unwrap();
    assert_eq!(conflicts.len(), 1);

    // 5. Удаление .md-проекции с диска НЕ уничтожает страницу и ревизии в SQLite
    std::fs::remove_file(&new_path).expect("delete projection");
    let scan3 = engine
        .scan_and_import_markdown_dir(CancellationToken::new())
        .await
        .expect("scan after delete");
    assert_eq!(scan3.missing_projection_pages, vec![page_id]);

    let page_still_alive = engine
        .storage()
        .execute_read(move |conn| get_page(conn, page_id))
        .await
        .unwrap()
        .expect("page must remain in SQLite");
    assert!(!page_still_alive.is_deleted);
    assert_eq!(page_still_alive.current_revision_number, 2);
}

#[tokio::test]
async fn stage2b_summaries_stale_marking_and_background_rebuild() {
    let (_tmp, engine) = setup_test_wiki().await;

    let backend = Arc::new(ScriptedLlmBackend::new(vec![
        Ok(json!({ "claims": [] }).to_string()),
        Ok(json!({
            "updated_title": "Модуль Голоса",
            "updated_markdown_body": "# Модуль Голоса\n\nИспользуется Piper TTS v1.\n",
            "summary_note": "v1"
        })
        .to_string()),
        Ok(json!({ "claims": [] }).to_string()),
        Ok(json!({
            "updated_title": "Модуль Голоса",
            "updated_markdown_body": "# Модуль Голоса\n\nИспользуется Piper TTS v2 с защитой от эха.\n",
            "summary_note": "v2"
        })
        .to_string()),
        Ok(json!({
            "updated_title": "Сводка проекта",
            "updated_markdown_body": "# Сводка проекта\n\nГолос обновлён до v2 с защитой от эха.\n",
            "summary_note": "rebuilt summary"
        })
        .to_string()),
    ]));
    let scheduler = LlmScheduler::new(backend.clone(), &default_test_limits(), SlotProfile::ProfileA);

    // 1. Создаём исходную страницу (ревизия 1)
    let (src_out1, _) = engine
        .run_llm_ingest(
            &scheduler,
            LlmIngestInput {
                idempotency_key: "voice-src-1".to_string(),
                source_kind: SourceKind::LocalDocument,
                origin_uri: "file:///docs/voice.md".to_string(),
                raw_content: "Используется Piper TTS v1.".to_string(),
                published_at: None,
                updated_at: None,
                parser_version: "v1".to_string(),
                privacy: PrivacyClassification::Standard,
                explicit_user_consent: false,
                target_page_id: None,
                target_page_slug: "voice-module".to_string(),
                target_page_title: "Модуль Голоса".to_string(),
                target_page_aliases: Vec::new(),
                expected_base_revision: None,
                is_owner_preference_or_decision: false,
            },
            CancellationToken::new(),
        )
        .await
        .expect("voice rev1");
    let source_page_id = src_out1.committed_page_id.unwrap();

    // 2. Создаём материализованную страницу-сводку проекта
    let sum_out = create_or_update_summary_page(
        &engine,
        SummarySpec {
            summary_page_id: None,
            summary_slug: "project-overview".to_string(),
            summary_title: "Сводка проекта".to_string(),
            source_page_ids: vec![source_page_id],
            custom_markdown_body: None,
        },
        None,
        CancellationToken::new(),
    )
    .await
    .expect("create summary");
    let summary_page_id = sum_out.committed_page_id.unwrap();

    let view_fresh = engine
        .read_summary_page(summary_page_id)
        .await
        .expect("read fresh summary");
    assert!(!view_fresh.is_stale);
    assert!(!view_fresh.marked_markdown_body.contains("УСТАРЕВШАЯ СВОДКА"));

    // 3. Обновляем исходную страницу до ревизии 2 — в той же транзакции сводка помечается stale
    let (src_out2, _) = engine
        .run_llm_ingest(
            &scheduler,
            LlmIngestInput {
                idempotency_key: "voice-src-2".to_string(),
                source_kind: SourceKind::LocalDocument,
                origin_uri: "file:///docs/voice.md".to_string(),
                raw_content: "Используется Piper TTS v2 с защитой от эха.".to_string(),
                published_at: None,
                updated_at: None,
                parser_version: "v1".to_string(),
                privacy: PrivacyClassification::Standard,
                explicit_user_consent: false,
                target_page_id: Some(source_page_id),
                target_page_slug: "voice-module".to_string(),
                target_page_title: "Модуль Голоса".to_string(),
                target_page_aliases: Vec::new(),
                expected_base_revision: Some(1),
                is_owner_preference_or_decision: false,
            },
            CancellationToken::new(),
        )
        .await
        .expect("voice rev2");
    assert_eq!(src_out2.invalidated_summary_pages, vec![summary_page_id]);

    // 4. Читаем устаревшую сводку: она НЕ выдаётся как гарантированно актуальная и несёт явную маркировку
    let view_stale = engine
        .read_summary_page(summary_page_id)
        .await
        .expect("read stale summary");
    assert!(view_stale.is_stale);
    assert_eq!(view_stale.stale_source_pages, vec![source_page_id]);
    assert!(view_stale.marked_markdown_body.contains("УСТАРЕВШАЯ СВОДКА"));

    // 5. Пересобираем устаревшие сводки фоном через планировщик LLM
    let rebuild_report = engine
        .rebuild_stale_summaries(Some(&scheduler), CancellationToken::new())
        .await
        .expect("rebuild stale summaries");
    assert_eq!(rebuild_report.rebuilt_summary_pages, vec![(summary_page_id, 2)]);

    let view_rebuilt = engine
        .read_summary_page(summary_page_id)
        .await
        .expect("read rebuilt summary");
    assert!(!view_rebuilt.is_stale);
    assert!(view_rebuilt.revision.markdown_body.contains("защитой от эха"));

    let _ = get_page_revision;
}