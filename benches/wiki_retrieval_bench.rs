// benches/wiki_retrieval_bench.rs
use std::path::PathBuf;

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use tempfile::TempDir;
use tokio::runtime::Runtime;
use tokio_util::sync::CancellationToken;

use jarvis::config::StorageConfig;
use jarvis::core::entity_lock::EntityLockManager;
use jarvis::skills::types::VerificationState;
use jarvis::storage::db::StorageDb;
use jarvis::wiki::models::{
    DeterministicClaimSpec, DeterministicIngestInput, EvidenceRole, PrivacyClassification,
    SourceKind,
};
use jarvis::wiki::retriever::RetrievalConfig;
use jarvis::wiki::{WikiConfig, WikiEngine};

fn build_benchmark_wiki(rt: &Runtime) -> (TempDir, WikiEngine) {
    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("bench_wiki.sqlite");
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

    let storage = StorageDb::open(storage_cfg).expect("open db");
    let locks = EntityLockManager::new();
    let wiki_cfg = WikiConfig {
        wiki_dir: PathBuf::from(&wiki_dir),
        ..WikiConfig::default()
    };
    let engine = WikiEngine::new(storage, locks, wiki_cfg);

    rt.block_on(async {
        for idx in 0..25 {
            let slug = format!("service-node-{idx}");
            let title = format!("Узел подсистемы {idx} (Jarvis)");
            let quote = format!(
                "Конфигурация узла {idx}: порт {} и модель Qwen3.5-9B-Q4_K_M.gguf на C:\\Jarvis\\node_{idx}.",
                8080 + idx
            );
            let body = format!(
                "# Развёртывание узла {idx}\n{quote}\n\n## Лимиты памяти\nВыделено {} МБ для индексации.",
                512 + idx * 16
            );

            let input = DeterministicIngestInput {
                idempotency_key: format!("bench-ingest-{idx}"),
                source_kind: SourceKind::User,
                origin_uri: format!("user://bench/{idx}"),
                raw_content: quote.clone(),
                published_at: None,
                updated_at: None,
                parser_version: "v1".to_string(),
                privacy: PrivacyClassification::Standard,
                explicit_user_consent: true,
                target_page_id: None,
                target_page_slug: slug,
                target_page_title: title,
                target_page_aliases: vec![format!("node{idx}"), format!("узел-{idx}")],
                is_summary_page: false,
                expected_base_revision: None,
                new_markdown_body: body,
                claims: vec![DeterministicClaimSpec {
                    text: quote.clone(),
                    subject: format!("node-{idx}"),
                    scope: "jarvis".to_string(),
                    fragment_quote: quote,
                    evidence_role: EvidenceRole::Supports,
                    verification_status: VerificationState::Supported,
                    verification_rationale: Some("bench fixture".to_string()),
                    is_owner_preference_or_decision: true,
                    valid_from: None,
                    valid_to: None,
                    supersedes_claim_id: None,
                    produced_by_llm: false,
                }],
                relations: vec![],
            };

            engine
                .run_deterministic_ingest(input, CancellationToken::new())
                .await
                .expect("ingest page");
        }
    });

    (tmp, engine)
}

fn bench_wiki_retrieval(c: &mut Criterion) {
    let rt = Runtime::new().expect("tokio runtime");
    let (_tmp, engine) = build_benchmark_wiki(&rt);
    let retriever = engine.retriever(RetrievalConfig::default(), None);

    c.bench_function("wiki_fts5_retrieve_query", |b| {
        b.iter(|| {
            rt.block_on(async {
                let res = retriever
                    .retrieve(
                        black_box("какой порт у развёртывания узла 12 и путь C:\\Jarvis\\node_12"),
                        Some(2048),
                    )
                    .await
                    .expect("retrieve");
                black_box(res.items.len());
            });
        });
    });
}

criterion_group!(benches, bench_wiki_retrieval);
criterion_main!(benches);