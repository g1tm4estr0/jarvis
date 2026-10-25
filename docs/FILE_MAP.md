# FILE_MAP (обновлено: этап 2B / done-2b)

## Корень
- `Cargo.toml` — workspace, пакет `jarvis`; features: `telegram`, `web-ui`, `voice`, `oww`, `semantic`, `tts-sidecar`; exclude: `tools/dep_probe`, `overlay/src-tauri`. Статус: done.
- `rust-toolchain.toml` — `stable`, `x86_64-pc-windows-msvc`. Статус: done.
- `.gitignore`, `README.md`, `config/default.toml` — done.
- `migrations/0001_initial.sql` — начальная схема SQLite (`schema_metadata`, `sessions`, `requests`, `operations`, `operation_events`, `approvals`, `durable_jobs`, `outbox`). Статус: done.
- `migrations/0002_wiki_core.sql` — каноническая схема Wiki (`wiki_sources`, `wiki_source_snapshots`, `wiki_source_fragments`, `wiki_pages`, `wiki_page_aliases`, `wiki_page_revisions`, `wiki_claims`, `wiki_claim_evidence`, `wiki_relations`, `wiki_compilation_jobs`, `wiki_compilation_checkpoints`, `wiki_summary_dependencies`, `wiki_markdown_imports`, `wiki_sync_conflicts`). Статус: done.

## src
- `src/lib.rs` — модули `adapters`, `config`, `core`, `error`, `llm`, `security`, `skills`, `storage`, `telemetry`, `wiki`. Статус: done.
- `src/main.rs` — точка входа бинарника и Tokio runtime. Статус: done.
- `src/error.rs` — `ConfigError`, `LlmError`, `CoreError`, `StorageError`, `AppError`. Статус: done.
- `src/config.rs` — `AppConfig { llm, limits, cpu_pool, storage, telemetry, paths, wiki: WikiConfig (#[serde(default)]) }`, `SecretsConfig`, `LoadedConfig`; `load`, `validate`, `to_effective_non_secret_toml`; `SecretsConfig::validate`. Статус: done.

## Core
- `src/core/mod.rs` — `CoreHandle`: `new`, `register_skill`, `entity_locks`, `cpu_pool`, `storage`, `owned_children`, `submit`, `submit_with_options`, `cancel`, `decide_approval`, `subscribe`, `shutdown`; каналы `broadcast<UiEvent>` и `mpsc` control. Статус: done.
- `src/core/request.rs` — IDs, `Channel`, `Priority`, `InboundMessage`, `CancelTarget`, `RequestState`, `OperationOutcome`, `ToolLoopBudget`, `RequestOutcome`, `RequestHandle`, `RequestContext`. Статус: done.
- `src/core/events.rs` — `UiEvent`, `VoiceState`, `WakeSource`, `SystemLevel`; реэкспорт `ResponseSegment`, `SpeechPolicy`, `VerificationState`. Статус: done.
- `src/core/priority_queue.rs` — пятиклассовая очередь с aging/fairness, coalescing и отменой. Статус: done.
- `src/core/cpu_pool.rs` — пул `Short` / `Heavy`. Статус: done.
- `src/core/resources.rs` — контроль RAM/RSS. Статус: done.
- `src/core/entity_lock.rs` — `EntityKey`, `EntityLockGuard`, `MultiEntityLockGuard`, `EntityLockManager`. Статус: done.
- `src/core/orchestrator.rs` — `Orchestrator`, жизненный цикл запроса и tool loop. Статус: done.
- `src/core/shutdown.rs` — `ShutdownReport`, `OwnedChildRegistry`, `mark_incomplete_records_on_shutdown`. Статус: done.

## Security / skills
- `src/security/*` — `TrustSource`, `IdentityContext`, `ApprovalVote`, `ApprovalDecision`, `Capability`, `ApprovalRequired`, `Denied`, `PolicyDecision`, `PolicyError`, `SecurityPolicy`. Статус: done.
- `src/skills/*` — `VerificationState`, `SpeechPolicy`, `ResponseSegment`, `SkillRiskClass`, `SkillDescriptor`, `SkillContext`, `SkillExecutionOutput`, trait `Skill`, `EchoReadOnlyTestSkill`, `GateMode`, `PassThroughGate`. Статус: partial (5A/5B).

## Прочее
- `src/telemetry/*`, `src/llm/*`, `src/storage/*`, `src/adapters/*` — done; `ask` работает через `CoreHandle`.
- `tests/llm_stream_tests.rs`, `tests/stage1a_core_and_storage_tests.rs`, `tests/stage1b_control_loop_tests.rs` — done.

## Wiki 2B
- `src/wiki/mod.rs` — фасад Wiki; модули `llm_extract`, `markdown_export`, `markdown_import`, `models`, `pipeline`, `privacy`, `provenance`, `repository`, `summaries`; реэкспорт `VerificationState` и моделей. `WikiConfig` с полями `wiki_dir`, `frontmatter_schema_version`, `atomic_replace_max_retries`, `atomic_replace_initial_backoff_ms`, `max_source_bytes`, `backup_retention_days`, `max_fragment_chars`, `bg_llm_output_budget_tokens`, `bg_llm_seed`, `watcher_debounce_ms`. `WikiEngine`: `new`, `config`, `wiki_dir`, `storage`, `entity_locks`, `run_deterministic_ingest`, `run_llm_ingest`, `flush_pending_markdown_exports`, `scan_and_import_markdown_dir`, `read_summary_page`, `rebuild_stale_summaries`. Статус: done.
- `src/wiki/models.rs` — newtype IDs 13 сущностей; `SourceKind`, `PrivacyClassification`, `Source`, `SourceSnapshot`, `FragmentLocator`, `SourceFragment`, `Page`, `PageRevision`, `FreshnessStatus`, `VerificationBasis`, `Claim`, `EvidenceRole`, `EvidenceLinkMethod`, `ClaimEvidence`, `RelationType`, `RelationEndpointKind`, `Relation`, `PipelineStage`, `CompilationJobStatus`, `CompilationJob`, `CompilationCheckpoint`, `SummaryDependency`, `MarkdownImport`, `SyncConflict`, `DeterministicClaimSpec`, `DeterministicIngestInput`, `PipelineOutcome`; 2B-типы: `LlmStepMetrics`, `LlmIngestInput`, `PairRelationVerdict`, `VerifiedPairComparison`, `StagedPagePatch`, `MarkdownFileImportStatus`, `MarkdownScanReport`, `SummarySpec`, `SummaryReadView`, `SummaryRebuildReport`. Статус: done.
- `src/wiki/provenance.rs` — `normalize_line_endings`, `compute_content_sha256`, `validate_origin_uri`, `locate_exact_fragment`, `resolve_claim_verification`, `validate_and_normalize_relation`. Статус: done.
- `src/wiki/privacy.rs` — `PrivacyPurgeReport`, `detect_secret_or_credential`, `detect_prompt_injection_signals`, `validate_ingest_privacy`, `can_include_in_external_search_query`, `purge_page_and_propagate_tx`, `redact_source_snapshots_tx`. Статус: done.
- `src/wiki/repository.rs` — 2A: `upsert_source_tx`, `insert_or_get_snapshot_tx`, `insert_or_get_fragment_tx`, `find_affected_pages_simplified`, `get_page`, `get_page_revision`, `get_or_create_compilation_job_tx`, `get_checkpoint`, `save_checkpoint_tx`, `update_job_status_tx`, `insert_claim_and_evidence_tx`, `list_claims_for_page`, `insert_relation_tx`, `list_all_relations`, `register_summary_dependency_tx`, `invalidate_dependent_summaries_tx`, `insert_sync_conflict_tx`, `list_unresolved_conflicts`, `get_fragment`; 2B: `list_active_pages`, `get_page_by_slug`, `update_page_markdown_path_tx`, `insert_candidate_page_revision_tx`, `insert_markdown_import_tx`, `list_markdown_imports_for_page`, `list_summary_dependencies`, `list_stale_summary_page_ids`, `mark_summary_rebuilt_tx`. Статус: done.
- `src/wiki/llm_extract.rs` — плоские JSON-схемы, фоновые вызовы через `LlmScheduler` (`Priority::Background`), `jsonschema` с 1 ремонтом, проверка точных цитат; `FlatCandidateClaimItem`, `LlmClaimConfidence`, `FlatClaimExtractionResponse`, `FlatPairComparisonResponse`, `FlatStagedPatchResponse`; `stage4_claim_extraction_json_schema`, `stage5_pair_comparison_json_schema`, `stage6_staged_patch_json_schema`, `split_into_bounded_fragments`, `run_structured_bg_step_with_single_repair`, `extract_candidate_claims_stage4`, `analyze_contradictions_stage5`, `prepare_staged_patch_stage6`. Статус: done.
- `src/wiki/markdown_export.rs` — YAML-frontmatter, санитизация Windows-имён, атомарный экспорт; `OUTBOX_TOPIC_MARKDOWN_EXPORT`, `MarkdownFrontmatter`, `MarkdownOutboxPayload`, `MarkdownExportResult`, `render_markdown_with_frontmatter`, `parse_markdown_frontmatter`, `sanitize_windows_markdown_filename`, `ntfs_paths_equal`, `export_markdown_file_atomic`. Статус: done.
- `src/wiki/markdown_import.rs` — watcher `notify`, сканер `data/wiki/`, импорт ручных правок, переименование без смены `page_id`, `SyncConflict` с unified diff; `MarkdownWatcherHandle`, `compute_markdown_unified_diff`, `import_single_markdown_file`, `scan_and_import_wiki_dir`. Статус: done.
- `src/wiki/summaries.rs` — `create_or_update_summary_page`, `read_summary_page`, `rebuild_stale_summaries`. Статус: done.
- `src/wiki/pipeline.rs` — `run_deterministic_pipeline`, `run_llm_ingest_pipeline`, `flush_markdown_outbox`. Статус: done.
- `tests/stage2a_wiki_core_tests.rs`, `tests/stage2b_wiki_llm_sync_tests.rs` — done.

## Планируемые файлы
- Этап 3: `src/wiki/stemmer.rs`, `src/wiki/retriever.rs`, `src/llm/token_budget.rs`, `src/llm/prompt_builder.rs`, `migrations/0003_wiki_fts5.sql`.
- Далее: `src/storage/backup.rs`, `src/web/*` (4A/4B), `src/skills/*` (5A/5B), `src/jobs/*`, `src/adapters/telegram.rs`, `src/adapters/web_ui.rs`, `src/voice/*`.
- Вне v1: почта, соцсети, другие мессенджеры.