// tests/stage8_stt_pipeline_and_replay_tests.rs
//! Интеграционные и регрессионные тесты Этапа 8:
//! `StreamingRecognizer` / `OfflineRecognizer`, `StatefulResampler16kTo8k` (антиалиасинг, flush/reset),
//! автомат `VoiceSessionPipeline` (отображение `Endpointing`/`Submitted` на канонические `VoiceState`),
//! гейтинг `PartialTranscript` и `SpeculativeContextTracker`, нормализация (отрицания, числа, имена,
//! «как пишется слово Джарвис»), «Джарвис, стоп» без обращения к LLM и детерминированный WAV replay.

use std::f32::consts::PI;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::stream;
use hound::{SampleFormat, WavSpec, WavWriter};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use jarvis::config::AppConfig;
use jarvis::core::cpu_pool::CpuPool;
use jarvis::core::events::{UiEvent, VoiceState};
use jarvis::core::request::{Channel, RequestState, UserId, VoiceSessionId};
use jarvis::core::CoreHandle;
use jarvis::error::LlmError;
use jarvis::llm::protocol::{FinishReason, LlmEvent, LlmRequest};
use jarvis::llm::scheduler::{LlmScheduler, SlotProfile};
use jarvis::llm::{LlmBackend, LlmEventStream};
use jarvis::storage::db::StorageDb;
use jarvis::voice::audio_io::{AudioInputSource, InMemoryAudioInputSource, WavFileInputSource};
use jarvis::voice::dsp::{StatefulResampler16kTo8k, TONE_SAMPLE_RATE};
use jarvis::voice::history::AudioHistory;
use jarvis::voice::matcher::WakeLexiconConfig;
use jarvis::voice::metrics::WakeRuntimeMetrics;
use jarvis::voice::normalizer::{
    NormalizationWarning, NormalizedUtteranceKind, VoiceTranscriptNormalizer,
};
use jarvis::voice::pipeline::{
    InternalCaptureSubstate, SpeculativeContextTracker, VoiceSessionConfig,
    VoiceSessionExitOutcome, VoiceSessionPipeline,
};
use jarvis::voice::stt::{
    GigaAmOfflineRecognizer, OfflineRecognizer, PartialTranscriptEvent, ScriptedOfflineRecognizer,
    ScriptedStreamingRecognizer, SttBackendAvailability, SttConfig, StreamingRecognizer,
    ToneStreamingRecognizer,
};
use jarvis::voice::vad::EnergyGateVad;
use jarvis::voice::wake::{AsrTextWake, ScriptedWakeAsr, WakeConfig, WakeMode, WakePipeline};
use jarvis::voice::{INTERNAL_SAMPLE_RATE, VAD_FRAME_SAMPLES};

struct CountingMockLlmBackend {
    calls: Arc<AtomicUsize>,
    delay_ms: u64,
}

impl LlmBackend for CountingMockLlmBackend {
    fn stream(
        &self,
        _request: LlmRequest,
        cancel_token: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send>> {
        let calls = Arc::clone(&self.calls);
        let delay_ms = self.delay_ms;
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            if delay_ms > 0 {
                tokio::select! {
                    _ = cancel_token.cancelled() => return Err(LlmError::Cancelled),
                    _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
                }
            }
            let events = vec![
                Ok(LlmEvent::ContentDelta("Завтра солнечно, плюс 18.".to_string())),
                Ok(LlmEvent::Finished {
                    reason: FinishReason::Stop,
                    tool_calls: Vec::new(),
                }),
            ];
            Ok(Box::pin(stream::iter(events)) as LlmEventStream)
        })
    }
}

fn build_test_core(llm_delay_ms: u64) -> (CoreHandle, Arc<AtomicUsize>, tempfile::TempDir) {
    let dir = tempdir().expect("tempdir");
    let mut app_cfg = AppConfig::load(None, None).expect("load default config").app;
    app_cfg.storage.db_path = dir.path().join("stage8_test.sqlite");

    let storage = StorageDb::open(app_cfg.storage).expect("open storage");
    let limits = app_cfg.limits;
    let calls = Arc::new(AtomicUsize::new(0));
    let backend = Arc::new(CountingMockLlmBackend {
        calls: Arc::clone(&calls),
        delay_ms: llm_delay_ms,
    });
    let scheduler = Arc::new(LlmScheduler::new(backend, &limits, SlotProfile::ProfileA));
    let cpu_pool = CpuPool::new(app_cfg.cpu_pool).expect("cpu pool");
    let core = CoreHandle::new(
        scheduler,
        storage,
        cpu_pool,
        limits,
        Duration::from_secs(10),
    );
    (core, calls, dir)
}

fn synth_sine_wave(freq_hz: f32, sample_rate: u32, num_samples: usize, amp: f32) -> Vec<f32> {
    (0..num_samples)
        .map(|i| {
            let t = (i as f32) / (sample_rate as f32);
            (2.0 * PI * freq_hz * t).sin() * amp
        })
        .collect()
}

fn rms_energy(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|s| s * s).sum();
    (sum_sq / (samples.len() as f32)).sqrt()
}

#[test]
fn test_disabled_stt_backends_report_clear_diagnostics_instead_of_fake_stub() {
    let cfg = SttConfig::default();
    let lexicon = WakeLexiconConfig::default();

    let mut tone =
        ToneStreamingRecognizer::from_manifest_or_disabled(&cfg, None, lexicon.clone()).unwrap();
    assert!(!tone.availability().is_ready());
    match tone.availability() {
        SttBackendAvailability::Disabled { model_key, reason } => {
            assert_eq!(model_key, "tone_ctc_ru_8k");
            assert!(reason.contains("Disabled"));
        }
        other => panic!("expected Disabled, got {other:?}"),
    }
    let err = tone
        .accept_audio_16k(VoiceSessionId::new_v7(), &[0.1; 512])
        .unwrap_err();
    assert!(err.to_string().contains("Disabled"));

    let mut giga = GigaAmOfflineRecognizer::from_manifest_or_disabled(&cfg, None, lexicon);
    assert!(!giga.availability().is_ready());
    let off_err = giga
        .recognize(
            &[0.1; 1600],
            jarvis::voice::SttFinalizationReason::EndPauseReached,
            true,
        )
        .unwrap_err();
    assert!(off_err.to_string().contains("Disabled"));
}

#[test]
fn test_resampler_16k_to_8k_antialiasing_and_flush_reset() {
    let mut resampler = StatefulResampler16kTo8k::new(960).expect("resampler 16->8k");

    // 1. Тон 1000 Гц (в полосе пропускания < 4000 Гц): должен пройти с сохранением энергии
    let tone_1khz_16k = synth_sine_wave(1_000.0, INTERNAL_SAMPLE_RATE, 16_000, 0.8);
    let mut out_pass_8k = Vec::new();
    resampler
        .process_16k_into(&tone_1khz_16k, &mut out_pass_8k)
        .unwrap();
    resampler.flush_into(&mut out_pass_8k).unwrap();

    // Ожидаем ~8000 отсчётов @ 8 кГц на 1 секунду входа
    assert!(
        (7_800..=8_200).contains(&out_pass_8k.len()),
        "unexpected 8k output len: {}",
        out_pass_8k.len()
    );
    let pass_rms = rms_energy(&out_pass_8k[500..out_pass_8k.len() - 500]);
    assert!(
        pass_rms > 0.45,
        "1 kHz passband signal should retain energy, got rms={pass_rms}"
    );

    resampler.reset();
    assert_eq!(resampler.pending_16k_samples(), 0);

    // 2. Тон 6000 Гц (выше частоты Найквиста 4000 Гц для 8 кГц):
    // антиалиасинговый фильтр должен подавить его, чтобы он не завернулся в 2000 Гц
    let tone_6khz_16k = synth_sine_wave(6_000.0, INTERNAL_SAMPLE_RATE, 16_000, 0.8);
    let mut out_stop_8k = Vec::new();
    resampler
        .process_16k_into(&tone_6khz_16k, &mut out_stop_8k)
        .unwrap();
    resampler.flush_into(&mut out_stop_8k).unwrap();

    let stop_rms = rms_energy(&out_stop_8k[500..out_stop_8k.len() - 500]);
    assert!(
        stop_rms < 0.05,
        "6 kHz stopband signal must be attenuated by anti-aliasing filter, got rms={stop_rms}"
    );
    assert_eq!(TONE_SAMPLE_RATE, 8_000);
}

#[test]
fn test_normalizer_preserves_mid_sentence_jarvis_negations_numbers_and_names() {
    let normalizer = VoiceTranscriptNormalizer::new(WakeLexiconConfig::default());

    // 1. Удаление wake-слова при подтверждённой начальной активации
    let n1 = normalizer.normalize("Джарвис, поставь будильник на 7:30 утра", true);
    assert!(n1.leading_wake_stripped);
    assert_eq!(n1.raw_text, "Джарвис, поставь будильник на 7:30 утра");
    assert_eq!(n1.normalized_text, "поставь будильник на 7:30 утра");
    assert_eq!(n1.kind, NormalizedUtteranceKind::UserQuery);

    // 2. Фраза «как пишется слово Джарвис» НЕ теряет нужное слово (п. 6 `8.md`)
    let n2 = normalizer.normalize("как пишется слово Джарвис", true);
    assert!(!n2.leading_wake_stripped);
    assert_eq!(n2.normalized_text, "как пишется слово Джарвис");

    let n2_with_wake = normalizer.normalize("Джарвис, как пишется слово Джарвис", true);
    assert!(n2_with_wake.leading_wake_stripped);
    assert_eq!(n2_with_wake.normalized_text, "как пишется слово Джарвис");

    // 3. Отрицания («нет, не ...»), имена, числа и даты сохраняются без искажений (п. 6–7 `8.md`)
    let raw_complex =
        "Джарвис напиши Алексею Смирнову что встреча не 14 ноября, нет, не в 15:00, а 16 ноября в 18:45";
    let n3 = normalizer.normalize(raw_complex, true);
    assert_eq!(
        n3.normalized_text,
        "напиши Алексею Смирнову что встреча не 14 ноября, нет, не в 15:00, а 16 ноября в 18:45"
    );
    assert!(n3
        .warnings
        .iter()
        .any(|w| matches!(w, NormalizationWarning::ContainsSelfCorrectionOrNegation { .. })));

    // 4. Неоднозначный адресат («отправь ему») помечается предупреждением вместо догадки
    let n4 = normalizer.normalize("Джарвис отправь ему отчёт", true);
    assert!(n4
        .warnings
        .iter()
        .any(|w| matches!(w, NormalizationWarning::AmbiguousParameterNeedsClarification { .. })));

    // 5. Команда отмены («Джарвис, стоп»)
    let n5 = normalizer.normalize("Джарвис, стоп", true);
    assert_eq!(
        n5.kind,
        NormalizedUtteranceKind::ControlCancelCommand {
            matched_word: "стоп".to_string()
        }
    );
}

#[test]
fn test_internal_substates_mapping_and_speaking_queue_protection() {
    // Endpointing -> CapturingQuery, Submitted -> Thinking
    assert_eq!(
        InternalCaptureSubstate::Endpointing.to_public_voice_state(false, false),
        VoiceState::CapturingQuery
    );
    assert_eq!(
        InternalCaptureSubstate::Submitted.to_public_voice_state(true, false),
        VoiceState::Thinking
    );
    // ReadyForNextWake НЕ сбрасывает Thinking или Speaking в Standby (п. 4 `8.md`)
    assert_eq!(
        InternalCaptureSubstate::ReadyForNextWake.to_public_voice_state(true, false),
        VoiceState::Thinking
    );
    assert_eq!(
        InternalCaptureSubstate::ReadyForNextWake.to_public_voice_state(false, true),
        VoiceState::Speaking
    );
    assert_eq!(
        InternalCaptureSubstate::ReadyForNextWake.to_public_voice_state(false, false),
        VoiceState::Standby
    );
}

#[test]
fn test_speculative_context_tracker_discards_stale_results_on_major_partial_revision() {
    let mut tracker = SpeculativeContextTracker::new();
    let session = VoiceSessionId::new_v7();

    tracker.on_post_wake_partial(&PartialTranscriptEvent {
        voice_session: session,
        revision: 1,
        partial_text: "погода в москве".to_string(),
        stability_estimate_permille: 800,
    });
    assert_eq!(tracker.invalidated_count(), 0);
    assert!(tracker
        .current()
        .unwrap()
        .candidate_keywords
        .contains(&"москве".to_string()));

    // Расширение той же фразы — не сбрасывает счётчик инвалидации
    tracker.on_post_wake_partial(&PartialTranscriptEvent {
        voice_session: session,
        revision: 2,
        partial_text: "погода в москве на завтра".to_string(),
        stability_estimate_permille: 880,
    });
    assert_eq!(tracker.invalidated_count(), 0);

    // Полный пересмотр гипотезы ASR — старый speculative результат отбрасывается (п. 5 `8.md`)
    tracker.on_post_wake_partial(&PartialTranscriptEvent {
        voice_session: session,
        revision: 3,
        partial_text: "открой заметки про rust и sqlite".to_string(),
        stability_estimate_permille: 920,
    });
    assert_eq!(tracker.invalidated_count(), 1);
    assert!(tracker
        .current()
        .unwrap()
        .candidate_keywords
        .contains(&"sqlite".to_string()));
}

#[tokio::test]
async fn test_single_utterance_wake_and_query_creates_exactly_one_request_and_gates_partials() {
    let (core, llm_calls, _dir) = build_test_core(10);
    let owner = UserId::new_v7();
    let lexicon = WakeLexiconConfig::default();

    let mut wake_cfg = WakeConfig::default();
    wake_cfg.mode = WakeMode::AsrText;
    wake_cfg.end_of_query_silence_ms = 300;

    // До 6-го фрейма — обычная речь без wake («проверка микрофона раз два»), затем «Джарвис какая погода завтра»
    let call_idx = Arc::new(AtomicUsize::new(0));
    let call_idx_clone = Arc::clone(&call_idx);
    let asr_wake = AsrTextWake::new(
        Box::new(ScriptedWakeAsr::new_test_double(move |_samples| {
            let n = call_idx_clone.fetch_add(1, Ordering::SeqCst);
            if n < 3 {
                ("проверка микрофона раз два".to_string(), None)
            } else {
                ("Джарвис какая погода завтра".to_string(), None)
            }
        })),
        lexicon.clone(),
        0.95,
    )
    .unwrap();

    let metrics = Arc::new(WakeRuntimeMetrics::new());
    let wake_pipeline =
        WakePipeline::new(wake_cfg, owner, None, Some(asr_wake), metrics.clone()).unwrap();

    let streaming_stt = ScriptedStreamingRecognizer::new_test_double(
        lexicon.clone(),
        |step, _samples| match step {
            1 => Some("какая погода".to_string()),
            _ => Some("какая погода завтра".to_string()),
        },
    );
    let offline_stt = ScriptedOfflineRecognizer::new_test_double(lexicon.clone(), |_seg| {
        ("Джарвис, какая погода завтра".to_string(), Vec::new())
    });

    let mut session_cfg = VoiceSessionConfig::default();
    session_cfg.end_pause_ms = 300;
    session_cfg.min_speech_ms = 64;

    let history = AudioHistory::new(16_000 * 10, 8_000).unwrap();
    let mut pipeline = VoiceSessionPipeline::new(
        session_cfg,
        owner,
        None,
        history,
        wake_pipeline,
        Some(Box::new(streaming_stt)),
        Some(Box::new(offline_stt)),
        lexicon,
    )
    .unwrap();

    // Собираем тестовый сигнал:
    // 4 фрейма речи без wake -> 4 фрейма тишины -> 6 фреймов «Джарвис какая погода завтра» -> 12 фреймов тишины (end_pause)
    let speech_frame = vec![0.12f32; VAD_FRAME_SAMPLES];
    let silence_frame = vec![0.0f32; VAD_FRAME_SAMPLES];
    let mut all_samples = Vec::new();
    for _ in 0..4 {
        all_samples.extend_from_slice(&speech_frame);
    }
    for _ in 0..4 {
        all_samples.extend_from_slice(&silence_frame);
    }
    for _ in 0..6 {
        all_samples.extend_from_slice(&speech_frame);
    }
    for _ in 0..12 {
        all_samples.extend_from_slice(&silence_frame);
    }

    let mut source = InMemoryAudioInputSource::with_default_vad_frame("single_utterance", all_samples);
    assert!(source.is_test_double());
    let mut vad = EnergyGateVad::new_test_double(0.02, 1, 2);

    let reports = pipeline
        .replay_all_from_source(&mut source, &mut vad, Some(&core))
        .await
        .unwrap();

    // Проверяем:
    // 1. До WakeDetected НИ ОДНОГО PartialTranscript не было опубликовано (п. 5 `8.md`)
    let mut wake_seen = false;
    let mut partial_count_after_wake = 0usize;
    let mut submitted_requests = Vec::new();

    for rep in &reports {
        for ev in &rep.emitted_ui_events {
            match ev {
                UiEvent::WakeDetected { .. } => {
                    wake_seen = true;
                }
                UiEvent::PartialTranscript { text, .. } => {
                    assert!(
                        wake_seen,
                        "PartialTranscript '{text}' leaked before WakeConfirmed!"
                    );
                    assert!(!text.contains("проверка микрофона"));
                    partial_count_after_wake += 1;
                }
                _ => {}
            }
        }
        if let Some(VoiceSessionExitOutcome::SubmittedRequest {
            request_id,
            ref inbound,
            ..
        }) = rep.session_exit
        {
            submitted_requests.push((request_id, inbound.clone()));
        }
    }

    assert!(wake_seen, "WakeDetected must be emitted");
    assert!(partial_count_after_wake >= 1, "expected post-wake partial events");
    assert_eq!(
        submitted_requests.len(),
        1,
        "exactly one final Request must be submitted for one voice session"
    );
    let (_, inbound) = &submitted_requests[0];
    assert_eq!(inbound.channel, Channel::Voice);
    assert_eq!(inbound.text, "какая погода завтра");
    assert_eq!(
        inbound.raw_text.as_deref(),
        Some("Джарвис, какая погода завтра")
    );

    // После отправки Request внутренний подшаг ReadyForNextWake удерживает публичный Thinking (п. 4 `8.md`)
    assert_eq!(
        pipeline.internal_substate(),
        InternalCaptureSubstate::ReadyForNextWake
    );
    assert_eq!(pipeline.public_voice_state(), VoiceState::Thinking);

    // Проверяем также координацию с TTS Speaking -> кратковременное опустение очереди при активной генерации
    let evs1 = pipeline.update_downstream_lifecycle(
        false,
        true,  // генерация ещё идёт
        false, // очередь кратковременно опустела между фразами
        Some("Завтра солнечно".to_string()),
        30_000,
    );
    assert_eq!(pipeline.public_voice_state(), VoiceState::Speaking);
    assert!(evs1
        .iter()
        .any(|e| matches!(e, UiEvent::VoiceState { state: VoiceState::Speaking, .. })));

    // И только когда и генерация завершена, и очередь пуста -> возврат в Standby
    let evs2 = pipeline.update_downstream_lifecycle(false, false, false, None, 32_000);
    assert_eq!(pipeline.public_voice_state(), VoiceState::Standby);
    assert!(evs2
        .iter()
        .any(|e| matches!(e, UiEvent::VoiceState { state: VoiceState::Standby, .. })));

    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(llm_calls.load(Ordering::SeqCst), 1);
    let _ = core.shutdown().await;
}

#[tokio::test]
async fn test_jarvis_stop_cancels_active_response_without_calling_llm() {
    let (core, llm_calls, _dir) = build_test_core(2_000);
    let owner = UserId::new_v7();
    let lexicon = WakeLexiconConfig::default();

    // Запускаем долгий интерактивный запрос от того же владельца, чтобы проверить его отмену
    let active_handle = core
        .submit(jarvis::core::request::InboundMessage {
            channel: Channel::Voice,
            user: owner,
            session: None,
            text: "расскажи длинную лекцию".to_string(),
            raw_text: None,
            voice: None,
            received_at: jiff::Timestamp::now(),
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    let calls_before_stop = llm_calls.load(Ordering::SeqCst);

    // Теперь произносится голосовая команда «Джарвис, стоп»
    let mut wake_cfg = WakeConfig::default();
    wake_cfg.mode = WakeMode::AsrText;
    let asr_wake = AsrTextWake::new(
        Box::new(ScriptedWakeAsr::new_test_double(|_| {
            ("Джарвис, стоп".to_string(), None)
        })),
        lexicon.clone(),
        0.95,
    )
    .unwrap();
    let wake_pipeline = WakePipeline::new(
        wake_cfg,
        owner,
        None,
        Some(asr_wake),
        Arc::new(WakeRuntimeMetrics::new()),
    )
    .unwrap();

    let mut pipeline = VoiceSessionPipeline::new(
        VoiceSessionConfig::default(),
        owner,
        None,
        AudioHistory::new(16_000 * 5, 4_000).unwrap(),
        wake_pipeline,
        None,
        None,
        lexicon,
    )
    .unwrap();

    let mut samples = vec![0.15f32; VAD_FRAME_SAMPLES * 3];
    samples.extend_from_slice(&vec![0.0f32; VAD_FRAME_SAMPLES * 2]);
    let mut source = InMemoryAudioInputSource::with_default_vad_frame("jarvis_stop", samples);
    let mut vad = EnergyGateVad::new_test_double(0.02, 1, 2);

    let reports = pipeline
        .replay_all_from_source(&mut source, &mut vad, Some(&core))
        .await
        .unwrap();

    let saw_control_cancel = reports.iter().any(|r| {
        matches!(
            r.session_exit,
            Some(VoiceSessionExitOutcome::ControlCommand { .. })
        )
    });
    assert!(saw_control_cancel, "expected ControlCommand outcome for 'Джарвис, стоп'");

    // Сама команда «Джарвис, стоп» НЕ породила нового обращения к LLM!
    assert_eq!(llm_calls.load(Ordering::SeqCst), calls_before_stop);

    // А предыдущий активный запрос владельца был отменён через CoreHandle::cancel
    let outcome = tokio::time::timeout(Duration::from_secs(2), active_handle.rx)
        .await
        .expect("active request must finish after cancel")
        .expect("oneshot outcome");
    assert_eq!(outcome.final_state, RequestState::Cancelled);

    let _ = core.shutdown().await;
}

#[tokio::test]
async fn test_wav_file_input_source_deterministic_replay_and_followup_window() {
    let dir = tempdir().expect("tempdir");
    let wav_path = dir.path().join("replay_owner_sample.wav");

    // Записываем тестовый WAV 48 кГц stereo PCM16 (проверяем, что WavFileInputSource
    // сам сделает downmix + ресемплинг 48 -> 16 кГц mono)
    let spec = WavSpec {
        channels: 2,
        sample_rate: 48_000,
        bits_per_sample: 16,
        sample_format: SampleFormat::Int,
    };
    {
        let mut writer = WavWriter::create(&wav_path, spec).unwrap();
        // 0.3 с речи («Джарвис») + 0.25 с паузы (внутри followup_window_ms) + 0.4 с речи («открой список задач») + 0.5 с тишины
        let segments = [
            (0.30f32, 0.25f32),
            (0.25f32, 0.0f32),
            (0.40f32, 0.25f32),
            (0.50f32, 0.0f32),
        ];
        let mut sample_idx = 0usize;
        for (dur_sec, amp) in segments {
            let frames = ((48_000.0 * dur_sec) as usize).max(1);
            for _ in 0..frames {
                let t = (sample_idx as f32) / 48_000.0;
                let val = ((2.0 * PI * 440.0 * t).sin() * amp * 32767.0) as i16;
                writer.write_sample(val).unwrap();
                writer.write_sample(val).unwrap();
                sample_idx += 1;
            }
        }
        writer.finalize().unwrap();
    }

    let mut wav_source = WavFileInputSource::open_test_double(&wav_path, VAD_FRAME_SAMPLES).unwrap();
    assert!(wav_source.is_test_double());
    assert_eq!(wav_source.voice_meta().sample_rate, 48_000);
    assert_eq!(wav_source.voice_meta().channels, 2);
    assert!(wav_source.duration_secs() > 1.3);

    let owner = UserId::new_v7();
    let lexicon = WakeLexiconConfig::default();
    let mut wake_cfg = WakeConfig::default();
    wake_cfg.mode = WakeMode::AsrText;

    // Одиночное «Джарвис» без начального текста запроса -> переход в follow-up окно,
    // где пользователь после короткой паузы договаривает «открой список задач»
    let asr_wake = AsrTextWake::new(
        Box::new(ScriptedWakeAsr::new_test_double(|_| {
            ("Джарвис".to_string(), None)
        })),
        lexicon.clone(),
        0.95,
    )
    .unwrap();
    let wake_pipeline = WakePipeline::new(
        wake_cfg,
        owner,
        None,
        Some(asr_wake),
        Arc::new(WakeRuntimeMetrics::new()),
    )
    .unwrap();

    let offline_stt = ScriptedOfflineRecognizer::new_test_double(lexicon.clone(), |_seg| {
        ("открой список задач".to_string(), Vec::new())
    });

    let mut session_cfg = VoiceSessionConfig::default();
    session_cfg.followup_window_ms = 2_000;
    session_cfg.end_pause_ms = 300;
    session_cfg.min_speech_ms = 80;

    let mut pipeline = VoiceSessionPipeline::new(
        session_cfg,
        owner,
        None,
        AudioHistory::new(16_000 * 10, 8_000).unwrap(),
        wake_pipeline,
        None,
        Some(Box::new(offline_stt)),
        lexicon,
    )
    .unwrap();

    let mut vad = EnergyGateVad::new_test_double(0.02, 1, 2);
    let reports = pipeline
        .replay_all_from_source(&mut wav_source, &mut vad, None)
        .await
        .unwrap();

    let submitted = reports
        .iter()
        .find_map(|r| match &r.session_exit {
            Some(VoiceSessionExitOutcome::SubmittedRequest { inbound, .. }) => {
                Some(inbound.clone())
            }
            _ => None,
        })
        .expect("follow-up query after standalone 'Джарвис' must submit one InboundMessage");

    assert_eq!(submitted.text, "открой список задач");
    assert_eq!(submitted.channel, Channel::Voice);
}