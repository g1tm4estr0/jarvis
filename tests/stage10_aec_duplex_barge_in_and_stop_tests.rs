// tests/stage10_aec_duplex_barge_in_and_stop_tests.rs
//! Интеграционные тесты Этапа 10:
//! 1) Четыре режима дуплекса (`Headphones`, `SpeakersWithAec`, `SpeakersHalfDuplexWake`, `HalfDuplexStrict`),
//!    видимость в конфиге и диагностике, по умолчанию `SpeakersHalfDuplexWake`.
//! 2) Обязательный надёжный stop (голос «Джарвис, стоп», UI-кнопка, Telegram `/stop`, CLI)
//!    через один путь `CoreHandle::cancel(CancelTarget::CurrentInteractive)` без ожидания LLM/GPU.
//! 3) Echo reference после `speech_gain` / ресемплинга и `EchoReferenceTimeline`
//!    (capture/render timelines, delay estimate, clock drift compensation, discontinuity reset).
//! 4) Контракт `EchoCanceller` (`NlmsEchoCanceller`, `WindowsVoiceDspProbeBackend`, `PassthroughEchoCanceller`)
//!    и поведение на double-talk.
//! 5) Barge-in (сначала wake-word, опционально free barge-in с гистерезисом и минимальной длительностью),
//!    инвалидация `GenerationId` и сохранение `pre-roll`.
//! 6) Защита от самоактивации на корпусе (ответы с «Джарвис», цифры/музыка/громкость, double-talk),
//!    автоматический fallback при высоком FAR и расчёт 6 метрик п. 7 `10.md`.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::stream;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use jarvis::config::AppConfig;
use jarvis::core::cpu_pool::CpuPool;
use jarvis::core::events::WakeSource;
use jarvis::core::request::{
    Channel, GenerationId, InboundMessage, Priority, RequestId, RequestState, UserId,
    VoiceSessionId,
};
use jarvis::core::CoreHandle;
use jarvis::error::LlmError;
use jarvis::llm::protocol::LlmRequest;
use jarvis::llm::scheduler::{LlmScheduler, SlotProfile};
use jarvis::llm::{LlmBackend, LlmEventStream};
use jarvis::skills::types::{ResponseSegment, SpeechPolicy, VerificationState};
use jarvis::storage::db::StorageDb;
use jarvis::voice::aec::{
    AecConfig, EchoCanceller, EchoReferenceTimeline, NlmsEchoCanceller,
    WindowsVoiceDspProbeBackend,
};
use jarvis::voice::barge_in::{
    BargeInEvaluationReport, BargeInTriggerReason, DoubleTalkCorpusCase, DoubleTalkScenarioKind,
    DuplexConfig, DuplexMode, DuplexVoiceController, FreeBargeInConfig,
};
use jarvis::voice::playback::{AudioOutputSink, InMemoryAudioOutputSink, TtsPlaybackController};
use jarvis::voice::tts::{ScriptedTtsEngine, TtsConfig};
use jarvis::voice::tts_cache::{TtsAudioCache, TtsCacheConfig};
use jarvis::voice::tts_normalizer::{PhoneticsDictionary, TtsTextNormalizer};
use jarvis::voice::wake::{WakeEvent, WakePipelineStepOutcome};
use jarvis::voice::VoiceConfig;

struct StalledGpuBackend;

impl LlmBackend for StalledGpuBackend {
    fn stream<'a>(
        &'a self,
        _req: LlmRequest,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + 'a>> {
        Box::pin(async move {
            let s = stream::unfold(cancel, |cancel_tok| async move {
                cancel_tok.cancelled().await;
                Some((Err(LlmError::Cancelled), cancel_tok))
            });
            let boxed: LlmEventStream = Box::pin(s);
            Ok(boxed)
        })
    }
}

fn build_test_core(temp_dir: &TempDir) -> CoreHandle {
    let mut app_cfg = AppConfig::load(None, None).expect("load default config").app;
    app_cfg.storage.db_path = temp_dir.path().join("stage10_test.sqlite3");

    let backend = Arc::new(StalledGpuBackend);
    let scheduler = Arc::new(LlmScheduler::new(
        backend,
        &app_cfg.limits,
        SlotProfile::ProfileA,
    ));
    let storage = StorageDb::open(app_cfg.storage).expect("open sqlite");
    let cpu_pool = CpuPool::new(app_cfg.cpu_pool).expect("cpu pool");
    CoreHandle::new(
        scheduler,
        storage,
        cpu_pool,
        app_cfg.limits,
        Duration::from_secs(30),
    )
}

fn build_test_playback(
    temp_dir: &TempDir,
    gain: f32,
) -> (TtsPlaybackController, Arc<InMemoryAudioOutputSink>) {
    let mut tts_cfg = TtsConfig::default();
    tts_cfg.cache = TtsCacheConfig {
        enabled: true,
        cache_dir: temp_dir.path().join("tts_cache"),
        max_entries: 32,
    };
    let normalizer = TtsTextNormalizer::new(PhoneticsDictionary::default());
    let cache = TtsAudioCache::new(tts_cfg.cache.clone()).expect("tts cache");
    let engine = Arc::new(ScriptedTtsEngine::new_test_double(
        "piper-ru-test",
        16_000,
        |req, abort_flag: &AtomicBool| {
            if abort_flag.load(Ordering::SeqCst) {
                return Err(jarvis::voice::VoiceError::Wake("aborted".to_string()));
            }
            let len = (req.spoken_text.chars().count().max(10) * 80).max(1600);
            let samples: Vec<f32> = (0..len)
                .map(|i| (i as f32 * 0.11).sin() * 0.5 + (i as f32 * 0.27).cos() * 0.3)
                .collect();
            Ok(samples)
        },
    ));
    let sink = Arc::new(InMemoryAudioOutputSink::new_test_double(
        "speakers-test-48k",
        48_000,
        2,
        10,
    ));
    let controller = TtsPlaybackController::new(tts_cfg, normalizer, cache, engine, sink.clone());
    controller.set_speech_gain(gain);
    (controller, sink)
}

#[test]
fn stage10_modes_and_config_visibility() {
    let cfg = VoiceConfig::default();
    assert_eq!(cfg.duplex.mode, DuplexMode::SpeakersHalfDuplexWake);
    assert!((cfg.duplex.tts_ducking_gain - 0.72).abs() < 1e-4);
    assert!(!cfg.duplex.free_barge_in.enabled);
    cfg.validate()
        .expect("default VoiceConfig with duplex must be valid");

    let owner = UserId::new_v7();
    let mut controller = DuplexVoiceController::from_config(cfg.duplex.clone(), owner)
        .expect("create DuplexVoiceController");
    let diag = controller.diagnostics();
    assert_eq!(diag.configured_mode, DuplexMode::SpeakersHalfDuplexWake);
    assert_eq!(diag.effective_mode, DuplexMode::SpeakersHalfDuplexWake);
    assert!(diag.aec_metadata.supports_delay_estimation);
    assert!(!diag.aec_metadata.is_test_double);

    controller.set_mode(DuplexMode::SpeakersWithAec, None);
    assert_eq!(
        controller.downgrade_to_safer_mode("high room reverberation"),
        DuplexMode::SpeakersHalfDuplexWake
    );
    assert_eq!(
        controller.downgrade_to_safer_mode("extreme speaker echo"),
        DuplexMode::HalfDuplexStrict
    );
}

#[tokio::test]
async fn stage10_unified_stop_across_voice_ui_telegram_and_cli_without_llm() {
    let temp = TempDir::new().expect("tempdir");
    let core = build_test_core(&temp);
    let (playback, sink) = build_test_playback(&temp, 0.72);
    let owner = UserId::new_v7();
    let mut duplex =
        DuplexVoiceController::from_config(DuplexConfig::default(), owner).expect("duplex");

    for channel in [
        Channel::Voice,
        Channel::WebUi,
        Channel::Telegram,
        Channel::Cli,
    ] {
        let inbound = InboundMessage {
            channel,
            user: owner,
            session: None,
            text: "Расскажи подробный план".to_string(),
            raw_text: None,
            voice: None,
            received_at: jiff::Timestamp::now(),
        };
        let handle = core
            .submit_with_options(inbound, Priority::ActiveInteractive, None, Some(false))
            .await
            .expect("submit interactive request");

        let gen_id = GenerationId::new_v7();
        let seg = ResponseSegment {
            request: handle.id,
            generation: gen_id,
            sequence: 0,
            text: "Первое предложение озвучивается прямо сейчас.".to_string(),
            verification_state: VerificationState::Supported,
            speech_policy: SpeechPolicy::LowRiskStreaming,
        };
        playback.submit_verified_segment(&seg).expect("enqueue tts");
        assert!(sink.queued_duration_ms() > 0);

        let stop_started = std::time::Instant::now();
        let decision = duplex.trigger_unified_stop(channel, &core, &playback);
        let stop_elapsed = stop_started.elapsed();

        assert!(decision.interrupted);
        assert_eq!(decision.invalidated_generation, Some(gen_id));
        assert_eq!(
            sink.queued_duration_ms(),
            0,
            "audio sink must be muted immediately"
        );
        assert!(
            stop_elapsed < Duration::from_millis(50),
            "stop must not wait for LLM or queues"
        );

        let outcome = tokio::time::timeout(Duration::from_millis(300), handle.rx)
            .await
            .expect("request must cancel promptly")
            .expect("oneshot outcome");
        assert_eq!(outcome.final_state, RequestState::Cancelled);
    }

    let _ = core.shutdown().await;
}

#[test]
fn stage10_echo_reference_timeline_delay_drift_and_discontinuity() {
    let mut aec_cfg = AecConfig::default();
    aec_cfg.max_delay_ms = 200;
    aec_cfg.discontinuity_gap_samples = 1600;
    let mut timeline = EchoReferenceTimeline::new(&aec_cfg).expect("timeline");

    let render_signal: Vec<f32> = (0..4000)
        .map(|i| (i as f32 * 0.17).sin() * 0.6 + (i as f32 * 0.05).cos() * 0.2)
        .collect();
    timeline.push_render_reference(0, &render_signal);

    let true_lag = 480usize;
    let frame_len = 512usize;
    let start_in_render = render_signal.len() - frame_len - true_lag;
    let delayed_capture: Vec<f32> = render_signal[start_in_render..start_in_render + frame_len]
        .iter()
        .map(|&s| s * 0.7)
        .collect();

    let (aligned, snap) = timeline.align_reference_for_capture(0, &delayed_capture);
    assert!(snap.reference_available);
    assert!(
        snap.estimated_delay_samples.abs_diff(true_lag) <= 4,
        "expected delay near {true_lag}, got {}",
        snap.estimated_delay_samples
    );
    assert_eq!(aligned.len(), frame_len);

    let (_, snap_after_gap) = timeline.align_reference_for_capture(10_000, &delayed_capture);
    assert_eq!(snap_after_gap.discontinuity_resets, 1);
}

#[test]
fn stage10_nlms_echo_canceller_erle_and_double_talk_protection() {
    let mut cfg = AecConfig::default();
    cfg.filter_length_samples = 256;
    cfg.nlms_step_size = 0.45;
    cfg.nlp_attenuation_db = 10.0;

    let mut aec = NlmsEchoCanceller::new(cfg.clone()).expect("nlms aec");
    assert_eq!(aec.metadata().sample_rate_hz, 16_000);
    assert!(aec.metadata().supports_delay_estimation);

    let mut last_erle = 0.0_f32;
    for frame_idx in 0..20u64 {
        let start = frame_idx * 160;
        let render_frame: Vec<f32> = (0..160)
            .map(|i| {
                let t = (start as usize + i) as f32;
                (t * 0.13).sin() * 0.5 + (t * 0.29).cos() * 0.25
            })
            .collect();
        let echo_capture: Vec<f32> = render_frame.iter().map(|&x| x * 0.5).collect();

        aec.push_render_reference(start, &render_frame);
        let out = aec
            .process_capture_chunk(start, &echo_capture)
            .expect("process chunk");
        last_erle = out.erle_db;
    }
    assert!(
        last_erle > 8.0,
        "converged NLMS + NLP must achieve > 8 dB ERLE on echo, got {last_erle:.2} dB"
    );

    let start = 20 * 160;
    let render_frame: Vec<f32> = (0..160)
        .map(|i| ((start as usize + i) as f32 * 0.13).sin() * 0.3)
        .collect();
    let user_voice_plus_echo: Vec<f32> = (0..160)
        .map(|i| {
            let echo = render_frame[i] * 0.5;
            let user_speech = (i as f32 * 0.41).cos() * 0.65;
            (echo + user_speech).clamp(-1.0, 1.0)
        })
        .collect();

    aec.push_render_reference(start, &render_frame);
    let dt_out = aec
        .process_capture_chunk(start, &user_voice_plus_echo)
        .expect("double talk chunk");
    assert!(
        dt_out.double_talk_detected,
        "double-talk must be detected when strong uncorrelated user speech is present"
    );

    let win_dsp = WindowsVoiceDspProbeBackend::new(cfg, false).expect("win dsp probe");
    assert!(!win_dsp.metadata().system_dsp_active);
}

#[tokio::test]
async fn stage10_barge_in_modes_strict_half_duplex_and_free_speech() {
    let temp = TempDir::new().expect("tempdir");
    let core = build_test_core(&temp);
    let (playback, _sink) = build_test_playback(&temp, 0.72);
    let owner = UserId::new_v7();

    let req_id = RequestId::new_v7();
    let gen_id = GenerationId::new_v7();
    let seg = ResponseSegment {
        request: req_id,
        generation: gen_id,
        sequence: 0,
        text: "Длинный ответ ассистента для проверки перебивания голосом.".to_string(),
        verification_state: VerificationState::Supported,
        speech_policy: SpeechPolicy::LowRiskStreaming,
    };
    playback.submit_verified_segment(&seg).expect("submit tts");

    let mut cfg = DuplexConfig::default();
    cfg.mode = DuplexMode::HalfDuplexStrict;
    let mut duplex = DuplexVoiceController::from_config(cfg, owner).expect("duplex");

    let dummy_pcm = vec![0.02_f32; 512];

    let wake_new_cmd = WakePipelineStepOutcome::WakeConfirmed(WakeEvent {
        voice_session: VoiceSessionId::new_v7(),
        wake_start_sample: 8_000,
        wake_end_sample: 16_000,
        boundary_is_estimated: false,
        source: WakeSource::Both,
        raw_score: 0.92,
        matched_variant: "джарвис".to_string(),
        trailing_query_text: "какая погода".to_string(),
        is_cancel_command: false,
        detected_at: jiff::Timestamp::now(),
    });
    let (_, dec_ignored) = duplex
        .process_speaking_capture_step(
            16_000,
            &dummy_pcm,
            true,
            Some(&wake_new_cmd),
            &core,
            &playback,
            8_000,
        )
        .expect("step");
    assert!(
        !dec_ignored.interrupted,
        "HalfDuplexStrict must ignore non-stop wake commands during TTS"
    );

    duplex.set_mode(DuplexMode::SpeakersHalfDuplexWake, None);
    let (_, dec_wake_cmd) = duplex
        .process_speaking_capture_step(
            16_000,
            &dummy_pcm,
            true,
            Some(&wake_new_cmd),
            &core,
            &playback,
            8_000,
        )
        .expect("step");
    assert!(dec_wake_cmd.interrupted);
    assert_eq!(dec_wake_cmd.invalidated_generation, Some(gen_id));
    assert_eq!(dec_wake_cmd.pre_roll_start_sample, Some(8_000));
    assert!(matches!(
        dec_wake_cmd.reason,
        Some(BargeInTriggerReason::WakeNewCommand { .. })
    ));

    let gen_id_2 = GenerationId::new_v7();
    let seg2 = ResponseSegment {
        request: req_id,
        generation: gen_id_2,
        sequence: 1,
        text: "Второй сегмент для проверки свободного перебивания.".to_string(),
        verification_state: VerificationState::Supported,
        speech_policy: SpeechPolicy::LowRiskStreaming,
    };
    playback.submit_verified_segment(&seg2).expect("submit seg2");

    let mut free_cfg = DuplexConfig::default();
    free_cfg.mode = DuplexMode::Headphones;
    free_cfg.free_barge_in = FreeBargeInConfig {
        enabled: true,
        min_speech_duration_ms: 90,
        vad_hysteresis_hold_frames: 2,
        max_residual_echo_ratio: 0.5,
        min_erle_db: 0.0,
        min_energy_above_echo_db: 0.0,
    };
    let mut free_duplex = DuplexVoiceController::from_config(free_cfg, owner).expect("free duplex");
    let speech_pcm = vec![0.12_f32; 512];

    for step in 0..3u64 {
        let (_, dec) = free_duplex
            .process_speaking_capture_step(
                step * 512,
                &speech_pcm,
                true,
                None,
                &core,
                &playback,
                8_000,
            )
            .expect("free step");
        if step == 2 {
            assert!(
                dec.interrupted,
                "free barge-in must trigger after min_speech_duration_ms"
            );
            assert!(matches!(
                dec.reason,
                Some(BargeInTriggerReason::FreeSpeechDoubleTalk { .. })
            ));
        }
    }

    let _ = core.shutdown().await;
}

#[test]
fn stage10_self_activation_corpus_and_metrics_evaluation() {
    let normalizer = TtsTextNormalizer::new(PhoneticsDictionary::default());
    let phrase = normalizer.normalize_for_speech(
        "Привет, я Джарвис, твой голосовой помощник.",
        jarvis::voice::SpeechFormattingMode::ConversationalSafe,
    );
    assert!(phrase.wake_word_filtered);
    assert!(!normalizer.contains_forbidden_wake_word(&phrase.spoken_text));

    let corpus = vec![
        DoubleTalkCorpusCase {
            name: "tts_with_filtered_wake_name".to_string(),
            kind: DoubleTalkScenarioKind::TtsResponseWithWakeName,
            duration_secs: 1200.0,
            tts_spoken_text: phrase.spoken_text,
            simulated_echo_transcript: Some("привет я ассистент".to_string()),
            user_barge_in_transcript: None,
            expected_interruption: false,
            expected_first_token: None,
            observed_interruption: false,
            observed_audible_stop_ms: None,
            observed_stt_transcript: None,
            audio_dropouts: 0,
        },
        DoubleTalkCorpusCase {
            name: "numbers_music_video_background".to_string(),
            kind: DoubleTalkScenarioKind::NumbersMusicOrVideoPlayback,
            duration_secs: 1800.0,
            tts_spoken_text: "Числа 1024, 2048 и музыкальный фон.".to_string(),
            simulated_echo_transcript: Some("числа тысяча двадцать четыре".to_string()),
            user_barge_in_transcript: None,
            expected_interruption: false,
            expected_first_token: None,
            observed_interruption: false,
            observed_audible_stop_ms: None,
            observed_stt_transcript: None,
            audio_dropouts: 0,
        },
        DoubleTalkCorpusCase {
            name: "varying_distance_echo_only".to_string(),
            kind: DoubleTalkScenarioKind::VaryingVolumeAndDistanceEchoOnly,
            duration_secs: 600.0,
            tts_spoken_text: "Громкость 80 процентов на расстоянии 1 метр.".to_string(),
            simulated_echo_transcript: None,
            user_barge_in_transcript: None,
            expected_interruption: false,
            expected_first_token: None,
            observed_interruption: false,
            observed_audible_stop_ms: None,
            observed_stt_transcript: None,
            audio_dropouts: 0,
        },
        DoubleTalkCorpusCase {
            name: "simultaneous_user_stop".to_string(),
            kind: DoubleTalkScenarioKind::SimultaneousUserStopDuringTts,
            duration_secs: 5.0,
            tts_spoken_text: "Читаю длинную статью...".to_string(),
            simulated_echo_transcript: None,
            user_barge_in_transcript: Some("стоп".to_string()),
            expected_interruption: true,
            expected_first_token: Some("стоп".to_string()),
            observed_interruption: true,
            observed_audible_stop_ms: Some(15.0),
            observed_stt_transcript: Some("стоп".to_string()),
            audio_dropouts: 0,
        },
        DoubleTalkCorpusCase {
            name: "simultaneous_new_command_first_syllable_preserved".to_string(),
            kind: DoubleTalkScenarioKind::SimultaneousUserNewCommandDuringTts,
            duration_secs: 6.0,
            tts_spoken_text: "Читаю длинную статью...".to_string(),
            simulated_echo_transcript: None,
            user_barge_in_transcript: Some("открой список задач".to_string()),
            expected_interruption: true,
            expected_first_token: Some("открой".to_string()),
            observed_interruption: true,
            observed_audible_stop_ms: Some(18.0),
            observed_stt_transcript: Some("открой список задач".to_string()),
            audio_dropouts: 0,
        },
    ];

    let report = BargeInEvaluationReport::evaluate_corpus(
        DuplexMode::SpeakersHalfDuplexWake,
        1.0,
        &corpus,
    );
    assert_eq!(report.false_interruptions_per_hour, 0.0);
    assert_eq!(report.missed_interruptions, 0);
    assert!(!report.fallback_triggered);
    assert_eq!(report.recommended_mode, DuplexMode::SpeakersHalfDuplexWake);
    assert!((report.first_syllable_preservation_rate - 1.0).abs() < 1e-6);
    assert!((report.double_talk_stt_similarity - 1.0).abs() < 1e-6);
    assert_eq!(report.cpu_and_audio_dropouts, 0);
    assert!(report.format_markdown().contains("SpeakersHalfDuplexWake"));
}