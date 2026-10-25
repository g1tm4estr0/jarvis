// src/wiki/models.rs
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::core::request::jiff_timestamp_serde;
pub use crate::skills::types::VerificationState;

macro_rules! define_wiki_id {
    ($name:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Uuid);

        impl $name {
            pub fn new_v7() -> Self {
                Self(Uuid::now_v7())
            }

            pub fn from_uuid(id: Uuid) -> Self {
                Self(id)
            }

            pub fn parse_str(s: &str) -> Result<Self, uuid::Error> {
                Ok(Self(Uuid::parse_str(s)?))
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{}", self.0)
            }
        }
    };
}

define_wiki_id!(SourceId);
define_wiki_id!(SnapshotId);
define_wiki_id!(FragmentId);
define_wiki_id!(PageId);
define_wiki_id!(RevisionId);
define_wiki_id!(ClaimId);
define_wiki_id!(EvidenceId);
define_wiki_id!(RelationId);
define_wiki_id!(CompilationJobId);
define_wiki_id!(CheckpointId);
define_wiki_id!(SummaryDependencyId);
define_wiki_id!(MarkdownImportId);
define_wiki_id!(SyncConflictId);

/// Тип источника знаний (п. 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    User,
    LocalDocument,
    Web,
    MarkdownImport,
}

impl SourceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::LocalDocument => "local_document",
            Self::Web => "web",
            Self::MarkdownImport => "markdown_import",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "user" => Some(Self::User),
            "local_document" => Some(Self::LocalDocument),
            "web" => Some(Self::Web),
            "markdown_import" => Some(Self::MarkdownImport),
            _ => None,
        }
    }
}

/// Уровень приватности и правила согласия (п. 2 и п. 9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyClassification {
    /// Обычные проектные/технические знания владельца.
    Standard,
    /// Персональные сведения владельца, импортированные только с явного согласия.
    PersonalExplicitConsent,
    /// Конфиденциальные локальные заметки (никогда не попадают во внешние поисковые запросы).
    RestrictedLocalOnly,
}

impl PrivacyClassification {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::PersonalExplicitConsent => "personal_explicit_consent",
            Self::RestrictedLocalOnly => "restricted_local_only",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "standard" => Some(Self::Standard),
            "personal_explicit_consent" => Some(Self::PersonalExplicitConsent),
            "restricted_local_only" => Some(Self::RestrictedLocalOnly),
            _ => None,
        }
    }
}

/// 1. Сущность Source (логический источник).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub source_id: SourceId,
    pub kind: SourceKind,
    pub origin_uri: String,
    pub title: Option<String>,
    pub privacy: PrivacyClassification,
    #[serde(with = "jiff_timestamp_serde")]
    pub created_at: Timestamp,
}

/// 2. Сущность SourceSnapshot (неизменяемый слепок сырья с SHA-256).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSnapshot {
    pub snapshot_id: SnapshotId,
    pub source_id: SourceId,
    pub kind: SourceKind,
    pub origin_uri: String,
    #[serde(with = "jiff_timestamp_serde")]
    pub fetched_at: Timestamp,
    pub published_at: Option<String>,
    pub updated_at: Option<String>,
    pub content_hash: String,
    pub raw_content: String,
    pub parser_version: String,
    pub access_scope: String,
    pub privacy: PrivacyClassification,
    pub contains_prompt_injection_signals: bool,
}

/// Координаты или устойчивый локатор фрагмента внутри `SourceSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FragmentLocator {
    pub byte_start: usize,
    pub byte_end: usize,
    pub section_anchor: Option<String>,
}

/// 3. Сущность SourceFragment (точный фрагмент внутри снимка).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFragment {
    pub fragment_id: FragmentId,
    pub snapshot_id: SnapshotId,
    pub exact_text: String,
    pub locator: FragmentLocator,
    pub fragment_hash: String,
}

/// 4. Сущность Page (логическая страница Wiki со стабильным `page_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    pub page_id: PageId,
    pub slug: String,
    pub title: String,
    pub aliases: Vec<String>,
    pub is_summary_page: bool,
    pub is_stale_summary: bool,
    pub current_revision_id: Option<RevisionId>,
    pub current_revision_number: u64,
    pub markdown_rel_path: String,
    pub last_exported_hash: Option<String>,
    pub privacy: PrivacyClassification,
    pub is_deleted: bool,
    #[serde(with = "jiff_timestamp_serde")]
    pub created_at: Timestamp,
    #[serde(with = "jiff_timestamp_serde")]
    pub updated_at: Timestamp,
}

/// 5. Сущность PageRevision (принятая или кандидатная ревизия страницы).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRevision {
    pub revision_id: RevisionId,
    pub page_id: PageId,
    pub revision_number: u64,
    pub base_revision_number: Option<u64>,
    pub title: String,
    pub markdown_body: String,
    pub content_hash: String,
    pub schema_version: u32,
    pub accepted: bool,
    pub created_by_job_id: Option<CompilationJobId>,
    #[serde(with = "jiff_timestamp_serde")]
    pub created_at: Timestamp,
}

/// Ось актуальности утверждения (п. 3: разделена с осью `VerificationState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreshnessStatus {
    Current,
    Stale,
    Superseded,
    Unknown,
}

impl FreshnessStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Stale => "stale",
            Self::Superseded => "superseded",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "current" => Some(Self::Current),
            "stale" => Some(Self::Stale),
            "superseded" => Some(Self::Superseded),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// Основание для статуса верификации утверждения (п. 3: `Supported` требует описанного основания).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationBasis {
    /// Нет проверенного основания (`Unverified` или `Assumption`).
    None,
    /// Прямое высказывание владельца о его личном предпочтении или решении по проекту.
    OwnerPreferenceOrDecision { rationale: String },
    /// Точное подтверждение проверяемым фрагментом авторитетного источника с пояснением.
    VerifiedFragment {
        fragment_id: FragmentId,
        rationale: String,
    },
    /// Наличие конфликтующих свидетельств (`Disputed`).
    DisputedEvidence { summary: String },
}

/// 6. Сущность Claim (структурированное утверждение с раздельными осями verification и freshness).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub claim_id: ClaimId,
    pub page_id: PageId,
    pub revision_id: RevisionId,
    pub text: String,
    pub subject: String,
    pub scope: String,
    #[serde(with = "jiff_timestamp_serde")]
    pub observed_at: Timestamp,
    pub valid_from: Option<String>,
    pub valid_to: Option<String>,
    pub provenance_summary: String,
    pub supersedes_claim_id: Option<ClaimId>,
    pub verification_status: VerificationState,
    pub verification_basis: VerificationBasis,
    pub freshness_status: FreshnessStatus,
    pub produced_by_llm: bool,
}

/// Роль доказательства по отношению к утверждению (п. 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceRole {
    Supports,
    Contradicts,
    Mentions,
}

/// Способ установления связи между утверждением и фрагментом.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceLinkMethod {
    DeterministicInput,
    ExactQuoteMatch,
    ManualCurated,
}

/// 7. Сущность ClaimEvidence (связь Claim <-> SourceFragment).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimEvidence {
    pub evidence_id: EvidenceId,
    pub claim_id: ClaimId,
    pub fragment_id: FragmentId,
    pub role: EvidenceRole,
    pub method: EvidenceLinkMethod,
    #[serde(with = "jiff_timestamp_serde")]
    pub created_at: Timestamp,
}

/// Закрытый enum типов связей (п. 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationType {
    RelatedTo,
    DependsOn,
    SupportedBy,
    Contradicts,
    Supersedes,
    DecidedInProject,
    DescribesProcedure,
}

/// Тип узла в связи (не смешивать связи страниц со связями утверждений).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationEndpointKind {
    Page,
    Claim,
}

/// 8. Сущность Relation (направленная или нормализованная симметричная связь).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relation {
    pub relation_id: RelationId,
    pub relation_type: RelationType,
    pub source_kind: RelationEndpointKind,
    pub source_id: Uuid,
    pub target_kind: RelationEndpointKind,
    pub target_id: Uuid,
    #[serde(with = "jiff_timestamp_serde")]
    pub created_at: Timestamp,
}

/// Девять стадий возобновляемого конвейера компиляции Wiki (п. 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(u8)]
pub enum PipelineStage {
    Stage1ReceiveSource = 1,
    Stage2SnapshotHashDedup = 2,
    Stage3FindAffectedPages = 3,
    Stage4ExtractCandidateClaims = 4,
    Stage5AnalyzeContradictionsAndFreshness = 5,
    Stage6PrepareStagedPatch = 6,
    Stage7VerifyLinksProvenanceSchema = 7,
    Stage8CommitAcceptedRevision = 8,
    Stage9IndexesAndOutboxPublish = 9,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompilationJobStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
    ConflictBlocked,
}

/// 9. Сущность CompilationJob.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompilationJob {
    pub job_id: CompilationJobId,
    pub idempotency_key: String,
    pub status: CompilationJobStatus,
    pub current_stage: PipelineStage,
    pub source_snapshot_id: Option<SnapshotId>,
    pub error_message: Option<String>,
    #[serde(with = "jiff_timestamp_serde")]
    pub created_at: Timestamp,
    #[serde(with = "jiff_timestamp_serde")]
    pub updated_at: Timestamp,
}

/// 10. Сущность CompilationCheckpoint (состояние завершённого шага конвейера).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompilationCheckpoint {
    pub checkpoint_id: CheckpointId,
    pub job_id: CompilationJobId,
    pub stage: PipelineStage,
    pub step_idempotency_key: String,
    pub input_versions_json: String,
    pub stage_output_json: String,
    #[serde(with = "jiff_timestamp_serde")]
    pub completed_at: Timestamp,
}

/// 11. Сущность SummaryDependency (зависимость материализованной сводки от конкретной ревизии страницы).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryDependency {
    pub dependency_id: SummaryDependencyId,
    pub summary_page_id: PageId,
    pub summary_revision_number: u64,
    pub source_page_id: PageId,
    pub required_source_revision_number: u64,
    pub is_stale: bool,
    #[serde(with = "jiff_timestamp_serde")]
    pub updated_at: Timestamp,
}

/// 12. Сущность MarkdownImport (журнал импорта ручных правок Markdown; логика импорта — часть 2B).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownImport {
    pub import_id: MarkdownImportId,
    pub page_id: PageId,
    pub file_rel_path: String,
    pub observed_file_hash: String,
    pub base_revision_number: Option<u64>,
    pub candidate_revision_id: Option<RevisionId>,
    pub status: String,
    #[serde(with = "jiff_timestamp_serde")]
    pub imported_at: Timestamp,
}

/// 13. Сущность SyncConflict (конфликт базовой ревизии или конкурентной ручной правки на диске).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncConflict {
    pub conflict_id: SyncConflictId,
    pub page_id: PageId,
    pub expected_base_revision: u64,
    pub actual_db_revision: u64,
    pub local_disk_hash: Option<String>,
    pub conflict_reason: String,
    pub competing_markdown: String,
    pub resolved: bool,
    #[serde(with = "jiff_timestamp_serde")]
    pub created_at: Timestamp,
}

/// Детерминированный вход для создания/обновления утверждения в части 2A (без вызова LLM).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeterministicClaimSpec {
    pub text: String,
    pub subject: String,
    pub scope: String,
    pub fragment_quote: String,
    pub evidence_role: EvidenceRole,
    pub verification_status: VerificationState,
    pub verification_rationale: Option<String>,
    pub is_owner_preference_or_decision: bool,
    pub valid_from: Option<String>,
    pub valid_to: Option<String>,
    pub supersedes_claim_id: Option<ClaimId>,
    pub produced_by_llm: bool,
}

/// Детерминированный вход для конвейера части 2A.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeterministicIngestInput {
    pub idempotency_key: String,
    pub source_kind: SourceKind,
    pub origin_uri: String,
    pub raw_content: String,
    pub published_at: Option<String>,
    pub updated_at: Option<String>,
    pub parser_version: String,
    pub privacy: PrivacyClassification,
    pub explicit_user_consent: bool,
    pub target_page_id: Option<PageId>,
    pub target_page_slug: String,
    pub target_page_title: String,
    pub target_page_aliases: Vec<String>,
    pub is_summary_page: bool,
    pub expected_base_revision: Option<u64>,
    pub new_markdown_body: String,
    pub claims: Vec<DeterministicClaimSpec>,
    pub relations: Vec<(RelationType, RelationEndpointKind, Uuid, RelationEndpointKind, Uuid)>,
}

/// Итог работы конвейера компиляции Wiki (2A и 2B).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineOutcome {
    pub job_id: CompilationJobId,
    pub snapshot_id: SnapshotId,
    pub deduplicated_snapshot: bool,
    pub affected_pages: Vec<PageId>,
    pub committed_page_id: Option<PageId>,
    pub committed_revision_id: Option<RevisionId>,
    pub committed_revision_number: Option<u64>,
    pub invalidated_summary_pages: Vec<PageId>,
    pub conflict: Option<SyncConflict>,
    pub exported_to_disk: bool,
}

// ────────────────────────────────────────────────────────
// ТИПЫ ЧАСТИ 2B: LLM-ИЗВЛЕЧЕНИЕ, ИМПОРТ MARKDOWN, СВОДКИ
// ────────────────────────────────────────────────────────

/// Метрики качества фоновых LLM-шагов на фикстурах и в работе (п. «LLM-извлечение для 9B-модели»).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmStepMetrics {
    pub total_llm_calls: u32,
    pub valid_json_first_try: u32,
    pub repaired_json_count: u32,
    pub failed_json_count: u32,
    pub total_quotes_checked: u32,
    pub exact_substring_quotes_passed: u32,
    pub elapsed_ms: u64,
}

impl LlmStepMetrics {
    pub fn valid_json_ratio(&self) -> f64 {
        if self.total_llm_calls == 0 {
            1.0
        } else {
            (self.valid_json_first_try + self.repaired_json_count) as f64
                / self.total_llm_calls as f64
        }
    }

    pub fn exact_quote_ratio(&self) -> f64 {
        if self.total_quotes_checked == 0 {
            1.0
        } else {
            self.exact_substring_quotes_passed as f64 / self.total_quotes_checked as f64
        }
    }
}

/// Вход для полного 9-стадийного конвейера с фоновым LLM-извлечением (часть 2B).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmIngestInput {
    pub idempotency_key: String,
    pub source_kind: SourceKind,
    pub origin_uri: String,
    pub raw_content: String,
    pub published_at: Option<String>,
    pub updated_at: Option<String>,
    pub parser_version: String,
    pub privacy: PrivacyClassification,
    pub explicit_user_consent: bool,
    pub target_page_id: Option<PageId>,
    pub target_page_slug: String,
    pub target_page_title: String,
    pub target_page_aliases: Vec<String>,
    pub expected_base_revision: Option<u64>,
    /// Является ли источник прямым заявлением владельца о его личном предпочтении или проектном решении.
    pub is_owner_preference_or_decision: bool,
}

/// Отношение нового утверждения к существующему при бинарной проверке пары (стадия 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PairRelationVerdict {
    Supports,
    Contradicts,
    Unrelated,
}

/// Проверенный результат бинарного сравнения пары утверждений (стадия 5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedPairComparison {
    pub candidate_claim_index: usize,
    pub existing_claim_id: ClaimId,
    pub verdict: PairRelationVerdict,
    pub exact_quote: String,
    pub supersedes_existing: bool,
}

/// Подготовленный патч страницы на стадии 6.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedPagePatch {
    pub target_page_slug: String,
    pub target_page_title: String,
    pub updated_markdown_body: String,
    pub summary_note: String,
}

/// Результат импорта одного Markdown-файла из `data/wiki/` (п. 6, импорт).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarkdownFileImportStatus {
    /// Файл совпадает с собственным последним экспортом — пропуск.
    SkippedOwnExport,
    /// Файл переименован на диске без изменения содержимого; `markdown_rel_path` обновлён, `page_id` сохранён.
    RenamedInPlace {
        page_id: PageId,
        old_rel_path: String,
        new_rel_path: String,
    },
    /// Ручная правка принята: создана кандидатная и принятая ревизия.
    ImportedManualEdit {
        import_id: MarkdownImportId,
        page_id: PageId,
        candidate_revision_id: RevisionId,
        committed_revision_number: u64,
    },
    /// Конкурентная ручная правка на устаревшей базе — записан `SyncConflict` с diff, знания не затёрты.
    ConflictRecorded {
        import_id: MarkdownImportId,
        page_id: PageId,
        conflict_id: SyncConflictId,
        unified_diff: String,
    },
}

/// Сводный отчёт периодического сканирования каталога `data/wiki/`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownScanReport {
    pub scanned_files: usize,
    pub skipped_own_exports: usize,
    pub renamed_pages: Vec<(PageId, String, String)>,
    pub imported_revisions: Vec<(PageId, RevisionId)>,
    pub conflicts: Vec<SyncConflictId>,
    /// Страницы, чьи `.md`-проекции отсутствуют на диске (знания в SQLite сохранены).
    pub missing_projection_pages: Vec<PageId>,
}

/// Спецификация создания материализованной страницы-сводки (п. 7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummarySpec {
    pub summary_page_id: Option<PageId>,
    pub summary_slug: String,
    pub summary_title: String,
    pub source_page_ids: Vec<PageId>,
    pub custom_markdown_body: Option<String>,
}

/// Представление сводки при чтении с явной маркировкой устаревания (п. 7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryReadView {
    pub page: Page,
    pub revision: PageRevision,
    /// Если `true`, сводка устарела и НЕ может выдаваться как гарантированно актуальная без пометки.
    pub is_stale: bool,
    pub stale_source_pages: Vec<PageId>,
    pub marked_markdown_body: String,
}

/// Отчёт о фоновой пересборке устаревших сводок.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryRebuildReport {
    pub rebuilt_summary_pages: Vec<(PageId, u64)>,
    pub skipped_up_to_date: usize,
}