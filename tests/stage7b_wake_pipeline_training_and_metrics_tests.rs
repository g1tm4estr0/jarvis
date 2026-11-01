// tests/stage7b_wake_pipeline_training_and_metrics_tests.rs
//! Тесты Части 7B (п. 4–7 `7.md` и Приложение А):
//! - WakeMatcher: нормализация (`ё->е`, `дж/ж/ч`), ведущая позиция (`leading`),
//!   «Джарвис» в середине фразы (не активация), похожие слова (`Джафар`, `Чарльз`, `жар весь`),
//!   команды остановки («Джарвис, стоп/хватит»);
//! - Защита от эха TTS через колонки (`VoiceState::Speaking`, `EchoTextFilter` + строгий порог);
//! - Приватность: речь без wake word не попадает в `UiEvent`/логи/БД, растут только счётчики;
//! - Режимы `both`, `oww`, `asr_text` (с лимитом `asr_duty_cycle_max`), `either`,
//!   повторные срабатывания (`repeated trigger` + кулдаун) и автоматический захват запроса;
//! - Режим `Training` (запись и чтение WAV через `hound` + манифест с SHA-256);
//! - Отчёт качества `WakeQualityReport` (FAR/час, FRR, латентность) и длительный прогон
//!   always-on без роста памяти.

use std::f32::consts::PI;
use std::sync::Arc;

use tempfile::TempDir;

use jarvis::core::events::{UiEvent, VoiceState, WakeSource};
use jarvis::core::request::{CancelTarget, UserId};
use jarvis::voice::features::{
    FeatureConfigV1, LogMelFeatureExtractor, WakeDecisionConfig, WakeDecisionGate,
};
use jarvis::voice::history::AudioHistory;
use jarvis::voice::matcher::{
    collapse_sibilant_affricates, normalize_wake_text, EchoTextFilter, TokenWithTiming,
    WakeLexiconConfig, WakeMatchRejection, WakeMatcher,
};
use jarvis::voice::metrics::{WakeEvaluationCase, WakeQualityReport, WakeRuntimeMetrics};
use jarvis::voice::training::{
    TrainingConfig, TrainingManifest, TrainingRecorder, TrainingSampleKind,
};
use jarvis::voice::vad::EnergyGateVad;
use jarvis::voice::wake::{
    AsrDutyCycleTracker, AsrTextWake, OwwWake, ScriptedWakeAsr, WakeConfig, WakeDetector,
    WakeMode, WakePipeline, WakePipelineStepOutcome,
};
use jarvis::voice::{INTERNAL_SAMPLE_RATE, VAD_FRAME_SAMPLES};

fn synth_sine_wave(freq_hz: f32, amplitude: f32, num_samples: usize) -> Vec<f32> {
    (0..num_samples)
        .map(|i| amplitude * (2.0 * PI * freq_hz * (i as f32) / (INTERNAL_SAMPLE_RATE as f32)).sin())
        .collect()
}

#[test]
fn matcher_rejects_mid_sentence_jarvis_and_accepts_leading_or_after_pause() {
    let cfg = WakeLexiconConfig::default();
    let matcher = WakeMatcher::new(cfg).expect("valid lexicon");
    let echo = EchoTextFilter::new(0.62);

    // 1. «Джарвис» в начале фразы -> подтверждается, хвост выделяется в запрос
    let hit = matcher
        .evaluate_transcript(
            "Джарвис, какая погода завтра?",
            None,
            0,
            32_000,
            false,
            &echo,
        )
        .expect("leading Jarvis must match");
    assert_eq!(hit.matched_variant, "джарвис");
    assert_eq!(hit.trailing_query_text, "какая погода завтра");
    assert!(!hit.is_cancel_command);
    assert!(hit.boundary_is_estimated);

    // 2. «Как пишется слово Джарвис» в середине фразы без паузы -> НЕ активация
    let mid_err = matcher
        .evaluate_transcript(
            "Подскажи как пишется слово Джарвис в тетради",
            None,
            0,
            48_000,
            false,
            &echo,
        )
        .expect_err("mid-sentence Jarvis without pause must be rejected");
    assert!(matches!(
        mid_err,
        WakeMatchRejection::NotInLeadingPosition { .. }
    ));

    // 3. «Джарвис» после паузы >= min_leading_pause_ms (350 мс = 5600 отсчётов @ 16 кГц) -> активация
    let tokens = vec![
        TokenWithTiming {
            text: "так".to_string(),
            start_sample: Some(1_000),
            end_sample: Some(4_000),
        },
        TokenWithTiming {
            text: "джарвис".to_string(),
            start_sample: Some(11_000), // пауза (11000 - 4000) = 7000 отсчётов = 437 мс >= 350 мс
            end_sample: Some(18_000),
        },
        TokenWithTiming {
            text: "открой".to_string(),
            start_sample: Some(18_500),
            end_sample: Some(24_000),
        },
    ];
    let hit_after_pause = matcher
        .evaluate_transcript("так джарвис открой", Some(&tokens), 0, 25_000, false, &echo)
        .expect("Jarvis after >=350ms pause must match");
    assert_eq!(hit_after_pause.wake_start_sample, 11_000);
    assert_eq!(hit_after_pause.wake_end_sample, 18_000);
    assert!(!hit_after_pause.boundary_is_estimated);
    assert_eq!(hit_after_pause.trailing_query_text, "открой");
}

#[test]
fn matcher_rejects_similar_words_and_detects_cancel_commands() {
    let matcher = WakeMatcher::new(WakeLexiconConfig::default()).expect("valid lexicon");
    let echo = EchoTextFilter::new(0.62);

    // Похожие слова из п. 7 `7.md`: Джафар, Чарльз, «жар весь», сервис
    for phrase in [
        "Джафар принеси лампу",
        "Чарльз поехал в Лондон",
        "жар весь день стоял",
        "сервис временно недоступен",
        "Дарвин написал книгу",
    ] {
        let res = matcher.evaluate_transcript(phrase, None, 0, 24_000, false, &echo);
        assert!(
            res.is_err(),
            "similar phrase '{phrase}' must NOT trigger wake, got: {res:?}"
        );
    }

    // Нормализация ё->е и свёртка дж/ж/ч
    assert_eq!(normalize_wake_text("Ёлка, Джарвис!"), "елка джарвис");
    assert_eq!(collapse_sibilant_affricates("джарвис"), "жарвис");

    // Фонетический вариант «Жарвис стоп» -> активация с флагом отмены is_cancel_command
    let cancel_hit = matcher
        .evaluate_transcript("Жарвис, стоп!", None, 0, 16_000, false, &echo)
        .expect("phonetic variant with cancel command must match");
    assert!(cancel_hit.is_cancel_command);
}

#[test]
fn tts_echo_through_speakers_and_strict_speaking_threshold_are_rejected() {
    let matcher = WakeMatcher::new(WakeLexiconConfig::default()).expect("valid lexicon");
    let mut echo = EchoTextFilter::new(0.62);
    echo.set_current_tts_utterance(Some(
        "Сегодня в Москве ожидается солнечная погода без осадков".to_string(),
    ));

    // Эхо собственной речи TTS через колонки отбрасывается как RejectedAsTtsEcho
    let echo_res = matcher.evaluate_transcript(
        "сегодня в москве ожидается солнечная погода",
        None,
        0,
        32_000,
        true,
        &echo,
    );
    assert_eq!(echo_res, Err(WakeMatchRejection::RejectedAsTtsEcho));

    // В состоянии Speaking порог для акустического решателя выше (0.78 вместо 0.55)
    let decision_cfg = WakeDecisionConfig {
        threshold: 0.55,
        speaking_threshold: 0.78,
        consecutive_detections: 1,
        hysteresis_release_threshold: 0.35,
        cooldown_after_wake_ms: 1_000,
        cooldown_after_tts_ms: 500,
        score_is_calibrated_probability: false,
    };
    let mut gate = WakeDecisionGate::new(decision_cfg, INTERNAL_SAMPLE_RATE);

    // Счёт 0.65 проходит в тишине, но блокируется во время Speaking
    let during_speaking = gate.evaluate(0.65, 1_600, true);
    assert!(!during_speaking.triggered);

    let in_standby = gate.evaluate(0.65, 3_200, false);
    assert!(in_standby.triggered);
}

#[test]
fn repeated_trigger_is_suppressed_by_cooldown_and_hysteresis() {
    let decision_cfg = WakeDecisionConfig {
        threshold: 0.60,
        speaking_threshold: 0.80,
        consecutive_detections: 2,
        hysteresis_release_threshold: 0.30,
        cooldown_after_wake_ms: 1_000, // 16 000 отсчётов
        cooldown_after_tts_ms: 500,
        score_is_calibrated_probability: false,
    };
    let mut gate = WakeDecisionGate::new(decision_cfg, INTERNAL_SAMPLE_RATE);

    // Два окна подряд >= 0.60 -> срабатывание на sample 2560
    assert!(!gate.evaluate(0.75, 1_280, false).triggered);
    let hit = gate.evaluate(0.80, 2_560, false);
    assert!(hit.triggered);

    // Повторный высокий счёт внутри окна кулдауна (< 2560 + 16000) подавляется
    let suppressed_cd = gate.evaluate(0.95, 10_000, false);
    assert!(!suppressed_cd.triggered);
    assert!(suppressed_cd.suppressed_by_cooldown);

    // Даже после окончания кулдауна (sample 20 000), если счёт не падал ниже hysteresis (0.30),
    // повторное срабатывание на том же тянущемся пике блокируется гистерезисом
    let suppressed_hyst = gate.evaluate(0.90, 20_000, false);
    assert!(!suppressed_hyst.triggered);
    assert!(suppressed_hyst.suppressed_by_hysteresis);

    // Спад ниже 0.30 перезаряжает детектор -> следующая пара пиков срабатывает штатно
    assert!(!gate.evaluate(0.10, 21_280, false).triggered);
    assert!(!gate.evaluate(0.70, 22_560, false).triggered);
    assert!(gate.evaluate(0.75, 23_840, false).triggered);
}

#[test]
fn privacy_non_wake_speech_never_leaks_to_ui_events_and_only_increments_counters() {
    let mut cfg = WakeConfig::default();
    cfg.mode = WakeMode::AsrText;
    let metrics = Arc::new(WakeRuntimeMetrics::new());

    let asr = ScriptedWakeAsr::new_test_double(|_| {
        (
            "привет расскажи секретный пароль от почты".to_string(),
            None,
        )
    });
    let asr_wake = AsrTextWake::new(
        Box::new(asr),
        WakeLexiconConfig::default(),
        cfg.asr_duty_cycle_max,
    )
    .expect("valid asr_wake");

    let mut pipeline =
        WakePipeline::new(cfg, UserId::new_v7(), None, Some(asr_wake), metrics.clone())
            .expect("pipeline");
    let mut history = AudioHistory::from_durations(30, 500).expect("history");
    let mut vad = EnergyGateVad::new_test_double(0.02, 1, 2);
    let mut ui_events = Vec::new();

    let active_speech = synth_sine_wave(300.0, 0.25, VAD_FRAME_SAMPLES * 6);
    for frame in active_speech.chunks(VAD_FRAME_SAMPLES) {
        let (start_idx, _) = history.push_samples(frame, None).expect("push");
        let outcome = pipeline
            .process_16k_chunk(frame, start_idx, &mut history, &mut vad, &mut ui_events)
            .expect("step");
        assert_eq!(outcome, WakePipelineStepOutcome::Idle);
    }

    // Никаких WakeDetected или PartialTranscript в шине событий нет
    assert!(!ui_events
        .iter()
        .any(|ev| matches!(ev, UiEvent::WakeDetected { .. } | UiEvent::PartialTranscript { .. })));
    // Обезличенный счётчик отклонённых до wake сегментов увеличился
    assert!(metrics.snapshot().rejected_pre_wake_count > 0);
}

#[test]
fn both_mode_confirms_oww_with_asr_and_automatically_captures_query_audio() {
    let mut cfg = WakeConfig::default();
    cfg.mode = WakeMode::Both;
    cfg.end_of_query_silence_ms = 200; // 3200 сэмплов тишины для быстрого завершения теста
    cfg.decision.consecutive_detections = 1;

    let feat_cfg = FeatureConfigV1::default();
    // OwwWake срабатывает, когда амплитуда сигнала создаёт высокие лог-мел признаки
    // OwwWake срабатывает, когда пиковый лог-мел бин превышает порог активного тона
    let oww = OwwWake::new_with_scorer(feat_cfg, cfg.decision.clone(), |feats| {
        let max_v = feats.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        if max_v > 1.75 {
            0.90
        } else {
            0.05
        }
    })
    .expect("oww");

    let asr = ScriptedWakeAsr::new_test_double(|_| {
        ("Джарвис поставив таймер на пять минут".to_string(), None)
    });
    let asr_wake = AsrTextWake::new(
        Box::new(asr),
        WakeLexiconConfig::default(),
        cfg.asr_duty_cycle_max,
    )
    .expect("asr_wake");

    let metrics = Arc::new(WakeRuntimeMetrics::new());
    let mut pipeline = WakePipeline::new(
        cfg,
        UserId::new_v7(),
        Some(Box::new(oww)),
        Some(asr_wake),
        metrics,
    )
    .expect("pipeline");

    let mut history = AudioHistory::from_durations(30, 500).expect("history");
    let mut vad = EnergyGateVad::new_test_double(0.02, 1, 2);
    let mut ui_events = Vec::new();

    // 1. Подаём 1.5 с активной речи (срабатывает OwwWake -> подтверждает AsrTextWake -> CapturingQuery)
    let speech_samples = synth_sine_wave(440.0, 0.4, 24_000);
    let mut saw_wake_confirmed = false;
    for frame in speech_samples.chunks(VAD_FRAME_SAMPLES) {
        let (start_idx, _) = history.push_samples(frame, None).expect("push");
        let outcome = pipeline
            .process_16k_chunk(frame, start_idx, &mut history, &mut vad, &mut ui_events)
            .expect("step");
        if let WakePipelineStepOutcome::WakeConfirmed(ev) = outcome {
            assert_eq!(ev.source, WakeSource::Both);
            saw_wake_confirmed = true;
        }
    }
    assert!(saw_wake_confirmed, "Both mode must confirm wake word");

    // 2. Подаём паузу конца фразы (0.4 с тишины) -> запрос автоматически закрывается и отдаёт аудио
    let silence_samples = vec![0.0f32; 6_400];
    let mut captured_query = None;
    for frame in silence_samples.chunks(VAD_FRAME_SAMPLES) {
        let (start_idx, _) = history.push_samples(frame, None).expect("push");
        let outcome = pipeline
            .process_16k_chunk(frame, start_idx, &mut history, &mut vad, &mut ui_events)
            .expect("step");
        if let WakePipelineStepOutcome::QueryCaptured(q) = outcome {
            captured_query = Some(q);
            break;
        }
    }

    let query = captured_query.expect("query audio must be captured automatically after wake");
    assert_eq!(query.source, WakeSource::Both);
    assert_eq!(query.initial_trailing_text, "поставив таймер на пять минут");
    assert!(!query.query_samples_16k.is_empty());
    assert_eq!(
        query.query_samples_16k.len() as u64,
        query.query_end_sample - query.query_start_sample
    );
}

#[test]
fn voice_cancel_command_emits_current_interactive_cancel_target() {
    let mut cfg = WakeConfig::default();
    cfg.mode = WakeMode::AsrText;
    let owner = UserId::new_v7();
    let metrics = Arc::new(WakeRuntimeMetrics::new());

    let asr = ScriptedWakeAsr::new_test_double(|_| ("Джарвис хватит".to_string(), None));
    let asr_wake = AsrTextWake::new(
        Box::new(asr),
        WakeLexiconConfig::default(),
        cfg.asr_duty_cycle_max,
    )
    .expect("asr_wake");

    let mut pipeline =
        WakePipeline::new(cfg, owner, None, Some(asr_wake), metrics).expect("pipeline");
    let mut history = AudioHistory::from_durations(30, 500).expect("history");
    let mut vad = EnergyGateVad::new_test_double(0.02, 1, 2);
    let mut ui_events = Vec::new();

    let speech = synth_sine_wave(350.0, 0.3, VAD_FRAME_SAMPLES * 4);
    let mut cancel_outcome = None;
    for frame in speech.chunks(VAD_FRAME_SAMPLES) {
        let (start_idx, _) = history.push_samples(frame, None).expect("push");
        let outcome = pipeline
            .process_16k_chunk(frame, start_idx, &mut history, &mut vad, &mut ui_events)
            .expect("step");
        if matches!(outcome, WakePipelineStepOutcome::CancelRequested { .. }) {
            cancel_outcome = Some(outcome);
            break;
        }
    }

    assert_eq!(
        cancel_outcome,
        Some(WakePipelineStepOutcome::CancelRequested {
            voice_session: history.last_wake_anchor().expect("anchor").voice_session,
            target: CancelTarget::CurrentInteractive(owner),
        })
    );
    assert_eq!(pipeline.state(), VoiceState::Standby);
}

#[test]
fn asr_duty_cycle_tracker_throttles_when_limit_exceeded() {
    // Лимит 10% (6 секунд ASR в минуту)
    let mut tracker = AsrDutyCycleTracker::new(0.10, INTERNAL_SAMPLE_RATE);
    let seven_seconds_samples = (INTERNAL_SAMPLE_RATE as usize) * 7;

    assert!(tracker.allow_asr_step(seven_seconds_samples as u64));
    tracker.record_asr_samples(seven_seconds_samples as u64, seven_seconds_samples);
    assert!(tracker.asr_seconds_per_minute() >= 7.0);

    // Следующие вызовы внутри той же минуты троттлятся (пропускаются 3 из 4)
    let next_ts = (seven_seconds_samples as u64) + 1_600;
    assert!(!tracker.allow_asr_step(next_ts));
    assert!(tracker.throttled_count() >= 1);
}

#[test]
fn training_recorder_saves_and_verifies_wav_and_manifest() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg = TrainingConfig {
        enabled: true,
        output_dir: tmp.path().join("kws_samples"),
        manifest_file_name: "manifest.json".to_string(),
        default_speaker: "owner".to_string(),
        default_distance_cm: 60,
        default_noise: "quiet".to_string(),
        wake_sample_duration_ms: 1_500,
    };
    let recorder = TrainingRecorder::new(cfg.clone()).expect("recorder");

    let wave_in = synth_sine_wave(440.0, 0.5, 24_000);
    let meta_wake = recorder
        .save_sample(
            TrainingSampleKind::Wake,
            &wave_in,
            Some("owner"),
            Some(50),
            Some("quiet"),
            Some("sess_1"),
        )
        .expect("save wake sample");

    let meta_bg = recorder
        .save_sample(
            TrainingSampleKind::Background,
            &vec![0.01f32; 32_000],
            Some("tv"),
            Some(200),
            Some("tv_news"),
            Some("sess_2"),
        )
        .expect("save background sample");

    let loaded_manifest =
        TrainingManifest::load_from_dir(&cfg.output_dir, &cfg.manifest_file_name).expect("manifest");
    assert_eq!(loaded_manifest.samples.len(), 2);

    let roundtrip = recorder
        .load_sample_wav_16k(&meta_wake)
        .expect("load verified wav");
    assert_eq!(roundtrip.len(), wave_in.len());
    assert!((roundtrip[100] - wave_in[100]).abs() < 1e-3);

    // Подмена SHA-256 должна отклоняться при чтении
    let mut corrupted = meta_bg.clone();
    corrupted.sha256 = "0000000000000000000000000000000000000000000000000000000000000000".to_string();
    assert!(recorder.load_sample_wav_16k(&corrupted).is_err());
}

#[test]
fn quality_report_and_long_always_on_run_have_bounded_memory_and_zero_false_alarms() {
    let mut cfg = WakeConfig::default();
    cfg.mode = WakeMode::Oww;
    cfg.decision.consecutive_detections = 1;

    let feat_cfg = FeatureConfigV1::default();
    let extractor_check = LogMelFeatureExtractor::new(feat_cfg.clone()).expect("extractor");
    assert_eq!(extractor_check.config().expected_frames_per_window(), 118);

    // Скорер срабатывает только когда амплитуда высокая (в позитивном примере)
    let oww = OwwWake::new_with_scorer(feat_cfg, cfg.decision.clone(), |feats| {
        let max_v = feats.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        if max_v > 1.75 {
            0.88
        } else {
            0.10
        }
    })
    .expect("oww");
    assert!(oww.metadata().is_candidate_until_owner_eval);

    let metrics = Arc::new(WakeRuntimeMetrics::new());
    let mut pipeline = WakePipeline::new(
        cfg,
        UserId::new_v7(),
        Some(Box::new(oww)),
        None,
        metrics,
    )
    .expect("pipeline");
    let mut vad = EnergyGateVad::new_test_double(0.02, 1, 2);

    // 1 позитивный пример (1.5 с синусоиды большой амплитуды) + длинный негативный шум/тишина (120 с = 3+ оборота 30-с кольца)
    let pos_audio = synth_sine_wave(500.0, 0.85, 24_000);
    let neg_audio = synth_sine_wave(200.0, 0.002, (INTERNAL_SAMPLE_RATE as usize) * 120);

    let cases = vec![
        WakeEvaluationCase::Positive {
            name: "owner_jarvis_1.wav".to_string(),
            samples_16k: pos_audio,
            expected_wake_end_sample_offset: 19_200,
        },
        WakeEvaluationCase::Negative {
            name: "long_background_120s.wav".to_string(),
            samples_16k: neg_audio,
        },
    ];

    let report =
        WakeQualityReport::evaluate_cases(&mut pipeline, &mut vad, &cases, false).expect("eval");
    assert_eq!(report.positive_trials_count, 1);
    assert_eq!(report.false_rejections_count, 0);
    assert_eq!(report.false_rejection_rate, 0.0);
    assert_eq!(report.false_activations_count, 0);
    assert_eq!(report.false_activations_per_hour, 0.0);
    assert!(!report.is_calibrated_probability);
    // Поскольку негативный тест 120 с (< 1 часа), отчёт обязан содержать предупреждение (п. 7 `7.md`)
    assert!(report.short_negative_test_warning.is_some());
    // Память не должна бесконтрольно расти (< 32 МБ дельты на прогон)
    assert!(report.peak_ram_delta_bytes < 32 * 1024 * 1024);

    let md = report.format_markdown();
    assert!(md.contains("FRR (False Rejection Rate)"));
    assert!(md.contains("FAR (False Activations / Hour)"));
    assert!(md.contains("сырой raw_score (не вероятность)"));
}