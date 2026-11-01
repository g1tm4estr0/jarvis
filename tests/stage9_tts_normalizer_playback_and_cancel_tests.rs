// tests/stage9_tts_normalizer_playback_and_cancel_tests.rs
//! Интеграционные и регрессионные тесты Этапа 9 (`9.md`):
//! 1. Input contract: только `ResponseSegment` после gate; разорванные reasoning markers и tool calls никогда не озвучиваются.
//! 2. Verifier / Gate (N13): несуществующий `source_id` или непроверенный `VerifyBeforeSpeak` не попадает в TTS.
//! 3. StatefulSentenceSplitter: сокращения, десятичные числа, версии, URL, инициалы, код, скобки и лимит длины.
//! 4. TtsTextNormalizer: «8 кГц» -> «восемь килогерц», даты, время, сохранность коротких латинских подстрок внутри слов,
//!    жёсткий запрет произнесения слова «Джарвис» (Приложение А).
//! 5. TtsAudioCache: ключ кэша и метаданные формата; смена голоса или версии словаря не использует старый кэш.
//! 6. Cancellation и старый generation (N5): отмена посреди синтеза, очистка очередей, отбрасывание late chunks,
//!    фиксация `logical_stop_latency_ms` и `audible_stop_latency_ms`.
//! 7. Output-device failure: сбой аудиоустройства переводит ответ в текстовый режим без паники.
//! 8. Связка с `VoiceSessionPipeline` и `EchoTextFilter`: удержание `VoiceState::Speaking` между предложениями
//!    и фильтрация эха текущей фразы TTS.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use jarvis::core::events::{UiEvent, VoiceState};
use jarvis::core::request::{GenerationId, RequestId, UserId};
use jarvis::skills::gate::{PublicationGate, ResponsePolicy};
use jarvis::skills::types::{ResponseSegment, SpeechPolicy, VerificationState};
use jarvis::skills::verifier::{ClaimVerifier, KnownSourceRecord, VerificationContext};
use jarvis::voice::history::AudioHistory;
use jarvis::voice::matcher::WakeLexiconConfig;
use jarvis::voice::metrics::WakeRuntimeMetrics;
use jarvis::voice::pipeline::{VoiceSessionConfig, VoiceSessionPipeline};
use jarvis::voice::playback::{
    AudioOutputSink, InMemoryAudioOutputSink, SegmentSpeechRejection, TtsPlaybackController,
};
use jarvis::voice::tts::{ScriptedTtsEngine, TtsCandidatePolicyConfig, TtsConfig};
use jarvis::voice::tts_cache::{TtsAudioCache, TtsCacheConfig, TtsCacheKeyInputs};
use jarvis::voice::tts_normalizer::{
    PhoneticsDictionary, SentenceSplitterConfig, SpeechFormattingMode, StatefulSentenceSplitter,
    TtsTextNormalizer,
};
use jarvis::voice::wake::{AsrTextWake, ScriptedWakeAsr, WakeConfig, WakeMode, WakePipeline};
use tempfile::TempDir;

fn build_test_controller(
    temp_dir: &TempDir,
    voice_id: &str,
) -> (
    TtsPlaybackController,
    Arc<InMemoryAudioOutputSink>,
    Arc<AtomicUsize>,
) {
    let mut cfg = TtsConfig::default();
    cfg.voice_id = voice_id.to_string();
    cfg.cache = TtsCacheConfig {
        enabled: true,
        cache_dir: temp_dir.path().join("tts_cache"),
        max_entries: 64,
    };

    let dict = PhoneticsDictionary::default();
    let normalizer = TtsTextNormalizer::new(dict);
    let cache = TtsAudioCache::new(cfg.cache.clone()).expect("cache init");
    let synth_calls = Arc::new(AtomicUsize::new(0));
    let synth_calls_clone = synth_calls.clone();

    let engine = Arc::new(ScriptedTtsEngine::new_test_double(
        voice_id.to_string(),
        cfg.sample_rate_hz,
        move |req, abort_flag| {
            assert!(
                !req.spoken_text.to_lowercase().contains("джарвис"),
                "TTS никогда не должен получать слово 'Джарвис': {}",
                req.spoken_text
            );
            assert!(
                !req.spoken_text.to_lowercase().contains("jarvis"),
                "TTS никогда не должен получать слово 'Jarvis': {}",
                req.spoken_text
            );
            if abort_flag.load(Ordering::SeqCst) {
                return Err(jarvis::voice::VoiceError::Wake("aborted".to_string()));
            }
            synth_calls_clone.fetch_add(1, Ordering::SeqCst);
            // ~100 мс аудио при 22050 Гц
            Ok(vec![0.1_f32; 2205])
        },
    ));

    let sink = Arc::new(InMemoryAudioOutputSink::new_test_double(
        "test-speakers-48k",
        48_000,
        2,
        15,
    ));

    let controller = TtsPlaybackController::new(cfg, normalizer, cache, engine, sink.clone());
    (controller, sink, synth_calls)
}

#[test]
fn test_torn_reasoning_markers_and_tool_calls_never_reach_tts() {
    let temp = TempDir::new().expect("tempdir");
    let (controller, sink, synth_calls) = build_test_controller(&temp, "ru_RU-irina-medium");

    let req_id = RequestId::new_v7();
    let gen_id = GenerationId::new_v7();

    // 1. Проверяем, что полные и разорванные маркеры <think>...</think>, <tool_call>...</tool_call>
    // и JSON tool_calls блокируются на входе контроллера и никогда не синтезируются.
    let forbidden_payloads = [
        "<think>Секретное рассуждение модели</think>",
        "<th",
        "Скрытая мысль внутри разорванного тега</think>",
        "<tool_call>{\"name\":\"wiki.read\",\"arguments\":{\"id\":\"secret\"}}</tool_call>",
        "<tool_call>{\"name\":\"web.lookup\"",
        "{\"tool_calls\":[{\"name\":\"wiki.read\"}]}",
    ];

    for (idx, bad_text) in forbidden_payloads.iter().enumerate() {
        let leaked_seg = ResponseSegment {
            request: req_id,
            generation: gen_id,
            sequence: idx as u32,
            text: (*bad_text).to_string(),
            verification_state: VerificationState::Unverified,
            speech_policy: SpeechPolicy::LowRiskStreaming,
        };
        assert_eq!(
            controller.submit_verified_segment(&leaked_seg),
            Err(SegmentSpeechRejection::PolicyTextOnly),
            "служебный фрагмент должен быть отклонён: {bad_text}"
        );
    }

    assert_eq!(synth_calls.load(Ordering::SeqCst), 0);
    assert_eq!(sink.queued_duration_ms(), 0);

    // 2. Чистый видимый сегмент после PublicationGate успешно озвучивается
    let gate = PublicationGate::new(ClaimVerifier::new());
    let verify_ctx = VerificationContext::default();
    let clean_seg = gate
        .evaluate_and_build_segment(
            req_id,
            gen_id,
            10,
            "Добрый день, сервер работает штатно.",
            None,
            &verify_ctx,
        )
        .expect("segment created");

    let count = controller
        .submit_verified_segment(&clean_seg)
        .expect("clean segment accepted");
    let _ = controller.finish_generation(gen_id);

    assert_eq!(count, 1);
    assert_eq!(synth_calls.load(Ordering::SeqCst), 1);
    assert!(sink.queued_duration_ms() > 0);
}

#[test]
fn test_nonexistent_source_id_and_unverified_claims_blocked_from_tts() {
    let temp = TempDir::new().expect("tempdir");
    let (controller, sink, synth_calls) = build_test_controller(&temp, "ru_RU-irina-medium");

    let gate = PublicationGate::new(ClaimVerifier::new());
    let mut verify_ctx = VerificationContext::default();
    verify_ctx.known_sources.push(KnownSourceRecord {
        source_id: "src_real_1".to_string(),
        exact_revision: Some("rev1".to_string()),
        exact_date: Some("2026-11-01".to_string()),
        is_superseded: false,
        is_private_restricted: false,
        text_excerpt: "Температура воздуха в Москве составляет плюс пять градусов.".to_string(),
    });

    let req_id = RequestId::new_v7();
    let gen_id = GenerationId::new_v7();

    // Фраза ссылается на несуществующий источник [src_fake_999]
    let bad_factual =
        "По данным отчёта [src_fake_999] температура воздуха составляет двадцать градусов.";
    let seg = gate
        .evaluate_and_build_segment(
            req_id,
            gen_id,
            0,
            bad_factual,
            Some(ResponsePolicy::EvidenceGatedFactual),
            &verify_ctx,
        )
        .expect("gate returns TextOnly segment for screen display");

    // Gate обязан перевести непроверенное фактическое утверждение в TextOnly
    assert_eq!(seg.speech_policy, SpeechPolicy::TextOnly);
    assert_ne!(seg.verification_state, VerificationState::Supported);

    // TTS обязан отклонить такой сегмент (инвариант N13)
    let res = controller.submit_verified_segment(&seg);
    assert_eq!(res, Err(SegmentSpeechRejection::PolicyTextOnly));
    assert_eq!(synth_calls.load(Ordering::SeqCst), 0);
    assert_eq!(sink.total_queued_interleaved_samples(), 0);

    // Даже если вручную сконструирован сегмент VerifyBeforeSpeak со статусом Unverified — TTS его блокирует
    let manual_unverified = ResponseSegment {
        request: req_id,
        generation: gen_id,
        sequence: 1,
        text: "Операция успешно выполнена.".to_string(),
        verification_state: VerificationState::Unverified,
        speech_policy: SpeechPolicy::VerifyBeforeSpeak,
    };
    assert_eq!(
        controller.submit_verified_segment(&manual_unverified),
        Err(SegmentSpeechRejection::UnverifiedSignificantSegment)
    );
}

#[test]
fn test_sentence_splitter_and_normalizer_versions_dates_units_and_no_jarvis() {
    let mut splitter = StatefulSentenceSplitter::new(SentenceSplitterConfig {
        max_sentence_chars: 180,
        min_sentence_chars: 10,
    });

    let text = "В г. Москве (ул. Ленина, д. 5) А. С. Пушкин проверил rustc v1.99.1 и коэф. 3.14 и т.д. без сбоев. Второе предложение готово!";
    let sentences = splitter.push_text(text);
    let tail = splitter.finish();

    // Первое предложение не должно рваться на «г.», «ул.», «д.», «А. С.», «v1.99.1», «3.14», «т.д.»
    assert_eq!(
        sentences.len(),
        2,
        "got sentences: {sentences:?}, tail: {tail:?}"
    );
    assert!(sentences[0].contains("v1.99.1"));
    assert!(sentences[0].contains("3.14"));
    assert!(sentences[0].contains("т.д."));
    assert_eq!(sentences[1], "Второе предложение готово!");

    let normalizer = TtsTextNormalizer::new(PhoneticsDictionary::default());

    // 1. Проверка «8 кГц» -> «восемь килогерц», дат, времени и фильтрации слова «Джарвис»
    let phrase = normalizer.normalize_for_speech(
        "Джарвис сообщает: частота 8 кГц и 16 ГБ проверены 2026-11-01 в 14:30 на https://example.org/test [src_1].",
        SpeechFormattingMode::ConversationalSafe,
    );
    assert!(phrase.wake_word_filtered);
    assert!(!normalizer.contains_forbidden_wake_word(&phrase.spoken_text));
    assert!(
        phrase.spoken_text.contains("восемь килогерц"),
        "spoken: {}",
        phrase.spoken_text
    );
    assert!(
        phrase.spoken_text.contains("шестнадцать гигабайт"),
        "spoken: {}",
        phrase.spoken_text
    );
    assert!(
        phrase
            .spoken_text
            .contains("один ноября две тысячи двадцать шесть года"),
        "spoken: {}",
        phrase.spoken_text
    );
    assert!(
        phrase.spoken_text.contains("четырнадцать тридцать"),
        "spoken: {}",
        phrase.spoken_text
    );
    assert!(
        !phrase.spoken_text.contains("https://"),
        "URL должен быть удалён в базовом режиме: {}",
        phrase.spoken_text
    );
    assert!(
        !phrase.spoken_text.contains("src_1"),
        "inline citation должен быть удалён: {}",
        phrase.spoken_text
    );

    // 2. Короткие латинские подстроки внутри чужих слов НЕ должны заменяться
    let inner_check = normalizer.normalize_for_speech(
        "Слово trust и gitara не превращаются в русские вставки, но git и rust читаются по словарю.",
        SpeechFormattingMode::ConversationalSafe,
    );
    assert!(
        inner_check.spoken_text.contains("trust"),
        "подстрока rust внутри trust не должна заменяться: {}",
        inner_check.spoken_text
    );
    assert!(
        inner_check.spoken_text.contains("gitara"),
        "подстрока git внутри gitara не должна заменяться: {}",
        inner_check.spoken_text
    );
    assert!(inner_check.spoken_text.contains("гит"));
    assert!(inner_check.spoken_text.contains("раст"));
}

#[test]
fn test_audio_cache_voice_change_and_normalizer_version_isolation() {
    let temp = TempDir::new().expect("tempdir");
    let cache = TtsAudioCache::new(TtsCacheConfig {
        enabled: true,
        cache_dir: temp.path().join("cache"),
        max_entries: 16,
    })
    .expect("cache");

    let inputs_v1 = TtsCacheKeyInputs {
        normalized_text: "восемь килогерц".to_string(),
        model_sha256: "sha_model_1".to_string(),
        voice_id: "ru_RU-irina-medium".to_string(),
        speaker_id: 0,
        sample_rate_hz: 22_050,
        normalizer_version: 1,
        length_scale_milli: 1000,
        noise_scale_milli: 667,
        noise_w_milli: 800,
    };

    let pcm = vec![0.25_f32, -0.25_f32, 0.5_f32];
    let meta = cache.put(&inputs_v1, &pcm).expect("put v1");
    assert_eq!(meta.sample_count, 3);

    let hit = cache.get(&inputs_v1).expect("get v1").expect("must hit");
    assert_eq!(hit.samples_f32, pcm);

    // Смена голоса НЕ должна возвращать старый кэш
    let mut inputs_other_voice = inputs_v1.clone();
    inputs_other_voice.voice_id = "ru_RU-denis-medium".to_string();
    assert!(cache
        .get(&inputs_other_voice)
        .expect("get other voice")
        .is_none());

    // Смена версии словаря нормализации НЕ должна возвращать старый кэш
    let mut inputs_other_norm = inputs_v1.clone();
    inputs_other_norm.normalizer_version = 2;
    assert!(cache
        .get(&inputs_other_norm)
        .expect("get other norm")
        .is_none());
}

#[test]
fn test_cancellation_invalidates_generation_drops_late_chunks_and_records_stop_metrics() {
    let temp = TempDir::new().expect("tempdir");
    let (controller, sink, _) = build_test_controller(&temp, "ru_RU-irina-medium");

    let req_id = RequestId::new_v7();
    let old_gen = GenerationId::new_v7();

    let seg1 = ResponseSegment {
        request: req_id,
        generation: old_gen,
        sequence: 0,
        text: "Первая фраза пошла в озвучку. Вторая фраза тоже готова.".to_string(),
        verification_state: VerificationState::Supported,
        speech_policy: SpeechPolicy::LowRiskStreaming,
    };

    let count = controller
        .submit_verified_segment(&seg1)
        .expect("submit seg1");
    assert_eq!(count, 2);
    assert!(sink.queued_duration_ms() > 0);

    // Отменяем озвучку посреди воспроизведения
    let cancel_events = controller.cancel_generation(Some(old_gen));
    assert!(cancel_events
        .iter()
        .any(|ev| matches!(ev, UiEvent::VoiceState { state: VoiceState::Standby, .. })));
    assert_eq!(sink.queued_duration_ms(), 0);
    assert!(sink.is_muted());

    // Попытка подать запоздалый чанк (late chunk) от отменённого old_gen должна быть отвергнута (инвариант N5)
    let late_seg = ResponseSegment {
        request: req_id,
        generation: old_gen,
        sequence: 1,
        text: "Запоздалое продолжение старого ответа.".to_string(),
        verification_state: VerificationState::Supported,
        speech_policy: SpeechPolicy::LowRiskStreaming,
    };
    assert_eq!(
        controller.submit_verified_segment(&late_seg),
        Err(SegmentSpeechRejection::StaleOrCancelledGeneration {
            generation: old_gen
        })
    );
    assert_eq!(sink.queued_duration_ms(), 0);

    let metrics = controller.metrics_snapshot();
    assert_eq!(metrics.cancellations_count, 1);
    assert!(metrics.late_chunks_dropped >= 1);
    assert!(metrics.last_logical_stop_latency_ms.is_some());
    assert!(
        metrics.last_audible_stop_latency_ms.unwrap_or(0)
            >= metrics.last_logical_stop_latency_ms.unwrap_or(0)
    );
}

#[test]
fn test_output_device_failure_falls_back_to_text_only_gracefully() {
    let temp = TempDir::new().expect("tempdir");
    let (controller, sink, _) = build_test_controller(&temp, "ru_RU-irina-medium");

    // Имитируем отключение колонок / сбой выходного аудиоустройства
    sink.set_simulate_device_failure(true);

    let seg = ResponseSegment {
        request: RequestId::new_v7(),
        generation: GenerationId::new_v7(),
        sequence: 0,
        text: "Проверка устойчивости при отключении звукового устройства.".to_string(),
        verification_state: VerificationState::Supported,
        speech_policy: SpeechPolicy::LowRiskStreaming,
    };

    let err = controller
        .submit_verified_segment(&seg)
        .expect_err("device failure must return rejection");
    match err {
        SegmentSpeechRejection::OutputDeviceUnavailable {
            fallback_to_text_only,
            ..
        } => {
            assert!(fallback_to_text_only);
        }
        other => panic!("unexpected rejection: {other:?}"),
    }

    let ui_events = controller.handle_device_failure_ui_events("устройство отключено");
    assert!(ui_events
        .iter()
        .any(|e| matches!(e, UiEvent::VoiceState { state: VoiceState::DeviceError, .. })));
    assert_eq!(controller.metrics_snapshot().output_device_failures, 1);
}

#[test]
fn test_speaking_lifecycle_and_echo_filter_coordination_with_voice_pipeline() {
    let temp = TempDir::new().expect("tempdir");
    let (controller, sink, _) = build_test_controller(&temp, "ru_RU-irina-medium");

    let req_id = RequestId::new_v7();
    let gen_id = GenerationId::new_v7();

    let seg = ResponseSegment {
        request: req_id,
        generation: gen_id,
        sequence: 0,
        text: "Погода в Москве сегодня солнечная и без осадков.".to_string(),
        verification_state: VerificationState::Supported,
        speech_policy: SpeechPolicy::LowRiskStreaming,
    };
    controller
        .submit_verified_segment(&seg)
        .expect("segment submitted");

    let lifecycle = controller.lifecycle_state();
    assert!(lifecycle.is_speaking_or_queued);
    assert!(lifecycle.current_tts_utterance.is_some());

    // Проверяем, что reference-сигнал 16 кГц mono для AEC этапа 10 сформирован
    let aec_ref = controller.drain_aec_reference_16k(16_000);
    assert!(!aec_ref.is_empty());

    // Передаём состояние Speaking и текст текущей фразы в VoiceSessionPipeline
    let lexicon = WakeLexiconConfig::default();
    let mut wake_cfg = WakeConfig::default();
    wake_cfg.mode = WakeMode::AsrText;
    let asr_wake = AsrTextWake::new(
        Box::new(ScriptedWakeAsr::new_test_double(|_| {
            // Колонки играют фразу TTS, микрофон ловит её эхо с похожим началом
            (
                "погода в москве сегодня солнечная и без осадков".to_string(),
                None,
            )
        })),
        lexicon.clone(),
        wake_cfg.asr_duty_cycle_max,
    )
    .expect("asr wake");

    let wake_pipeline = WakePipeline::new(
        wake_cfg,
        UserId::new_v7(),
        None,
        Some(asr_wake),
        Arc::new(WakeRuntimeMetrics::new()),
    )
    .expect("wake pipeline");

    let history = AudioHistory::new(16_000 * 10, 8_000).expect("history");
    let mut session_pipeline = VoiceSessionPipeline::new(
        VoiceSessionConfig::default(),
        UserId::new_v7(),
        None,
        history,
        wake_pipeline,
        None,
        None,
        lexicon,
    )
    .expect("session pipeline");

    let events = session_pipeline.update_downstream_lifecycle(
        false,
        lifecycle.is_speaking_or_queued,
        lifecycle.active_generation.is_some(),
        lifecycle.current_tts_utterance.clone(),
        0,
    );
    assert!(events
        .iter()
        .any(|e| matches!(e, UiEvent::VoiceState { state: VoiceState::Speaking, .. })));
    assert_eq!(session_pipeline.public_voice_state(), VoiceState::Speaking);

    // Пока очередь не опустела, состояние остаётся Speaking
    let _ = sink.pop_next_played_chunk();
    controller.mark_playback_drained(gen_id);
    let after_drain = controller.lifecycle_state();
    assert!(!after_drain.is_speaking_or_queued);

    // Проверяем также политику выбора кандидатов TTS по RAM (≤ 600 МБ прироста и ≥ 2048 МБ свободной)
    let policy = TtsCandidatePolicyConfig {
        max_ram_overhead_mb: 600,
        min_free_system_ram_mb: 2048,
        owner_approved_listening_check: true,
    };
    assert!(policy.evaluate_candidate_switch(450, 3200, true).is_ok());
    assert!(policy.evaluate_candidate_switch(750, 3200, true).is_err());
    assert!(policy.evaluate_candidate_switch(450, 1500, true).is_err());
}