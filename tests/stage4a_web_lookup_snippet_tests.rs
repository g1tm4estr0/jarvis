// tests/stage4a_web_lookup_snippet_tests.rs
use std::sync::Arc;

use jarvis::skills::types::VerificationState;
use jarvis::web::privacy::{OutboundPrivacyGuard, PrivacyViolationKind};
use jarvis::web::profiles::build_execution_plan;
use jarvis::web::provider::{DuckDuckGoHtmlProvider, SearxngProvider};
use jarvis::web::types::{
    AnswerForm, CoverageStatus, DuckDuckGoHtmlConfig, EvidenceKind, FreshnessRequirement,
    LookupAvailability, LookupDepth, LookupPrivacyContext, LookupRequest, SearxngConfig,
    SourceFetchStatus, UnavailableReason, WebConfig, WebError,
};
use jarvis::web::WebLookupEngine;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn make_test_engine(searxng_url: String) -> WebLookupEngine {
    let mut cfg = WebConfig::default();
    cfg.fetcher.enabled = false;
    cfg.searxng.base_url = searxng_url;
    cfg.searxng.max_retries = 0;
    cfg.searxng.request_timeout_ms = 3_500;
    cfg.searxng.rate_limit_per_sec = 50;

    let provider = Arc::new(SearxngProvider::new(cfg.searxng.clone()).expect("searxng provider"));
    let guard = Arc::new(OutboundPrivacyGuard::new(
        vec!["my-secret-api-token-999".to_string()],
        vec!["проект сатурн секретный бюджет".to_string()],
    ));

    WebLookupEngine::new(cfg, provider, None, guard)
}

#[tokio::test]
async fn searxng_snippet_lookup_populates_evidence_packet_without_invented_fields() {
    let server = MockServer::start().await;

    let body = json!({
        "query": "rust tokio cancellation token",
        "results": [
            {
                "url": "https://docs.rs/tokio-util/latest/tokio_util/sync/struct.CancellationToken.html",
                "title": "CancellationToken in tokio_util::sync - Rust",
                "content": "A token which can be used to signal a cancellation request to one or more tasks.",
                "engine": "duckduckgo",
                "engines": ["duckduckgo", "brave"],
                "publishedDate": "2026-01-15"
            },
            {
                "url": "https://github.com/tokio-rs/tokio",
                "title": "tokio-rs/tokio: A runtime for writing reliable asynchronous applications",
                "content": "Tokio is an event-driven, non-blocking I/O platform for writing asynchronous applications.",
                "engine": "github"
            }
        ],
        "unresponsive_engines": [
            ["google", "timeout"]
        ]
    });

    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("format", "json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;

    let engine = make_test_engine(server.uri());
    let req = LookupRequest::new_fast("rust tokio cancellation token");
    let packet = engine
        .lookup(req, CancellationToken::new())
        .await
        .expect("lookup should succeed");

    assert!(packet.is_available());
    match &packet.availability {
        LookupAvailability::Available {
            provider,
            degraded_engines,
        } => {
            assert_eq!(provider, "searxng");
            assert_eq!(degraded_engines.len(), 1);
            assert_eq!(degraded_engines[0].engine, "google");
            assert_eq!(degraded_engines[0].reason, "timeout");
        }
        other => panic!("expected Available, got {other:?}"),
    }

    assert_eq!(packet.sources.len(), 2);
    for src in &packet.sources {
        assert!(!src.search_result_url.is_empty());
        assert!(!src.snippet_hash.is_empty());
        // Контракт сниппет-режима 4A: поля до загрузки документа (4B) строго None
        assert_eq!(src.final_url, None);
        assert_eq!(src.content_hash, None);
        assert_eq!(src.fetched_at, None);
        assert_eq!(src.fetch_status, SourceFetchStatus::NotFetched);
    }

    assert_eq!(packet.evidence.len(), 2);
    for ev in &packet.evidence {
        assert_eq!(ev.kind, EvidenceKind::SnippetOnly);
        assert_eq!(ev.verification_state, VerificationState::Unverified);
        assert!(packet.find_source(&ev.source_id).is_some());
    }

    // В сниппет-режиме 4A без проверенного полного текста статус покрытия — Partial
    assert_eq!(packet.coverage.status, CoverageStatus::Partial);

    let blocks = engine.to_prompt_evidence_blocks(&packet, 512, None).await;
    assert_eq!(blocks.len(), 2);
    assert!(blocks[0].is_primary);
    assert!(blocks[0].snippet.contains("Unverified"));
    assert!(blocks[0].snippet.contains("NotFetched"));
}

#[tokio::test]
async fn searxng_connection_refused_returns_normal_unavailable_mode() {
    let closed_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        listener.local_addr().expect("local_addr").port()
    };
    let engine = make_test_engine(format!("http://127.0.0.1:{closed_port}"));
    let req = LookupRequest::new_fast("проверка недоступного searxng");

    let packet = engine
        .lookup(req, CancellationToken::new())
        .await
        .expect("offline/connection refused must not fail with Err, must return Unavailable packet");

    assert!(!packet.is_available());
    assert_eq!(packet.coverage.status, CoverageStatus::Unavailable);
    assert!(packet.sources.is_empty());
    match packet.availability {
        LookupAvailability::Unavailable { reason, .. } => {
            assert_eq!(reason, UnavailableReason::ConnectionRefused);
        }
        other => panic!("expected Unavailable(ConnectionRefused), got {other:?}"),
    }
}

#[tokio::test]
async fn searxng_403_and_429_and_5xx_are_handled_gracefully() {
    let server = MockServer::start().await;

    // 1. HTTP 403 (format=json не включён в settings.yml)
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "forbidden_case"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;

    // 2. HTTP 429 с Retry-After
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "ratelimit_case"))
        .respond_with(
            ResponseTemplate::new(429).insert_header("Retry-After", "3"),
        )
        .mount(&server)
        .await;

    // 3. HTTP 503 Server Error
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "server_error_case"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let engine = make_test_engine(server.uri());

    let p403 = engine
        .lookup(LookupRequest::new_fast("forbidden_case"), CancellationToken::new())
        .await
        .expect("403 handled");
    match p403.availability {
        LookupAvailability::Unavailable {
            reason, diagnostic, ..
        } => {
            assert_eq!(reason, UnavailableReason::JsonFormatForbidden403);
            assert!(diagnostic.contains("search.formats"));
        }
        other => panic!("expected 403 Unavailable, got {other:?}"),
    }

    let p429 = engine
        .lookup(LookupRequest::new_fast("ratelimit_case"), CancellationToken::new())
        .await
        .expect("429 handled");
    match p429.availability {
        LookupAvailability::Unavailable {
            reason,
            retry_after_ms,
            ..
        } => {
            assert_eq!(reason, UnavailableReason::RateLimited429);
            assert_eq!(retry_after_ms, Some(3_000));
        }
        other => panic!("expected 429 Unavailable, got {other:?}"),
    }

    let p503 = engine
        .lookup(
            LookupRequest::new_fast("server_error_case"),
            CancellationToken::new(),
        )
        .await
        .expect("503 handled");
    match p503.availability {
        LookupAvailability::Unavailable { reason, .. } => {
            assert_eq!(reason, UnavailableReason::UpstreamServerError5xx);
        }
        other => panic!("expected 5xx Unavailable, got {other:?}"),
    }
}

#[tokio::test]
async fn outbound_privacy_blocks_secrets_local_paths_and_unapproved_wiki_details() {
    let server = MockServer::start().await;
    let engine = make_test_engine(server.uri());

    // 1. Утечка известного секрета
    let err_secret = engine
        .lookup(
            LookupRequest::new_fast("почему не работает ключ my-secret-api-token-999"),
            CancellationToken::new(),
        )
        .await
        .expect_err("secret must be blocked");
    assert!(matches!(err_secret, WebError::PrivacyViolation { .. }));

    // 2. Утечка локального пути Windows
    let err_path = engine
        .lookup(
            LookupRequest::new_fast(r"ошибка чтения C:\Users\user\Documents\secret.txt"),
            CancellationToken::new(),
        )
        .await
        .expect_err("local path must be blocked");
    assert!(matches!(err_path, WebError::PrivacyViolation { .. }));

    // 3. Неразрешённые персональные детали из Wiki
    let err_wiki = engine
        .lookup(
            LookupRequest::new_fast("аналитика проект сатурн секретный бюджет 2026"),
            CancellationToken::new(),
        )
        .await
        .expect_err("unapproved personal wiki marker must be blocked");
    assert!(matches!(err_wiki, WebError::PrivacyViolation { .. }));

    // Проверяем, что в аудит-логе нет сырого секрета, но зафиксированы причины отказа
    let records = engine.privacy_guard().recent_audit_records();
    assert_eq!(records.len(), 3);
    assert!(!records[0].allowed);
    assert_eq!(
        records[0].violation_kind,
        Some(PrivacyViolationKind::SecretOrTokenDetected)
    );
    assert!(!records[0]
        .masked_query_preview
        .contains("my-secret-api-token-999"));
    assert_eq!(
        records[1].violation_kind,
        Some(PrivacyViolationKind::LocalFilePathDetected)
    );
    assert_eq!(
        records[2].violation_kind,
        Some(PrivacyViolationKind::UnapprovedPersonalWikiData)
    );
}

#[tokio::test]
async fn profiles_separate_depth_from_answer_form_and_research_runs_second_round_for_gaps() {
    let cfg = WebConfig::default();

    // Проверка независимости AnswerForm от LookupDepth (п. 1)
    let mut req_brief = LookupRequest::new_fast("rust async");
    req_brief.depth = LookupDepth::Fast;
    req_brief.answer_form = AnswerForm::Brief;

    let mut req_detailed = LookupRequest::new_fast("rust async");
    req_detailed.depth = LookupDepth::Fast;
    req_detailed.answer_form = AnswerForm::Detailed;

    let plan_brief = build_execution_plan(&req_brief, &cfg);
    let plan_detailed = build_execution_plan(&req_detailed, &cfg);
    assert_eq!(plan_brief.budget, plan_detailed.budget);
    assert_eq!(plan_brief.round1_queries, plan_detailed.round1_queries);

    // Двухраундовый Research: первый аспект находит результат, второй аспект пустой в 1-м раунде -> запускается 2-й раунд
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "qwen3.5 архитектура"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [
                {
                    "url": "https://example.org/qwen-arch",
                    "title": "Qwen Architecture",
                    "content": "Описание архитектуры модели Qwen.",
                    "engine": "bing"
                }
            ]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "qwen3.5 квантизация"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": []
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "qwen3.5 квантизация подробности"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [
                {
                    "url": "https://example.org/qwen-quant",
                    "title": "Qwen Quantization GGUF",
                    "content": "Подробности Q4_K_M квантизации.",
                    "engine": "duckduckgo"
                }
            ]
        })))
        .mount(&server)
        .await;

    let engine = make_test_engine(server.uri());
    let research_req = LookupRequest {
        primary_query: "qwen3.5".to_string(),
        aspects: vec!["архитектура".to_string(), "квантизация".to_string()],
        locale: "ru-RU".to_string(),
        language: "ru".to_string(),
        depth: LookupDepth::Research,
        answer_form: AnswerForm::Detailed,
        freshness: FreshnessRequirement::PastYear,
        deadline_ms: 5_000,
        budget: None,
        privacy: LookupPrivacyContext::default(),
    };

    let packet = engine
        .lookup(research_req, CancellationToken::new())
        .await
        .expect("research lookup");

    assert_eq!(packet.executed_queries.len(), 3);
    assert!(packet
        .executed_queries
        .contains(&"qwen3.5 квантизация подробности".to_string()));
    assert_eq!(packet.sources.len(), 2);
    assert_eq!(packet.coverage.covered_aspects.len(), 2);
    assert_eq!(packet.coverage.status, CoverageStatus::Partial);
}

#[tokio::test]
async fn duckduckgo_experimental_provider_disabled_by_default_and_handles_captcha_202() {
    let default_ddg = DuckDuckGoHtmlConfig::default();
    assert!(!default_ddg.enabled);

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/html/"))
        .respond_with(ResponseTemplate::new(202).set_body_string("<html>captcha challenge</html>"))
        .mount(&server)
        .await;

    let mut cfg = WebConfig::default();
    cfg.searxng.enabled = false;
    cfg.duckduckgo_html = DuckDuckGoHtmlConfig {
        enabled: true,
        endpoint_url: format!("{}/html/", server.uri()),
        request_timeout_ms: 1_500,
        min_interval_ms: 1_000,
    };

    let searxng = Arc::new(SearxngProvider::new(cfg.searxng.clone()).unwrap());
    let ddg = Arc::new(DuckDuckGoHtmlProvider::new(cfg.duckduckgo_html.clone()).unwrap());
    let guard = Arc::new(OutboundPrivacyGuard::new(Vec::new(), Vec::new()));
    let engine = WebLookupEngine::new(cfg, searxng, Some(ddg), guard);

    let packet = engine
        .lookup(LookupRequest::new_fast("тест капчи ddg"), CancellationToken::new())
        .await
        .expect("ddg captcha handled");

    assert!(!packet.is_available());
    match packet.availability {
        LookupAvailability::Unavailable {
            provider, reason, ..
        } => {
            assert_eq!(provider, "duckduckgo_html_experimental");
            assert_eq!(reason, UnavailableReason::CaptchaOrBotChallenge);
        }
        other => panic!("expected CaptchaOrBotChallenge, got {other:?}"),
    }
}