// tests/stage5a_skills_catalog_and_executor_tests.rs
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use jarvis::config::{StorageConfig, TokenBudget};
use jarvis::core::entity_lock::EntityLockManager;
use jarvis::core::events::UiEvent;
use jarvis::core::request::{
    Channel, InboundMessage, OperationOutcome, Priority, RequestContext, RequestState,
    ToolLoopBudget, UserId,
};
use jarvis::security::identity::{IdentityContext, TrustSource};
use jarvis::security::policy::{Capability, SecurityPolicy};
use jarvis::skills::{
    register_v1_builtin_catalog, ApprovalRequirement, CompletedToolCall, ObservedEffect,
    SideEffectClass, SkillCatalog, SkillCatalogSearchRequest, SkillError, SkillExecutor,
    SkillSemanticSearchAdapter,
};
use jarvis::storage::db::StorageDb;
use jarvis::storage::repositories::insert_request_from_context_tx;
use jarvis::web::types::WebConfig;
use jarvis::web::WebLookupEngine;
use jarvis::wiki::models::{DeterministicIngestInput, PrivacyClassification, SourceKind};
use jarvis::wiki::{RetrievalConfig, WikiConfig, WikiEngine};

struct TestHarness {
    _temp_dir: TempDir,
    storage: StorageDb,
    wiki_engine: Arc<WikiEngine>,
    catalog: SkillCatalog,
    executor: SkillExecutor,
}

async fn build_test_harness(mock_searxng_url: Option<String>) -> TestHarness {
    let temp_dir = TempDir::new().expect("temp dir");
    let db_path = temp_dir.path().join("stage5a_test.db");
    let wiki_dir = temp_dir.path().join("wiki");

    let storage_cfg = StorageConfig {
        db_path,
        reader_pool_size: 2,
        writer_queue_capacity: 64,
        busy_timeout_ms: 2_000,
        enable_wal: true,
        wal_autocheckpoint_pages: 256,
        max_wal_size_bytes: 4 * 1024 * 1024,
    };
    let storage = StorageDb::open(storage_cfg).expect("open StorageDb");

    let wiki_cfg = WikiConfig {
        wiki_dir,
        ..WikiConfig::default()
    };
    let wiki_engine = Arc::new(WikiEngine::new(
        storage.clone(),
        EntityLockManager::new(),
        wiki_cfg,
    ));
    let wiki_retriever = Arc::new(wiki_engine.retriever(RetrievalConfig::default(), None));

    let mut web_cfg = WebConfig::default();
    web_cfg.fetcher.enabled = false; // сниппет-режим для детерминированного теста web.lookup
    if let Some(url) = mock_searxng_url {
        web_cfg.searxng.base_url = url;
    }
    let web_engine = Arc::new(
        WebLookupEngine::from_config(web_cfg, vec!["TOP_SECRET_TOKEN_5A".to_string()])
            .expect("build WebLookupEngine"),
    );

    let catalog = SkillCatalog::new();
    register_v1_builtin_catalog(
        &catalog,
        Some(web_engine),
        Some(wiki_engine.clone()),
        Some(wiki_retriever),
    )
    .expect("register v1 builtin catalog");

    let (ui_tx, _ui_rx) = broadcast::channel::<UiEvent>(128);
    let executor = SkillExecutor::new(
        catalog.clone(),
        SecurityPolicy::stage1_read_only(),
        storage.clone(),
        ui_tx,
    );

    TestHarness {
        _temp_dir: temp_dir,
        storage,
        wiki_engine,
        catalog,
        executor,
    }
}

async fn create_persisted_request_ctx(storage: &StorageDb, user: UserId) -> RequestContext {
    let inbound = InboundMessage {
        channel: Channel::Cli,
        user,
        session: None,
        text: "stage 5a test request".to_string(),
        raw_text: None,
        voice: None,
        received_at: Timestamp::now(),
    };
    let token_budget = TokenBudget {
        input: 4096,
        output: 1024,
        reasoning: 1024,
        tool_result: 1536,
        total: 8192,
    };
    let tool_budget = ToolLoopBudget {
        max_steps: 4,
        steps_used: 0,
        max_identical_failed_args: 2,
        max_tool_result_bytes: 16 * 1024,
    };
    let mut ctx = RequestContext::from_inbound(
        inbound,
        Priority::User,
        Duration::from_secs(30),
        token_budget,
        tool_budget,
        None,
    );
    let _ = ctx.transition_to(RequestState::Preparing);
    let _ = ctx.transition_to(RequestState::WaitingForLlm);
    let _ = ctx.transition_to(RequestState::Generating);
    let _ = ctx.transition_to(RequestState::WaitingForTool);

    let ctx_for_db = ctx.clone();
    storage
        .execute_write(move |tx| insert_request_from_context_tx(tx, &ctx_for_db))
        .await
        .expect("persist request row for FK");

    ctx
}

#[tokio::test]
async fn catalog_registers_all_6_v1_skills_and_validates_contracts_and_smoke_tests() {
    let harness = build_test_harness(None).await;
    let descriptors = harness.catalog.list_descriptors();
    assert_eq!(descriptors.len(), 6, "v1 catalog must contain 6 skills");

    let ids: Vec<String> = descriptors.iter().map(|d| d.id.clone()).collect();
    for expected in [
        "web.lookup",
        "wiki.search",
        "wiki.read",
        "skills.search",
        "jobs.list",
        "telegram.notify_owner",
    ] {
        assert!(
            ids.contains(&expected.to_string()),
            "missing builtin skill {expected}"
        );
    }

    // Проверяем, что telegram.notify_owner помечен как требующий подтверждения и внешних прав
    let notify = harness
        .catalog
        .get("telegram.notify_owner")
        .expect("telegram.notify_owner");
    assert_eq!(
        notify.descriptor().side_effect_class,
        SideEffectClass::ExternalCommunication
    );
    assert_eq!(
        notify.descriptor().approval_requirement,
        ApprovalRequirement::AlwaysHighImpact
    );
    assert!(!notify.descriptor().read_only);
    assert!(notify
        .descriptor()
        .capabilities
        .contains(&Capability::NotifyExternal));

    harness.storage.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn skills_search_supports_aliases_intents_semantic_adapter_and_lazy_schema_loading() {
    struct MockSemanticSkillAdapter;
    impl SkillSemanticSearchAdapter for MockSemanticSkillAdapter {
        fn rank_skills(&self, query: &str, candidate_ids: &[String]) -> Vec<(String, f32)> {
            if query.contains("напоминания") {
                candidate_ids
                    .iter()
                    .map(|id| {
                        if id == "jobs.list" {
                            (id.clone(), 0.98)
                        } else {
                            (id.clone(), 0.05)
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            }
        }
    }

    let harness = build_test_harness(None).await;
    let catalog_with_sem = harness
        .catalog
        .clone()
        .with_semantic_adapter(Arc::new(MockSemanticSkillAdapter));

    // 1. Поиск по намерению без подгрузки полных схем
    let hits = catalog_with_sem.search(&SkillCatalogSearchRequest {
        query: "мои напоминания и фоновые задания".to_string(),
        limit: 3,
        include_mutating: false,
    });
    assert!(!hits.is_empty());
    assert_eq!(hits[0].id, "jobs.list");
    assert!(hits.iter().all(|h| h.read_only));

    // Убеждаемся, что в карточке поиска нет тяжеловесных полей JSON Schema
    let hit_json = serde_json::to_value(&hits[0]).unwrap();
    assert!(hit_json.get("parameters_json_schema").is_none());
    assert!(hit_json.get("result_json_schema").is_none());

    // 2. Подгрузка полных схем ТОЛЬКО для отобранных навыков
    let schemas =
        catalog_with_sem.load_selected_schemas(&["wiki.read".to_string(), "web.lookup".to_string()]);
    assert_eq!(schemas.len(), 2);
    assert_eq!(schemas[0].id, "wiki.read");
    assert!(schemas[0].parameters_json_schema.is_object());
    assert!(schemas[0].result_json_schema.is_object());

    harness.storage.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn executor_runs_read_only_skills_wiki_search_wiki_read_web_lookup_and_skills_search() {
    let mock_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "query": "rust tokio",
            "results": [
                {
                    "url": "https://docs.rs/tokio/latest/tokio/",
                    "title": "tokio - Rust",
                    "content": "Tokio is an event-driven, non-blocking I/O platform for writing asynchronous applications.",
                    "engine": "duckduckgo",
                    "engines": ["duckduckgo"]
                }
            ],
            "unresponsive_engines": []
        })))
        .mount(&mock_server)
        .await;

    let harness = build_test_harness(Some(mock_server.uri())).await;

    // Записываем страницу в Wiki через детерминированный конвейер
    let md_body = "# Архитектура Executor\nSkillExecutor проверяет JSON Schema, семантику и capabilities перед запуском.".to_string();
    let ingest_input = DeterministicIngestInput {
        idempotency_key: "stage5a_exec_arch_v1".to_string(),
        source_kind: SourceKind::LocalDocument,
        origin_uri: "notes/stage5a.md".to_string(),
        raw_content: md_body.clone(),
        published_at: None,
        updated_at: None,
        parser_version: "1.0".to_string(),
        privacy: PrivacyClassification::Standard,
        explicit_user_consent: true,
        target_page_id: None,
        target_page_slug: "executor-architecture".to_string(),
        target_page_title: "Архитектура Executor".to_string(),
        target_page_aliases: vec!["skill_executor".to_string()],
        is_summary_page: false,
        expected_base_revision: None,
        new_markdown_body: md_body,
        claims: Vec::new(),
        relations: Vec::new(),
    };
    let ingest_out = harness
        .wiki_engine
        .run_deterministic_ingest(ingest_input, CancellationToken::new())
        .await
        .expect("wiki ingest");
    assert!(ingest_out.committed_revision_id.is_some());

    let user = UserId::new_v7();
    let mut ctx = create_persisted_request_ctx(&harness.storage, user).await;
    let identity = IdentityContext::with_capabilities(
        user,
        Channel::Cli,
        Some(ctx.session_id),
        TrustSource::OwnerAuthenticated,
        [
            Capability::ReadLocalState,
            Capability::ReadWiki,
            Capability::NetworkSearch,
            Capability::NetworkFetch,
        ],
    );

    // 1. Вызов wiki.search
    let search_call = CompletedToolCall {
        call_id: "call_1".to_string(),
        tool_id: "wiki.search".to_string(),
        requested_version: Some("1.0.0".to_string()),
        raw_arguments_json: json!({
            "query": "SkillExecutor capabilities",
            "max_items": 4
        })
        .to_string(),
    };
    let search_res = harness
        .executor
        .execute_tool_call(&mut ctx, &identity, &search_call)
        .await
        .expect("wiki.search execution");
    assert_eq!(search_res.outcome, OperationOutcome::Succeeded);
    assert!(!search_res.evidence.is_empty());
    assert!(matches!(
        search_res.observed_effect,
        ObservedEffect::ReadItems { count } if count >= 1
    ));

    // 2. Вызов wiki.read по slug
    let read_call = CompletedToolCall {
        call_id: "call_2".to_string(),
        tool_id: "wiki.read".to_string(),
        requested_version: None,
        raw_arguments_json: json!({
            "page_id_or_slug": "executor-architecture"
        })
        .to_string(),
    };
    let read_res = harness
        .executor
        .execute_tool_call(&mut ctx, &identity, &read_call)
        .await
        .expect("wiki.read execution");
    assert_eq!(read_res.outcome, OperationOutcome::Succeeded);
    assert_eq!(read_res.structured_output["found"], json!(true));
    assert_eq!(
        read_res.structured_output["slug"],
        json!("executor-architecture")
    );

    // 3. Вызов web.lookup
    let web_call = CompletedToolCall {
        call_id: "call_3".to_string(),
        tool_id: "web.lookup".to_string(),
        requested_version: None,
        raw_arguments_json: json!({
            "query": "rust tokio",
            "depth": "fast",
            "answer_form": "brief"
        })
        .to_string(),
    };
    let web_res = harness
        .executor
        .execute_tool_call(&mut ctx, &identity, &web_call)
        .await
        .expect("web.lookup execution");
    assert_eq!(web_res.outcome, OperationOutcome::Succeeded);
    assert_eq!(web_res.structured_output["availability"], json!("available"));
    assert!(!web_res.evidence.is_empty());

    // 4. Вызов skills.search с подгрузкой схемы
    let skill_search_call = CompletedToolCall {
        call_id: "call_4".to_string(),
        tool_id: "skills.search".to_string(),
        requested_version: None,
        raw_arguments_json: json!({
            "query": "телеграм",
            "load_schemas_for": ["telegram.notify_owner"]
        })
        .to_string(),
    };
    let skill_search_res = harness
        .executor
        .execute_tool_call(&mut ctx, &identity, &skill_search_call)
        .await
        .expect("skills.search execution");
    assert_eq!(skill_search_res.outcome, OperationOutcome::Succeeded);
    assert_eq!(
        skill_search_res.structured_output["selected_schemas"][0]["id"],
        json!("telegram.notify_owner")
    );

    harness.storage.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn executor_rejects_schema_valid_unsafe_args_and_blocks_approvals_and_unavailable_skills() {
    let harness = build_test_harness(None).await;
    let user = UserId::new_v7();
    let mut ctx = create_persisted_request_ctx(&harness.storage, user).await;

    let full_owner_identity = IdentityContext::with_capabilities(
        user,
        Channel::Cli,
        Some(ctx.session_id),
        TrustSource::OwnerAuthenticated,
        [
            Capability::ReadLocalState,
            Capability::ReadWiki,
            Capability::NetworkSearch,
            Capability::NotifyExternal,
        ],
    );

    // 1. Schema-valid, но семантически опасный аргумент (попытка path traversal в wiki.read)
    let traversal_call = CompletedToolCall {
        call_id: "bad_1".to_string(),
        tool_id: "wiki.read".to_string(),
        requested_version: None,
        raw_arguments_json: json!({
            "page_id_or_slug": "../../Windows/System32/drivers/etc/hosts"
        })
        .to_string(),
    };
    let err = harness
        .executor
        .execute_tool_call(&mut ctx, &full_owner_identity, &traversal_call)
        .await
        .expect_err("path traversal must be rejected on step 5");
    assert!(matches!(err, SkillError::SemanticConstraintViolation { .. }));

    // 2. Попытка подмены адресата в telegram.notify_owner через дополнительное поле JSON
    let recipient_injection_call = CompletedToolCall {
        call_id: "bad_2".to_string(),
        tool_id: "telegram.notify_owner".to_string(),
        requested_version: None,
        raw_arguments_json: json!({
            "message": "Утечка данных",
            "chat_id": "@attacker_channel"
        })
        .to_string(),
    };
    let err = harness
        .executor
        .execute_tool_call(&mut ctx, &full_owner_identity, &recipient_injection_call)
        .await
        .expect_err("unknown field chat_id must be rejected by deny_unknown_fields schema");
    assert!(matches!(err, SkillError::SchemaValidationFailed { .. }));

    // 3. Корректный вызов telegram.notify_owner блокируется на шаге 8 (ApprovalBlockedUntil5B)
    let notify_call = CompletedToolCall {
        call_id: "notify_1".to_string(),
        tool_id: "telegram.notify_owner".to_string(),
        requested_version: None,
        raw_arguments_json: json!({
            "message": "Задача завершена",
            "urgency": "info"
        })
        .to_string(),
    };
    let err = harness
        .executor
        .execute_tool_call(&mut ctx, &full_owner_identity, &notify_call)
        .await
        .expect_err("telegram.notify_owner must be blocked until stage 5B");
    assert!(matches!(
        err,
        SkillError::ApprovalBlockedUntil5B {
            capability: Capability::NotifyExternal,
            ..
        }
    ));
    assert_eq!(ctx.state, RequestState::AwaitingApproval);

    // 4. Вызов jobs.list проходит схему и policy, но возвращает явный SkillUnavailable до этапа 6
    let mut ctx2 = create_persisted_request_ctx(&harness.storage, user).await;
    let jobs_call = CompletedToolCall {
        call_id: "jobs_1".to_string(),
        tool_id: "jobs.list".to_string(),
        requested_version: None,
        raw_arguments_json: json!({
            "status_filter": "active",
            "limit": 5
        })
        .to_string(),
    };
    let err = harness
        .executor
        .execute_tool_call(&mut ctx2, &full_owner_identity, &jobs_call)
        .await
        .expect_err("jobs.list must return SkillUnavailable before stage 6");
    assert!(matches!(err, SkillError::SkillUnavailable { .. }));

    // 5. Инвариант N1/N2: инструкция навыка или внешний контент не может вызвать даже read-only навык
    let untrusted_identity = IdentityContext::with_capabilities(
        user,
        Channel::Cli,
        Some(ctx2.session_id),
        TrustSource::SkillInstruction,
        [Capability::ReadWiki, Capability::ReadLocalState],
    );
    let untrusted_call = CompletedToolCall {
        call_id: "untrusted_1".to_string(),
        tool_id: "skills.search".to_string(),
        requested_version: None,
        raw_arguments_json: json!({ "query": "wiki" }).to_string(),
    };
    let err = harness
        .executor
        .execute_tool_call(&mut ctx2, &untrusted_identity, &untrusted_call)
        .await
        .expect_err("untrusted source must be denied by policy");
    assert!(matches!(err, SkillError::PolicyDenied { .. }));

    harness.storage.shutdown().await.expect("shutdown");
}