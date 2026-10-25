// tests/stage3_retrieval_and_budget_tests.rs
use std::path::PathBuf;

use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use jarvis::config::{AppConfig, StorageConfig};
use jarvis::core::entity_lock::EntityLockManager;
use jarvis::core::request::Channel;
use jarvis::error::StorageError;
use jarvis::llm::client::LlamaHttpClient;
use jarvis::llm::prompt_builder::{
    EvidenceBlock, HistoryEntry, PromptBuildInput, PromptBuilder,
};
use jarvis::llm::token_budget::{
    OperationBudgetConfig, TokenBudgetManager, TokenEstimateSource,
};
use jarvis::skills::types::VerificationState;
use jarvis::storage::db::StorageDb;
use jarvis::wiki::models::{
    DeterministicClaimSpec, DeterministicIngestInput, EvidenceRole, PageId,
    PrivacyClassification, RelationEndpointKind, RelationType, SourceKind,
};
use jarvis::wiki::retriever::{IndexLagStatus, RetrievalConfig, SelectionReason};
use jarvis::wiki::semantic::{
    search_exact_vectors_in_sqlite, upsert_section_vectors_tx, SemanticDocumentInput,
    SemanticIndexVersion,
};
use jarvis::wiki::stemmer::NORMALIZER_VERSION;
use jarvis::wiki::{WikiConfig, WikiEngine};

fn setup_test_wiki() -> (TempDir, WikiEngine) {
    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("stage3_test.sqlite");
    let wiki_dir = tmp.path().join("wiki_md");

    let storage_cfg = StorageConfig {
        db_path,
        enable_wal: true,
        busy_timeout_ms: 5000,
        wal_autocheckpoint_pages: 1000,
        max_wal_size_bytes: 64 * 1024 * 1024,
        reader_pool_size: 4,
        writer_queue_capacity: 64,
    };

    let storage = StorageDb::open(storage_cfg).expect("open storage");
    assert!(
        storage.migration_report().fts5_enabled,
        "FTS5 must be enabled in bundled SQLite"
    );
    assert!(
        storage.migration_report().current_version >= 3,
        "migration 0003_wiki_fts5 must be applied"
    );

    let locks = EntityLockManager::new();
    let wiki_cfg = WikiConfig {
        wiki_dir: PathBuf::from(wiki_dir),
        ..WikiConfig::default()
    };
    let engine = WikiEngine::new(storage, locks, wiki_cfg);
    (tmp, engine)
}

#[allow(clippy::too_many_arguments)]
async fn ingest_page(
    engine: &WikiEngine,
    key: &str,
    slug: &str,
    title: &str,
    aliases: Vec<&str>,
    raw_content: &str,
    markdown_body: &str,
    claims: Vec<DeterministicClaimSpec>,
    relations: Vec<(
        RelationType,
        RelationEndpointKind,
        uuid::Uuid,
        RelationEndpointKind,
        uuid::Uuid,
    )>,
) -> PageId {
    let input = DeterministicIngestInput {
        idempotency_key: key.to_string(),
        source_kind: SourceKind::User,
        origin_uri: format!("user://stage3/{key}"),
        raw_content: raw_content.to_string(),
        published_at: None,
        updated_at: None,
        parser_version: "v1".to_string(),
        privacy: PrivacyClassification::Standard,
        explicit_user_consent: true,
        target_page_id: None,
        target_page_slug: slug.to_string(),
        target_page_title: title.to_string(),
        target_page_aliases: aliases.into_iter().map(str::to_string).collect(),
        is_summary_page: false,
        expected_base_revision: None,
        new_markdown_body: markdown_body.to_string(),
        claims,
        relations,
    };

    let out = engine
        .run_deterministic_ingest(input, CancellationToken::new())
        .await
        .expect("deterministic ingest must succeed");
    out.committed_page_id.expect("committed_page_id")
}

#[tokio::test]
async fn stage3_corpus_covers_9_categories_recall_at_k_and_superseded_filtering() {
    let (_tmp, engine) = setup_test_wiki();

    // 1. Страница про LLM-сервер, пути Windows и версии
    let llm_raw = "Запуск llama-server.exe выполняется на порту 8080 с моделью C:\\Users\\user\\.cache\\Qwen3.5-9B-Q4_K_M.gguf (сборка b11553-62a6f74ba, rusqlite 0.32.1) и параметром -fa on.";
    let llm_md = format!(
        "# Конфигурация LLM-сервера\n{llm_raw}\n\n## Политика слотов и памяти\nСервер слушает только локальный адрес 127.0.0.1:8080, перезапуск из Jarvis запрещён."
    );
    let page_llm = ingest_page(
        &engine,
        "corpus-llm",
        "llm-server-setup",
        "Настройка локального сервера LLM",
        vec!["llama-server", "лм-сервер", "qwen-server"],
        llm_raw,
        &llm_md,
        vec![DeterministicClaimSpec {
            text: llm_raw.to_string(),
            subject: "llama-server.exe".to_string(),
            scope: "jarvis".to_string(),
            fragment_quote: llm_raw.to_string(),
            evidence_role: EvidenceRole::Supports,
            verification_status: VerificationState::Supported,
            verification_rationale: Some("Паспорт совместимости".to_string()),
            is_owner_preference_or_decision: true,
            valid_from: None,
            valid_to: None,
            supersedes_claim_id: None,
            produced_by_llm: false,
        }],
        vec![],
    )
    .await;

    // 2. Страница про голосовой конвейер, колонки, KWS и запрет второго ORT (отрицание)
    let voice_raw = "Аудиовывод работает через колонки (не наушники), поэтому эхо TTS попадает в микрофон. Второй экземпляр крейта ort в основном процессе строго запрещён: openWakeWord работает на tract-onnx, а распознавание речи через sherpa-onnx.";
    let voice_md = format!(
        "# Голосовой конвейер и KWS\n{voice_raw}\n\n## Синтез речи\nИспользуется локальный синтезатор Piper на процессоре без Python и PyTorch."
    );
    let page_voice = ingest_page(
        &engine,
        "corpus-voice",
        "voice-pipeline-kws",
        "Голосовой тракт и ключевое слово Джарвис",
        vec!["KWS", "ОВВ", "oww", "колонки"],
        voice_raw,
        &voice_md,
        vec![DeterministicClaimSpec {
            text: voice_raw.to_string(),
            subject: "ONNX Runtime и эхо колонок".to_string(),
            scope: "jarvis-voice".to_string(),
            fragment_quote: voice_raw.to_string(),
            evidence_role: EvidenceRole::Supports,
            verification_status: VerificationState::Supported,
            verification_rationale: Some("Ядро §4 и §5".to_string()),
            is_owner_preference_or_decision: true,
            valid_from: None,
            valid_to: None,
            supersedes_claim_id: None,
            produced_by_llm: false,
        }],
        vec![],
    )
    .await;

    // 3. Одинаковые имена («Планировщик» / `scheduler`) в двух разных проектах: Jarvis vs LegacyBot
    let sched_jarvis_raw = "В проекте Jarvis планировщик LlmScheduler владеет единственным GPU permit и вытесняет фоновые задачи ради интерактивного пользователя.";
    let page_sched_jarvis = ingest_page(
        &engine,
        "corpus-sched-jarvis",
        "jarvis-scheduler",
        "Планировщик в проекте Jarvis",
        vec!["LlmScheduler", "планировщик-джарвис"],
        sched_jarvis_raw,
        &format!("# Архитектура планировщика Jarvis\n{sched_jarvis_raw}"),
        vec![DeterministicClaimSpec {
            text: sched_jarvis_raw.to_string(),
            subject: "Планировщик".to_string(),
            scope: "project:jarvis".to_string(),
            fragment_quote: sched_jarvis_raw.to_string(),
            evidence_role: EvidenceRole::Supports,
            verification_status: VerificationState::Supported,
            verification_rationale: Some("Архитектура Jarvis".to_string()),
            is_owner_preference_or_decision: true,
            valid_from: None,
            valid_to: None,
            supersedes_claim_id: None,
            produced_by_llm: false,
        }],
        vec![(
            RelationType::DependsOn,
            RelationEndpointKind::Page,
            page_llm.0,
            RelationEndpointKind::Page,
            page_voice.0,
        )],
    )
    .await;

    let sched_legacy_raw = "В архивном проекте LegacyBot планировщик запускал задачи по расписанию cron каждые 15 минут через внешний скрипт.";
    let page_sched_legacy = ingest_page(
        &engine,
        "corpus-sched-legacy",
        "legacybot-scheduler",
        "Планировщик в проекте LegacyBot",
        vec!["cron-legacy"],
        sched_legacy_raw,
        &format!("# Архитектура планировщика LegacyBot\n{sched_legacy_raw}"),
        vec![DeterministicClaimSpec {
            text: sched_legacy_raw.to_string(),
            subject: "Планировщик".to_string(),
            scope: "project:legacybot".to_string(),
            fragment_quote: sched_legacy_raw.to_string(),
            evidence_role: EvidenceRole::Supports,
            verification_status: VerificationState::Supported,
            verification_rationale: Some("Архив LegacyBot".to_string()),
            is_owner_preference_or_decision: true,
            valid_from: None,
            valid_to: None,
            supersedes_claim_id: None,
            produced_by_llm: false,
        }],
        vec![],
    )
    .await;

    // 4. Страница с заменённым решением (Superseded): старая страница -> заменяется новым утверждением
    let old_tts_raw = "Старое черновое решение: использовать облачный синтез речи через внешний ключ.";
    let page_superseded_only = ingest_page(
        &engine,
        "corpus-tts-old",
        "old-cloud-tts-decision",
        "Черновик облачного TTS",
        vec!["cloud-tts"],
        old_tts_raw,
        &format!("# Старый выбор TTS\n{old_tts_raw}"),
        vec![DeterministicClaimSpec {
            text: old_tts_raw.to_string(),
            subject: "Выбор движка TTS".to_string(),
            scope: "jarvis".to_string(),
            fragment_quote: old_tts_raw.to_string(),
            evidence_role: EvidenceRole::Supports,
            verification_status: VerificationState::Assumption,
            verification_rationale: None,
            is_owner_preference_or_decision: false,
            valid_from: None,
            valid_to: None,
            supersedes_claim_id: None,
            produced_by_llm: false,
        }],
        vec![],
    )
    .await;

    // Получаем ID старого утверждения и помечаем его заменённым новым решением
    let old_claims = engine
        .storage()
        .execute_read(move |conn| jarvis::wiki::repository::list_claims_for_page(conn, page_superseded_only))
        .await
        .expect("list claims");
    let old_claim_id = old_claims[0].claim_id;

    let new_tts_raw = "Принятое решение владельца: для синтеза речи TTS используется локальный Piper с русским голосом без облака.";
    let page_current_tts = ingest_page(
        &engine,
        "corpus-tts-new",
        "accepted-piper-tts",
        "Принятое решение по локальному TTS Piper",
        vec!["piper-tts", "русский-голос"],
        new_tts_raw,
        &format!("# Актуальный движок TTS\n{new_tts_raw}"),
        vec![DeterministicClaimSpec {
            text: new_tts_raw.to_string(),
            subject: "Выбор движка TTS".to_string(),
            scope: "jarvis".to_string(),
            fragment_quote: new_tts_raw.to_string(),
            evidence_role: EvidenceRole::Supports,
            verification_status: VerificationState::Supported,
            verification_rationale: Some("Утверждено владельцем в Ядре §4".to_string()),
            is_owner_preference_or_decision: true,
            valid_from: None,
            valid_to: None,
            supersedes_claim_id: Some(old_claim_id),
            produced_by_llm: false,
        }],
        vec![],
    )
    .await;

    let retriever = engine.retriever(RetrievalConfig::default(), None);

    // Восьмиэлементный набор вопросов с известными целевыми страницами + 9-й вопрос без ответа в Wiki:
    let positive_queries: Vec<(&str, &str, PageId)> = vec![
        // (1) Точный вопрос
        (
            "exact",
            "На каком порту запускается llama-server.exe и какой локальный адрес он слушает?",
            page_llm,
        ),
        // (2) Перефразировка
        (
            "paraphrase",
            "Почему звук синтезатора попадает обратно в микрофон при работе голосового тракта?",
            page_voice,
        ),
        // (3) Русские словоформы (склонения + ё/е)
        (
            "wordforms",
            "принятыми решениями о локальном синтезаторе голоса и развёртываниях",
            page_current_tts,
        ),
        // (4) Сокращения и алиасы
        (
            "abbreviations",
            "Как устроен KWS и ОВВ в голосовом тракте?",
            page_voice,
        ),
        // (5) Версии и пути Windows
        (
            "versions_and_paths",
            r#"Где используется C:\Users\user\.cache\Qwen3.5-9B-Q4_K_M.gguf и сборка b11553-62a6f74ba с версией 0.32.1?"#,
            page_llm,
        ),
        // (6) Отрицания
        (
            "negations",
            "Что строго запрещено линковать вторым экземпляром в основном процессе (ort) и почему перезапуск запрещён?",
            page_voice,
        ),
        // (7) Одинаковые имена в разных проектах (уточнение проекта Jarvis vs LegacyBot)
        (
            "same_name_different_projects",
            "Как работает планировщик LlmScheduler в проекте Jarvis с вытеснением фоновых задач?",
            page_sched_jarvis,
        ),
        // (8) Заменённые решения (должно возвращаться актуальное решение Piper, а НЕ старый черновик облачного TTS)
        (
            "superseded_decisions",
            "Какой движок выбран для синтеза речи TTS?",
            page_current_tts,
        ),
    ];

    let mut hits_at_3 = 0usize;
    for (category, q, expected_page) in &positive_queries {
        let res = retriever
            .retrieve(q, Some(2048))
            .await
            .expect("retrieve must succeed");

        let top3_pages: Vec<PageId> = res.items.iter().take(3).map(|i| i.page_id).collect();
        assert!(
            top3_pages.contains(expected_page),
            "Category '{category}' failed Recall@3 for query '{q}'. Expected page {expected_page}, got top3: {top3_pages:?}"
        );
        hits_at_3 += 1;

        // Для вопроса про актуальный выбор TTS проверяем, что чисто заменённая страница `page_superseded_only`
        // отфильтрована и не маскируется под актуальную!
        if *category == "superseded_decisions" {
            assert!(
                !res.items.iter().any(|i| i.page_id == page_superseded_only),
                "Superseded page must be excluded when user asks for current decision"
            );
        }

        // Для вопроса про планировщик в проекте Jarvis проверяем, что страница Jarvis стоит выше LegacyBot
        if *category == "same_name_different_projects" {
            let jarvis_pos = res
                .items
                .iter()
                .position(|i| i.page_id == page_sched_jarvis)
                .unwrap();
            let legacy_pos = res
                .items
                .iter()
                .position(|i| i.page_id == page_sched_legacy)
                .unwrap_or(usize::MAX);
            assert!(
                jarvis_pos < legacy_pos,
                "Jarvis scheduler must rank above LegacyBot scheduler when project Jarvis is specified"
            );
        }
    }

    let recall_at_3 = hits_at_3 as f64 / positive_queries.len() as f64;
    assert!(
        (recall_at_3 - 1.0).abs() < f64::EPSILON,
        "Recall@3 on test corpus must be 1.0"
    );

    // (9) Вопрос без ответа в Wiki — не должен подтягивать мусорные нерелевантные включения
    let unanswerable = retriever
        .retrieve(
            "Какая температура кипения жидкого азота на спутнике Юпитера Европе?",
            Some(2048),
        )
        .await
        .expect("unanswerable query must succeed");
    assert!(
        unanswerable.items.is_empty(),
        "Unanswerable query outside Wiki domain must return 0 extraneous ContextItems, got: {:?}",
        unanswerable.items
    );
}

#[tokio::test]
async fn stage3_graph_expansion_one_hop_default_and_second_hop_only_on_gap() {
    let (_tmp, engine) = setup_test_wiki();

    let page_c = ingest_page(
        &engine,
        "graph-c",
        "nvidia-driver-prereq",
        "Драйвер NVIDIA и NVML",
        vec!["nvml"],
        "Для контроля VRAM на GTX 1080 Ti требуется библиотека nvml-wrapper.",
        "# Базовый драйвер\nДля контроля VRAM на GTX 1080 Ti требуется библиотека nvml-wrapper.",
        vec![DeterministicClaimSpec {
            text: "Для контроля VRAM на GTX 1080 Ti требуется библиотека nvml-wrapper.".to_string(),
            subject: "nvml-wrapper".to_string(),
            scope: "jarvis".to_string(),
            fragment_quote: "Для контроля VRAM на GTX 1080 Ti требуется библиотека nvml-wrapper.".to_string(),
            evidence_role: EvidenceRole::Supports,
            verification_status: VerificationState::Supported,
            verification_rationale: Some("test".to_string()),
            is_owner_preference_or_decision: true,
            valid_from: None,
            valid_to: None,
            supersedes_claim_id: None,
            produced_by_llm: false,
        }],
        vec![],
    )
    .await;

    let page_b = ingest_page(
        &engine,
        "graph-b",
        "resource-governor",
        "Контроллер ресурсов ResourceGovernor",
        vec!["governor"],
        "Модуль ResourceGovernor опрашивает свободную память системы и видеокарты.",
        "# Контроллер ресурсов\nМодуль ResourceGovernor опрашивает свободную память системы и видеокарты.",
        vec![DeterministicClaimSpec {
            text: "Модуль ResourceGovernor опрашивает свободную память системы и видеокарты.".to_string(),
            subject: "ResourceGovernor".to_string(),
            scope: "jarvis".to_string(),
            fragment_quote: "Модуль ResourceGovernor опрашивает свободную память системы и видеокарты.".to_string(),
            evidence_role: EvidenceRole::Supports,
            verification_status: VerificationState::Supported,
            verification_rationale: Some("test".to_string()),
            is_owner_preference_or_decision: true,
            valid_from: None,
            valid_to: None,
            supersedes_claim_id: None,
            produced_by_llm: false,
        }],
        vec![],
    )
    .await;

    let page_a = ingest_page(
        &engine,
        "graph-a",
        "admission-control",
        "Допуск тяжёлых задач AdmissionControl",
        vec!["admission"],
        "Перед запуском фоновой индексации AdmissionControl проверяет лимит свободных 2 ГБ ОЗУ.",
        "# Допуск задач\nПеред запуском фоновой индексации AdmissionControl проверяет лимит свободных 2 ГБ ОЗУ.",
        vec![DeterministicClaimSpec {
            text: "Перед запуском фоновой индексации AdmissionControl проверяет лимит свободных 2 ГБ ОЗУ.".to_string(),
            subject: "AdmissionControl".to_string(),
            scope: "jarvis".to_string(),
            fragment_quote: "Перед запуском фоновой индексации AdmissionControl проверяет лимит свободных 2 ГБ ОЗУ.".to_string(),
            evidence_role: EvidenceRole::Supports,
            verification_status: VerificationState::Supported,
            verification_rationale: Some("test".to_string()),
            is_owner_preference_or_decision: true,
            valid_from: None,
            valid_to: None,
            supersedes_claim_id: None,
            produced_by_llm: false,
        }],
        vec![(
            RelationType::DependsOn,
            RelationEndpointKind::Page,
            page_b.0,
            RelationEndpointKind::Page,
            page_c.0,
        )],
    )
    .await;

    // Записываем цепочку A -DependsOn-> B и B -DependsOn-> C
    engine
        .storage()
        .execute_write(move |tx| {
            jarvis::wiki::repository::insert_relation_tx(
                tx,
                RelationType::DependsOn,
                RelationEndpointKind::Page,
                page_a.0,
                RelationEndpointKind::Page,
                page_b.0,
            )?;
            jarvis::wiki::repository::insert_relation_tx(
                tx,
                RelationType::DependsOn,
                RelationEndpointKind::Page,
                page_b.0,
                RelationEndpointKind::Page,
                page_c.0,
            )?;
            Ok(())
        })
        .await
        .expect("insert graph chain");

    // 1. С выключенным 2-м переходом (`allow_second_hop_on_gap = false`) находим A (seed) и B (1-й переход), но не C
    let mut cfg_1hop = RetrievalConfig::default();
    cfg_1hop.allow_second_hop_on_gap = false;
    let ret_1hop = engine.retriever(cfg_1hop, None);
    let res_1hop = ret_1hop
        .retrieve("Как AdmissionControl проверяет допуск задач?", Some(2048))
        .await
        .unwrap();

    assert!(res_1hop.items.iter().any(|i| i.page_id == page_a));
    assert!(res_1hop.items.iter().any(|i| {
        i.page_id == page_b
            && matches!(i.reason_selected, SelectionReason::GraphExpansionHop1 { .. })
    }));
    assert!(!res_1hop.items.iter().any(|i| i.page_id == page_c));

    // 2. С включённым 2-м переходом для пробела зависимости (`allow_second_hop_on_gap = true`) подтягивается и C
    let ret_2hop = engine.retriever(RetrievalConfig::default(), None);
    let res_2hop = ret_2hop
        .retrieve("Как AdmissionControl проверяет допуск задач?", Some(2048))
        .await
        .unwrap();

    assert!(res_2hop.items.iter().any(|i| {
        i.page_id == page_c
            && matches!(
                i.reason_selected,
                SelectionReason::GraphExpansionHop2Gap { .. }
            )
    }));
}

#[tokio::test]
async fn stage3_index_lag_detection_and_semantic_incompatibility_guard() {
    let (_tmp, engine) = setup_test_wiki();

    let pid = ingest_page(
        &engine,
        "lag-test",
        "fts-lag-page",
        "Проверка отставания индекса FTS",
        vec!["lag-alias"],
        "Секретный код синхронизации ревизии: ZETA-9000.",
        "# Раздел синхронизации\nСекретный код синхронизации ревизии: ZETA-9000.",
        vec![DeterministicClaimSpec {
            text: "Секретный код синхронизации ревизии: ZETA-9000.".to_string(),
            subject: "ZETA-9000".to_string(),
            scope: "jarvis".to_string(),
            fragment_quote: "Секретный код синхронизации ревизии: ZETA-9000.".to_string(),
            evidence_role: EvidenceRole::Supports,
            verification_status: VerificationState::Supported,
            verification_rationale: Some("test".to_string()),
            is_owner_preference_or_decision: true,
            valid_from: None,
            valid_to: None,
            supersedes_claim_id: None,
            produced_by_llm: false,
        }],
        vec![],
    )
    .await;

    // Искусственно сбрасываем `wiki_fts_index_state`, имитируя отложенный/отстающий индекс
    engine
        .storage()
        .execute_write(move |tx| {
            tx.execute(
                "DELETE FROM wiki_fts_index_state WHERE page_id = ?1",
                [pid.to_string()],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let retriever = engine.retriever(RetrievalConfig::default(), None);

    // В read-only режиме (Этап 8 partial transcript) ретривер явно репортит `LaggingPages`, но всё равно находит страницу
    let ro_res = retriever
        .retrieve_candidates_readonly("ZETA-9000", 5)
        .await
        .unwrap();
    assert_eq!(
        ro_res.index_lag,
        IndexLagStatus::LaggingPages {
            lagging_page_ids: vec![pid]
        }
    );
    assert!(ro_res.items.iter().any(|i| i.page_id == pid));

    // В полном `retrieve` индекс синхронно догоняет принятую ревизию (`CaughtUpSynchronously`)
    let sync_res = retriever.retrieve("ZETA-9000", Some(1024)).await.unwrap();
    assert_eq!(
        sync_res.index_lag,
        IndexLagStatus::CaughtUpSynchronously { reindexed_pages: 1 }
    );

    // Проверяем защиту семантического индекса от несовпадения модели или размерности (п. 4)
    let page = engine
        .storage()
        .execute_read(move |conn| jarvis::wiki::repository::get_page(conn, pid))
        .await
        .unwrap()
        .unwrap();
    let rev_id = page.current_revision_id.unwrap();
    let sec_id = format!("{}:{}:0", pid, rev_id);

    let v1 = SemanticIndexVersion {
        model_name: "test-embed-ru".to_string(),
        model_version: "1.0".to_string(),
        dimensions: 4,
        normalizer_version: NORMALIZER_VERSION.to_string(),
    };
    let doc_in = SemanticDocumentInput {
        section_id: sec_id,
        page_id: pid,
        revision_id: rev_id,
        normalized_text: "секретн код синхронизац".to_string(),
    };

    engine
        .storage()
        .execute_write({
            let v1 = v1.clone();
            let doc_in = doc_in.clone();
            move |tx| upsert_section_vectors_tx(tx, &v1, &[(doc_in, vec![0.5, 0.5, 0.5, 0.5])])
        })
        .await
        .expect("insert v1 vector");

    // Попытка поиска с другой моделью или размерностью обязана вернуть ошибку конфликта (а не молча использовать старый индекс)
    let incompatible_ver = SemanticIndexVersion {
        model_name: "new-embed-model".to_string(),
        model_version: "2.0".to_string(),
        dimensions: 4,
        normalizer_version: NORMALIZER_VERSION.to_string(),
    };
    let mismatch_res = engine
        .storage()
        .execute_read(move |conn| {
            search_exact_vectors_in_sqlite(conn, &incompatible_ver, &[0.5, 0.5, 0.5, 0.5], 5, 100)
        })
        .await;
    assert!(
        matches!(mismatch_res, Err(StorageError::Conflict(_))),
        "Incompatible semantic index model/version must be rejected"
    );
}

#[tokio::test]
async fn stage3_tokenize_endpoint_cache_and_prompt_builder_budget() {
    let server = MockServer::start().await;

    // 1 запрос для прямой проверки фрагмента + 7 уникальных блоков внутри PromptBuildInput = ровно 8 запросов,
    // даже при двукратном вызове count_tokens_or_heuristic и двукратной сборке PromptBuilder!
    Mock::given(method("POST"))
        .and(path("/tokenize"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tokens": [101, 202, 303, 404, 505, 606, 707]
        })))
        .expect(8)
        .mount(&server)
        .await;

    let app_cfg: AppConfig =
        toml::from_str(include_str!("../config/default.toml")).expect("parse default.toml");
    let mut llm_cfg = app_cfg.llm;
    llm_cfg.base_url = server.uri();
    let client = LlamaHttpClient::new(llm_cfg).expect("build client");

    let budget_mgr = TokenBudgetManager::new(OperationBudgetConfig::default(), Some(client));

    // Первый вызов идёт в /tokenize (запрос #1)
    let first = budget_mgr
        .count_tokens_or_heuristic("Тестовый фрагмент для проверки кэша токенизатора")
        .await;
    assert_eq!(first.tokens, 7);
    assert_eq!(first.source, TokenEstimateSource::ExactBackendTokenize);

    // Второй вызов с тем же текстом обязан взяться из кэша без HTTP-запроса
    let second = budget_mgr
        .count_tokens_or_heuristic("Тестовый фрагмент для проверки кэша токенизатора")
        .await;
    assert_eq!(second.tokens, 7);
    assert_eq!(second.source, TokenEstimateSource::CachedBackendTokenize);

    // Сборка промпта через PromptBuilder (7 уникальных блоков -> запросы #2..#8)
    let prompt_input = PromptBuildInput {
        system_rules: "Ты — локальный ассистент Jarvis. Соблюдай инварианты N1–N13.".to_string(),
        tool_schemas: vec![json!({"type": "function", "function": {"name": "wiki_lookup"}})],
        dynamic_state: Some("Режим: тестирование этапа 3".to_string()),
        retrieved_memory: vec![],
        history: vec![
            HistoryEntry::UserMessage {
                content: "Привет, Джарвис!".to_string(),
                token_cost: 0,
            },
            HistoryEntry::AssistantMessage {
                content: "Здравствуйте! Готов к работе.".to_string(),
                token_cost: 0,
            },
        ],
        evidence: vec![EvidenceBlock {
            evidence_id: "ev-1".to_string(),
            source_title: "COMPATIBILITY.md".to_string(),
            url_or_origin: "local://COMPATIBILITY.md".to_string(),
            snippet: "total_slots=4, default_n_ctx=8192".to_string(),
            is_primary: true,
            token_cost: 0,
        }],
        approved_action_args_json: None,
        current_user_query: "Сколько слотов у сервера?".to_string(),
    };

    let assembled = PromptBuilder::build_with_budget_manager(
        prompt_input.clone(),
        Channel::Voice,
        false,
        None,
        &budget_mgr,
    )
    .await
    .expect("build prompt first time");

    assert_eq!(assembled.max_tokens, 256, "Voice channel must reserve 256 output tokens");
    assert!(!assembled.enable_thinking, "Voice channel must disable thinking by default");
    assert!(
        assembled.trim_report.used_input_tokens <= assembled.trim_report.available_input_tokens
    );

    // Повторная сборка того же промпта берёт все 7 блоков из SHA-256 кэша (0 новых запросов к /tokenize)
    let assembled_cached = PromptBuilder::build_with_budget_manager(
        prompt_input,
        Channel::Voice,
        false,
        None,
        &budget_mgr,
    )
    .await
    .expect("build prompt second time from cache");
    assert_eq!(
        assembled_cached.trim_report.estimate_source,
        TokenEstimateSource::CachedBackendTokenize
    );
}