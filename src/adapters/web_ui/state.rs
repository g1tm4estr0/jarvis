// src/adapters/web_ui/state.rs
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use jiff::Timestamp;
use tokio::sync::broadcast;

use crate::adapters::web_ui::protocol::{
    ApiStateResponse, UiActiveRequestDto, UiApprovalCardDto, UiJobSummaryDto,
    UiResponseSegmentDto, UiServiceStatusDto, UiSourceCitationDto, UiWakeIndicatorDto,
    WsEventEnvelope, WsEventPayload, UI_PROTOCOL_VERSION,
};
use crate::adapters::web_ui::security::UiSecurityConfig;
use crate::core::events::{UiEvent, VoiceState};
use crate::core::request::{OperationId, RequestId, UserId, VoiceSessionId};
use crate::core::CoreHandle;
use crate::security::approvals::ApprovalPreview;

#[derive(Debug, Clone)]
pub struct ServiceHealthSnapshot {
    pub llama_online: bool,
    pub llama_detail: String,
    pub searxng_online: bool,
    pub searxng_detail: String,
    pub telegram_online: bool,
    pub telegram_detail: String,
}

impl Default for ServiceHealthSnapshot {
    fn default() -> Self {
        Self {
            llama_online: true,
            llama_detail: "http://127.0.0.1:8080".to_string(),
            searxng_online: false,
            searxng_detail: "http://127.0.0.1:8888 (опционально)".to_string(),
            telegram_online: false,
            telegram_detail: "выключен в конфиге".to_string(),
        }
    }
}

struct MutableUiSnapshot {
    voice_state: VoiceState,
    voice_state_updated_at: String,
    wake_active_session: Option<VoiceSessionId>,
    last_wake: Option<UiWakeIndicatorDto>,
    partial_transcript: Option<String>,
    training_mode_active: bool,
    active_request: Option<UiActiveRequestDto>,
    request_user_texts: HashMap<RequestId, String>,
    request_sources: HashMap<RequestId, Vec<UiSourceCitationDto>>,
    pending_approvals: BTreeMap<String, (OperationId, UiApprovalCardDto)>,
    jobs: Vec<UiJobSummaryDto>,
    service_health: ServiceHealthSnapshot,
}

pub struct WebUiRuntimeState {
    core: CoreHandle,
    security: UiSecurityConfig,
    owner_user_id: UserId,
    static_dir: PathBuf,
    max_body_bytes: usize,
    seq: AtomicU64,
    inner: StdMutex<MutableUiSnapshot>,
    ws_tx: broadcast::Sender<WsEventEnvelope>,
}

impl WebUiRuntimeState {
    pub fn new(
        core: CoreHandle,
        security: UiSecurityConfig,
        owner_user_id: UserId,
        static_dir: PathBuf,
        max_body_bytes: usize,
        ws_capacity: usize,
    ) -> Arc<Self> {
        let (ws_tx, _) = broadcast::channel(ws_capacity.max(32));
        let now_str = Timestamp::now().to_string();
        let state = Arc::new(Self {
            core: core.clone(),
            security,
            owner_user_id,
            static_dir,
            max_body_bytes,
            seq: AtomicU64::new(0),
            inner: StdMutex::new(MutableUiSnapshot {
                voice_state: VoiceState::Standby,
                voice_state_updated_at: now_str,
                wake_active_session: None,
                last_wake: None,
                partial_transcript: None,
                training_mode_active: false,
                active_request: None,
                request_user_texts: HashMap::new(),
                request_sources: HashMap::new(),
                pending_approvals: BTreeMap::new(),
                jobs: Vec::new(),
                service_health: ServiceHealthSnapshot::default(),
            }),
            ws_tx,
        });

        let mut core_rx = core.subscribe();
        let weak_state = Arc::downgrade(&state);
        tokio::spawn(async move {
            loop {
                match core_rx.recv().await {
                    Ok(ev) => {
                        if let Some(st) = weak_state.upgrade() {
                            let _ = st.ingest_ui_event(ev);
                        } else {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        state
    }

    pub fn core(&self) -> &CoreHandle {
        &self.core
    }

    pub fn security(&self) -> &UiSecurityConfig {
        &self.security
    }

    pub fn owner_user_id(&self) -> UserId {
        self.owner_user_id
    }

    pub fn static_dir(&self) -> &PathBuf {
        &self.static_dir
    }

    pub fn max_body_bytes(&self) -> usize {
        self.max_body_bytes
    }

    pub fn current_seq(&self) -> u64 {
        self.seq.load(Ordering::SeqCst)
    }

    pub fn subscribe_ws(&self) -> broadcast::Receiver<WsEventEnvelope> {
        self.ws_tx.subscribe()
    }

    pub fn record_outbound_user_message(&self, request_id: RequestId, text: String) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.request_user_texts.insert(request_id, text.clone());
        if let Some(active) = &mut guard.active_request {
            if active.request_id == request_id.to_string() {
                active.user_text = Some(text);
            }
        }
    }

    pub fn attach_sources_to_request(
        &self,
        request_id: RequestId,
        sources: Vec<UiSourceCitationDto>,
    ) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.request_sources.insert(request_id, sources.clone());
        if let Some(active) = &mut guard.active_request {
            if active.request_id == request_id.to_string() {
                active.sources = sources;
            }
        }
    }

    pub fn remove_pending_approval(&self, operation_id: OperationId) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.pending_approvals.remove(&operation_id.to_string());
    }

    pub fn set_service_health(&self, health: ServiceHealthSnapshot) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.service_health = health;
    }

    pub fn set_jobs_snapshot(&self, jobs: Vec<UiJobSummaryDto>) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.jobs = jobs;
    }

    /// Переключает режим `Training` (п. 4 `6.5.md` — единственное место, где запись голоса запускается кнопкой).
    pub fn set_training_mode(&self, active: bool) -> WsEventEnvelope {
        let now = Timestamp::now();
        let next_state = if active {
            VoiceState::Training
        } else {
            VoiceState::Standby
        };
        let ev = UiEvent::VoiceState {
            state: next_state,
            at: now,
        };
        self.ingest_ui_event(ev).expect("VoiceState event is never filtered")
    }

    /// Обрабатывает событие `UiEvent`, обновляет снимок и публикует пакет `WsEventEnvelope` с монотонным `seq`.
    /// Для `PartialTranscript` до wake возвращает `None` (п. 4 `6.5.md`).
    pub fn ingest_ui_event(&self, event: UiEvent) -> Option<WsEventEnvelope> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let mut approval_card_for_ws: Option<UiApprovalCardDto> = None;
        let mut custom_segment_dto: Option<UiResponseSegmentDto> = None;

        match &event {
            UiEvent::VoiceState { state, at } => {
                guard.voice_state = *state;
                guard.voice_state_updated_at = at.to_string();
                guard.training_mode_active = *state == VoiceState::Training;
                if matches!(
                    state,
                    VoiceState::Disabled
                        | VoiceState::Standby
                        | VoiceState::SpeechDetected
                        | VoiceState::WakeScanning
                        | VoiceState::DeviceError
                ) {
                    guard.wake_active_session = None;
                    guard.partial_transcript = None;
                }
            }
            UiEvent::WakeDetected {
                voice_session,
                source,
            } => {
                guard.wake_active_session = Some(*voice_session);
                guard.last_wake = Some(UiWakeIndicatorDto {
                    voice_session: voice_session.to_string(),
                    source: format!("{source:?}"),
                    detected_at: Timestamp::now().to_string(),
                });
            }
            UiEvent::PartialTranscript {
                voice_session,
                text,
                ..
            } => {
                let wake_confirmed = guard.wake_active_session == Some(*voice_session)
                    || matches!(
                        guard.voice_state,
                        VoiceState::WakeConfirmed
                            | VoiceState::CapturingQuery
                            | VoiceState::Finalizing
                    );
                if !wake_confirmed {
                    return None;
                }
                guard.partial_transcript = Some(text.clone());
            }
            UiEvent::RequestAccepted { request, channel } => {
                let user_text = guard.request_user_texts.get(request).cloned();
                let sources = guard
                    .request_sources
                    .get(request)
                    .cloned()
                    .unwrap_or_default();
                guard.active_request = Some(UiActiveRequestDto {
                    request_id: request.to_string(),
                    channel: channel.as_str().to_string(),
                    state: "queued".to_string(),
                    user_text,
                    accumulated_response: String::new(),
                    verification_state: None,
                    speech_policy: None,
                    sources,
                });
            }
            UiEvent::RequestState { request, state } => {
                if state.is_terminal() {
                    if guard
                        .active_request
                        .as_ref()
                        .map(|a| a.request_id == request.to_string())
                        .unwrap_or(false)
                    {
                        guard.active_request = None;
                    }
                } else if let Some(active) = &mut guard.active_request {
                    if active.request_id == request.to_string() {
                        active.state = state.as_str().to_string();
                    }
                } else {
                    guard.active_request = Some(UiActiveRequestDto {
                        request_id: request.to_string(),
                        channel: "web_ui".to_string(),
                        state: state.as_str().to_string(),
                        user_text: guard.request_user_texts.get(request).cloned(),
                        accumulated_response: String::new(),
                        verification_state: None,
                        speech_policy: None,
                        sources: guard
                            .request_sources
                            .get(request)
                            .cloned()
                            .unwrap_or_default(),
                    });
                }
            }
            UiEvent::ResponseSegment(seg) => {
                let sources = guard
                    .request_sources
                    .get(&seg.request)
                    .cloned()
                    .unwrap_or_default();
                let mut dto = UiResponseSegmentDto::from(seg);
                dto.sources = sources.clone();
                if let Some(active) = &mut guard.active_request {
                    if active.request_id == seg.request.to_string() {
                        if !active.accumulated_response.is_empty() {
                            active.accumulated_response.push(' ');
                        }
                        active.accumulated_response.push_str(&seg.text);
                        active.verification_state = Some(seg.verification_state);
                        active.speech_policy = Some(seg.speech_policy);
                        if !sources.is_empty() {
                            active.sources = sources;
                        }
                    }
                }
                custom_segment_dto = Some(dto);
            }
            UiEvent::ApprovalRequested { operation, summary } => {
                let card = if let Some(payload) =
                    self.core.approval_manager().get_pending_payload(*operation)
                {
                    UiApprovalCardDto::from_payload(&payload, summary.clone())
                } else {
                    UiApprovalCardDto {
                        operation_id: operation.to_string(),
                        tool_id: "pending_operation".to_string(),
                        tool_version: "1.0.0".to_string(),
                        summary: summary.clone(),
                        preview: ApprovalPreview {
                            effect_summary: summary.clone(),
                            ..ApprovalPreview::default()
                        },
                        nonce: String::new(),
                        expires_at: Timestamp::now().to_string(),
                    }
                };
                guard
                    .pending_approvals
                    .insert(operation.to_string(), (*operation, card.clone()));
                approval_card_for_ws = Some(card);
            }
            UiEvent::OperationResult { operation, .. } => {
                guard.pending_approvals.remove(&operation.to_string());
            }
            UiEvent::System { .. } => {}
        }

        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let payload = if let Some(seg_dto) = custom_segment_dto {
            WsEventPayload::ResponseSegment(seg_dto)
        } else {
            WsEventPayload::from_ui_event(&event, approval_card_for_ws)
        };
        let envelope = WsEventEnvelope::new(seq, payload);
        let _ = self.ws_tx.send(envelope.clone());
        Some(envelope)
    }

    pub fn snapshot_state(&self) -> ApiStateResponse {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // Синхронизируем карточки с ApprovalManager, если у них есть реальный nonce
        guard.pending_approvals.retain(|_, (op_id, card)| {
            if card.nonce.is_empty() {
                true
            } else {
                self.core
                    .approval_manager()
                    .get_pending_payload(*op_id)
                    .is_some()
            }
        });

        let pending_approvals = guard
            .pending_approvals
            .values()
            .map(|(_, card)| card.clone())
            .collect();

        let services = vec![
            UiServiceStatusDto {
                name: "llama-server".to_string(),
                online: guard.service_health.llama_online,
                detail: guard.service_health.llama_detail.clone(),
            },
            UiServiceStatusDto {
                name: "SearXNG".to_string(),
                online: guard.service_health.searxng_online,
                detail: guard.service_health.searxng_detail.clone(),
            },
            UiServiceStatusDto {
                name: "Telegram".to_string(),
                online: guard.service_health.telegram_online,
                detail: guard.service_health.telegram_detail.clone(),
            },
        ];

        ApiStateResponse {
            v: UI_PROTOCOL_VERSION,
            seq: self.seq.load(Ordering::SeqCst),
            voice_state: format!("{:?}", guard.voice_state),
            voice_state_updated_at: guard.voice_state_updated_at.clone(),
            last_wake: guard.last_wake.clone(),
            partial_transcript: guard.partial_transcript.clone(),
            training_mode_active: guard.training_mode_active,
            active_request: guard.active_request.clone(),
            pending_approvals,
            jobs: guard.jobs.clone(),
            services,
        }
    }
}