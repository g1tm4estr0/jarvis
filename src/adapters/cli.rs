
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use tracing::info;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use crate::config::{AppConfig, LoadedConfig};
use crate::core::cpu_pool::CpuPool;
use crate::core::events::UiEvent;
use crate::core::request::{
    CancelTarget, Channel, InboundMessage, Priority, RequestState, UserId,
};
use crate::voice::playback::AudioOutputSink;

use crate::core::CoreHandle;
use crate::error::{AppError, CoreError, LlmError};
use crate::llm::capabilities::{CapabilityState, LlmCapabilities};
use crate::llm::client::LlamaHttpClient;
use crate::llm::protocol::{LlmEvent, LlmRequest};
use crate::llm::scheduler::{LlmPermitGate, LlmScheduler, SlotProfile};
use tokio_util::sync::CancellationToken;
use crate::skills::types::EchoReadOnlyTestSkill;
use crate::storage::db::StorageDb;
use crate::telemetry::init_telemetry;
use crate::telemetry::metrics::{sample_current_process_rss_bytes, sample_gpu_vram_used_bytes};


#[derive(Debug, Parser)]
#[command(name = "jarvis", version, about = "Jarvis local assistant CLI & Web UI server")]
pub struct CliArgs {
    /// Явный путь к конфигурационному файлу TOML
    #[arg(short, long, global = true)]
    pub config: Option<PathBuf>,

    /// Явный путь к файлу секретов TOML
    #[arg(long, global = true)]
    pub secrets: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<CliCommand>,
}

#[derive(Debug, Subcommand)]
pub enum CliCommand {
    /// Показать эффективные несекретные настройки
    Config,
    /// Диагностика окружения и совместимости llama-server (docs/COMPATIBILITY.md)
    Doctor,
    /// Запустить локальный сервер Jarvis (Web UI 127.0.0.1:8765, WebSocket и фоновые службы)
    Serve,
    /// Отправить текстовый запрос к Qwen через llama-server
    Ask {
        /// Текст запроса
        prompt: String,
        /// Отключить рассуждения (chat_template_kwargs.enable_thinking = false)
        #[arg(long)]
        no_think: bool,
        /// Отменить запрос через указанное число миллисекунд (для проверки отмены)
        /// Отменить запрос через указанное число миллисекунд (для проверки отмены)
        #[arg(long)]
        cancel_after_ms: Option<u64>,
    },
    /// Режим Training: запись примеров «Джарвис» и фоновой речи в data/kws_samples/ (п. 5 7.md)
    Training {
        #[command(subcommand)]
        command: TrainingCliCommand,
    },
    /// Оценка качества KWS (FAR/час, FRR, латентность) по записанным WAV (п. 7 7.md)
    Voice {
        #[command(subcommand)]
        command: VoiceCliCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum TrainingCliCommand {
    /// Записать примеры «Джарвис» или фоновую речь через микрофон
    Record {
        #[command(subcommand)]
        target: TrainingRecordTarget,
    },
}

#[derive(Debug, Subcommand)]
pub enum TrainingRecordTarget {
    /// Записать N примеров произнесения «Джарвис»
    Wake {
        #[arg(short = 'n', long, default_value_t = 3)]
        count: usize,
        #[arg(long)]
        speaker: Option<String>,
        #[arg(long)]
        distance: Option<u32>,
        #[arg(long)]
        noise: Option<String>,
    },
    /// Записать фоновую речь / шум длительностью S секунд
    Background {
        #[arg(short, long, default_value_t = 10)]
        duration: u32,
        #[arg(long)]
        speaker: Option<String>,
        #[arg(long)]
        distance: Option<u32>,
        #[arg(long)]
        noise: Option<String>,
    },
}


#[derive(Debug, Subcommand)]
pub enum VoiceCliCommand {
    /// Прогнать WAV из data/kws_samples/manifest.json через WakePipeline и вывести отчёт FAR/FRR
    Evaluate {
        /// Режим wake (both, oww, asr_text, either)
        #[arg(short, long)]
        mode: Option<String>,
    },
    /// Прогнать WAV-запись через полный голосовой конвейер wake -> захват -> STT -> CoreHandle (п. 8 8.md)
    Replay {
        /// Путь к входному WAV-файлу
        wav_path: PathBuf,
        /// Опциональная тестовая расшифровка для scripted test-double, если локальные веса STT отключены
        #[arg(long)]
        scripted_transcript: Option<String>,
        /// Отправить финальный Request в реальный llama-server через CoreHandle::submit
        #[arg(long)]
        submit_to_llm: bool,
    },
    /// Проверка озвучки на слух (числа, даты, сокращения, длинный ответ и прерывание, п. 9 9.md)
    Speak {
        /// Текст для озвучки (если не указан — прогоняется контрольный набор фраз этапа 9)
        #[arg(short, long)]
        text: Option<String>,
        /// Режим чтения («safe» — базовый без URL/кода, «full» — читать полностью)
        #[arg(long, default_value = "safe")]
        mode: String,
        /// Проверить мгновенную отмену после первой фразы
        #[arg(long)]
        test_cancel: bool,
    },
    /// Надёжная остановка активного интерактивного запроса и TTS через единый путь CoreHandle::cancel (п. 2 10.md)
    Stop,
    /// Диагностика режима дуплекса, паспорта AEC-бэкенда, таймлайнов и прогон корпуса double-talk (п. 1, 4, 7 10.md)
    DuplexStatus,
}

pub async fn run_cli(args: CliArgs) -> Result<(), AppError> {
    let loaded = AppConfig::load(args.config.as_deref(), args.secrets.as_deref())?;
    let _telemetry_guard = init_telemetry(&loaded.app.telemetry)?;

    match args.command.unwrap_or(CliCommand::Serve) {
        CliCommand::Config => run_config_cmd(&loaded),
        CliCommand::Serve => run_serve_cmd(&loaded).await,
        CliCommand::Ask {
            prompt,
            no_think,
            cancel_after_ms,
        } => run_ask_cmd(&loaded, &prompt, no_think, cancel_after_ms).await,
        CliCommand::Doctor => run_doctor_cmd(&loaded).await,
        CliCommand::Training { command } => run_training_cmd(&loaded, command).await,
        CliCommand::Voice { command } => run_voice_cmd(&loaded, command).await,
    }
}

async fn run_training_cmd(
    loaded: &LoadedConfig,
    cmd: TrainingCliCommand,
) -> Result<(), AppError> {
    use crate::voice::training::{TrainingRecorder, TrainingSampleKind};

    let recorder = TrainingRecorder::new(loaded.app.voice.training.clone())?;
    let preferred_device = loaded
        .app
        .voice
        .preferred_input_device
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    let session_id = format!("cli_{}", uuid::Uuid::now_v7().simple());

    match cmd {
        TrainingCliCommand::Record { target } => match target {
            TrainingRecordTarget::Wake {
                count,
                speaker,
                distance,
                noise,
            } => {
                let sample_dur = Duration::from_millis(u64::from(
                    loaded.app.voice.training.wake_sample_duration_ms,
                ));
                println!(
                    "=== Режим Training: запись {count} примеров «Джарвис» (по {:.1} с) ===",
                    sample_dur.as_secs_f32()
                );
                println!(
                    "Каждая запись захватывается с микрофона в 16 кГц mono WAV -> {}",
                    loaded.app.voice.training.output_dir.display()
                );
                for idx in 1..=count {
                    print!(
                        "[{idx}/{count}] Нажмите Enter и сразу произнесите «Джарвис»..."
                    );
                    std::io::stdout().flush()?;
                    let mut line = String::new();
                    std::io::stdin().read_line(&mut line)?;

                    let meta = recorder.record_from_microphone(
                        preferred_device,
                        TrainingSampleKind::Wake,
                        sample_dur,
                        speaker.as_deref(),
                        distance,
                        noise.as_deref(),
                        Some(&session_id),
                    )?;
                    println!(
                        "  -> Записан {} ({:.2} с, SHA-256: {}...)",
                        meta.file_name,
                        meta.duration_secs,
                        &meta.sha256[..12]
                    );
                }
                Ok(())
            }
            TrainingRecordTarget::Background {
                duration,
                speaker,
                distance,
                noise,
            } => {
                let dur = Duration::from_secs(u64::from(duration.max(1)));
                println!(
                    "=== Режим Training: запись фоновой речи/шума ({duration} с) ==="
                );
                let meta = recorder.record_from_microphone(
                    preferred_device,
                    TrainingSampleKind::Background,
                    dur,
                    speaker.as_deref(),
                    distance,
                    noise.as_deref(),
                    Some(&session_id),
                )?;
                println!(
                    "  -> Записан {} ({:.2} с, SHA-256: {}...)",
                    meta.file_name,
                    meta.duration_secs,
                    &meta.sha256[..12]
                );
                Ok(())
            }
        },
    }
}

async fn run_voice_cmd(
    loaded: &LoadedConfig,
    cmd: VoiceCliCommand,
) -> Result<(), AppError> {
    use crate::voice::matcher::WakeLexiconConfig;
    use crate::voice::metrics::{WakeEvaluationCase, WakeQualityReport, WakeRuntimeMetrics};
    use crate::voice::training::{TrainingManifest, TrainingRecorder, TrainingSampleKind};
    use crate::voice::vad::EnergyGateVad;
    use crate::voice::wake::{
        AsrTextWake, OwwWake, ScriptedWakeAsr, WakeMode, WakePipeline,
    };
    use crate::voice::ModelsManifest;

    match cmd {
        VoiceCliCommand::Evaluate { mode } => {
            let mut wake_cfg = loaded.app.voice.wake.clone();
            if let Some(m) = mode.as_deref() {
                wake_cfg.mode = match m.trim().to_ascii_lowercase().as_str() {
                    "both" => WakeMode::Both,
                    "oww" => WakeMode::Oww,
                    "asr_text" => WakeMode::AsrText,
                    "either" => WakeMode::Either,
                    other => {
                        return Err(AppError::Voice(crate::voice::VoiceError::Wake(format!(
                            "unknown wake mode '{other}' (expected both, oww, asr_text, either)"
                        ))));
                    }
                };
            }

            let recorder = TrainingRecorder::new(loaded.app.voice.training.clone())?;
            let manifest = TrainingManifest::load_from_dir(
                &loaded.app.voice.training.output_dir,
                &loaded.app.voice.training.manifest_file_name,
            )?;

            let mut cases = Vec::with_capacity(manifest.samples.len());
            for meta in &manifest.samples {
                let samples_16k = recorder.load_sample_wav_16k(meta)?;
                match meta.kind {
                    TrainingSampleKind::Wake => {
                        let expected_end = ((samples_16k.len() as u64) * 3) / 5;
                        cases.push(WakeEvaluationCase::Positive {
                            name: meta.file_name.clone(),
                            samples_16k,
                            expected_wake_end_sample_offset: expected_end,
                        });
                    }
                    TrainingSampleKind::Background => {
                        cases.push(WakeEvaluationCase::Negative {
                            name: meta.file_name.clone(),
                            samples_16k,
                        });
                    }
                }
            }

            let lexicon = if wake_cfg.lexicon_path.exists() {
                WakeLexiconConfig::load_from_path(&wake_cfg.lexicon_path)?
            } else {
                WakeLexiconConfig::default()
            };

            let oww_detector: Option<Box<dyn crate::voice::WakeDetector>> =
                if loaded.app.voice.models_manifest_path.exists() {
                    let models_manifest =
                        ModelsManifest::load_from_path(&loaded.app.voice.models_manifest_path)?;
                    if models_manifest
                        .models
                        .contains_key(&wake_cfg.oww_model_manifest_key)
                    {
                        Some(Box::new(OwwWake::from_manifest(
                            &wake_cfg.oww_model_manifest_key,
                            &models_manifest,
                            loaded.app.voice.features.clone(),
                            wake_cfg.decision.clone(),
                        )?))
                    } else {
                        None
                    }
                } else {
                    None
                };

            // Если внешняя модель ASR ещё не подключена в manifest.toml, используем явный test-double
            let asr_wake = Some(AsrTextWake::new(
                Box::new(ScriptedWakeAsr::new_test_double(|_| (String::new(), None))),
                lexicon,
                wake_cfg.asr_duty_cycle_max,
            )?);

            let metrics = Arc::new(WakeRuntimeMetrics::new());
            let mut pipeline = WakePipeline::new(
                wake_cfg.clone(),
                UserId::new_v7(),
                oww_detector,
                asr_wake,
                metrics,
            )?;
            let mut vad = EnergyGateVad::new_test_double(0.015, 2, 4);

            let report = WakeQualityReport::evaluate_cases(
                &mut pipeline,
                &mut vad,
                &cases,
                wake_cfg.decision.score_is_calibrated_probability,
            )?;
            println!("{}", report.format_markdown());
            Ok(())
        }
        VoiceCliCommand::Replay {
            wav_path,
            scripted_transcript,
            submit_to_llm,
        } => {
            use crate::voice::audio_io::{AudioInputSource, WavFileInputSource};
            use crate::voice::history::AudioHistory;
            use crate::voice::pipeline::{VoiceSessionExitOutcome, VoiceSessionPipeline};
            use crate::voice::stt::{
                GigaAmOfflineRecognizer, OfflineRecognizer, ScriptedOfflineRecognizer,
                StreamingRecognizer, ToneStreamingRecognizer,
            };
            use crate::voice::VAD_FRAME_SAMPLES;

            let mut source = WavFileInputSource::open_test_double(&wav_path, VAD_FRAME_SAMPLES)?;
            println!(
                "=== Jarvis Voice Replay: {} ({:.2} с, test_double={}) ===",
                wav_path.display(),
                source.duration_secs(),
                source.is_test_double()
            );

            let mut wake_cfg = loaded.app.voice.wake.clone();
            let lexicon = if wake_cfg.lexicon_path.exists() {
                WakeLexiconConfig::load_from_path(&wake_cfg.lexicon_path)?
            } else {
                WakeLexiconConfig::default()
            };

            let models_manifest = if loaded.app.voice.models_manifest_path.exists() {
                Some(ModelsManifest::load_from_path(
                    &loaded.app.voice.models_manifest_path,
                )?)
            } else {
                None
            };

            let scripted_line = scripted_transcript
                .clone()
                .unwrap_or_else(|| "Джарвис какая погода завтра".to_string());

            let oww_detector: Option<Box<dyn crate::voice::WakeDetector>> =
                if let Some(ref man) = models_manifest {
                    if man.models.contains_key(&wake_cfg.oww_model_manifest_key) {
                        Some(Box::new(OwwWake::from_manifest(
                            &wake_cfg.oww_model_manifest_key,
                            man,
                            loaded.app.voice.features.clone(),
                            wake_cfg.decision.clone(),
                        )?))
                    } else {
                        None
                    }
                } else {
                    None
                };

            if oww_detector.is_none() && wake_cfg.mode == WakeMode::Both {
                wake_cfg.mode = WakeMode::AsrText;
            }

            let wake_text_for_closure = scripted_line.clone();
            let asr_wake = Some(AsrTextWake::new(
                Box::new(ScriptedWakeAsr::new_test_double(move |samples| {
                    let energy: f32 = if samples.is_empty() {
                        0.0
                    } else {
                        (samples.iter().map(|s| s * s).sum::<f32>() / (samples.len() as f32)).sqrt()
                    };
                    if energy >= 0.01 {
                        (wake_text_for_closure.clone(), None)
                    } else {
                        (String::new(), None)
                    }
                })),
                lexicon.clone(),
                wake_cfg.asr_duty_cycle_max,
            )?);

            let tone = ToneStreamingRecognizer::from_manifest_or_disabled(
                &loaded.app.voice.stt,
                models_manifest.as_ref(),
                lexicon.clone(),
            )?;
            println!("[stt/streaming] {:?}", tone.availability());
            let streaming_stt: Option<Box<dyn StreamingRecognizer>> = Some(Box::new(tone));

            let gigaam = GigaAmOfflineRecognizer::from_manifest_or_disabled(
                &loaded.app.voice.stt,
                models_manifest.as_ref(),
                lexicon.clone(),
            );
            println!("[stt/offline]   {:?}", gigaam.availability());

            let offline_stt: Option<Box<dyn OfflineRecognizer>> =
                if gigaam.availability().is_ready() {
                    Some(Box::new(gigaam))
                } else if scripted_transcript.is_some() {
                    let line = scripted_line.clone();
                    Some(Box::new(ScriptedOfflineRecognizer::new_test_double(
                        lexicon.clone(),
                        move |_| (line.clone(), Vec::new()),
                    )))
                } else {
                    Some(Box::new(gigaam))
                };

            let core_opt = if submit_to_llm {
                let client = LlamaHttpClient::with_api_key(
                    loaded.app.llm.clone(),
                    loaded.secrets.llm_api_key.clone(),
                )?;
                let profile = if loaded.app.llm.profile.eq_ignore_ascii_case("B") {
                    SlotProfile::ProfileB
                } else {
                    SlotProfile::ProfileA
                };
                let scheduler = Arc::new(LlmScheduler::with_llama_client(
                    client,
                    &loaded.app.limits,
                    profile,
                ));
                let storage = StorageDb::open(loaded.app.storage.clone())?;
                let cpu_pool = CpuPool::new(loaded.app.cpu_pool.clone())?;
                let timeout = Duration::from_millis(loaded.app.llm.overall_timeout_ms);
                let core = CoreHandle::new(
                    scheduler,
                    storage,
                    cpu_pool,
                    loaded.app.limits.clone(),
                    timeout,
                );
                core.register_skill(Arc::new(EchoReadOnlyTestSkill::new()));
                Some(core)
            } else {
                None
            };

            let history = AudioHistory::new(
                loaded.app.voice.history_capacity_samples(),
                loaded.app.voice.pre_roll_samples(),
            )?;
            let owner = UserId::new_v7();
            let metrics = Arc::new(WakeRuntimeMetrics::new());
            let wake_pipeline = WakePipeline::new(
                wake_cfg,
                owner,
                oww_detector,
                asr_wake,
                metrics,
            )?;

            let mut session_pipeline = VoiceSessionPipeline::new(
                loaded.app.voice.session.clone(),
                owner,
                None,
                history,
                wake_pipeline,
                streaming_stt,
                offline_stt,
                lexicon,
            )?;
            let mut vad = EnergyGateVad::new_test_double(0.015, 2, 4);

            let reports = session_pipeline
                .replay_all_from_source(&mut source, &mut vad, core_opt.as_ref())
                .await?;

            for rep in &reports {
                for ev in &rep.emitted_ui_events {
                    match ev {
                        UiEvent::VoiceState { state, .. } => {
                            println!("  [VoiceState] -> {:?}", state);
                        }
                        UiEvent::WakeDetected {
                            voice_session,
                            source,
                        } => {
                            println!(
                                "  [WakeDetected] session={} source={:?}",
                                voice_session, source
                            );
                        }
                        UiEvent::PartialTranscript {
                            revision, text, ..
                        } => {
                            println!("  [Partial #{revision}] {text}");
                        }
                        _ => {}
                    }
                }
                if let Some(ref stt) = rep.last_stt_result {
                    println!("  [STT raw]        {}", stt.raw_text);
                    println!("  [STT normalized] {}", stt.normalized_text);
                }
                if let Some(ref exit) = rep.session_exit {
                    match exit {
                        VoiceSessionExitOutcome::SubmittedRequest {
                            request_id,
                            inbound,
                            ..
                        } => {
                            println!(
                                "  [Outcome] Submitted RequestId={} channel={:?} text='{}'",
                                request_id, inbound.channel, inbound.text
                            );
                        }
                        VoiceSessionExitOutcome::ControlCommand { command, .. } => {
                            println!(
                                "  [Outcome] ControlCommand '{}' -> CoreHandle::cancel (LLM bypassed)",
                                command
                            );
                        }
                        other => {
                            println!("  [Outcome] {:?}", other);
                        }
                    }
                }
            }

            if let Some(core) = core_opt {
                let _ = core.shutdown().await;
            }
            Ok(())
        }
        VoiceCliCommand::Speak {
            text,
            mode,
            test_cancel,
        } => {
            use crate::core::request::{GenerationId, RequestId};
            use crate::skills::gate::PublicationGate;
            use crate::skills::verifier::{ClaimVerifier, VerificationContext};
            use crate::voice::playback::{InMemoryAudioOutputSink, TtsPlaybackController};
            use crate::voice::tts::{PiperEngine, ScriptedTtsEngine, TtsEngine};
            use crate::voice::tts_cache::TtsAudioCache;
            use crate::voice::tts_normalizer::{
                PhoneticsDictionary, SpeechFormattingMode, TtsTextNormalizer,
            };

            let mut tts_cfg = loaded.app.voice.tts.clone();
            tts_cfg.formatting_mode = if mode.eq_ignore_ascii_case("full") {
                SpeechFormattingMode::ReadFull
            } else {
                SpeechFormattingMode::ConversationalSafe
            };

            let dict = if tts_cfg.phonetics_dict_path.exists() {
                PhoneticsDictionary::load_from_path(&tts_cfg.phonetics_dict_path)?
            } else {
                PhoneticsDictionary::default()
            };
            let normalizer = TtsTextNormalizer::new(dict);
            let cache = TtsAudioCache::new(tts_cfg.cache.clone())?;

            let models_manifest = if loaded.app.voice.models_manifest_path.exists() {
                Some(ModelsManifest::load_from_path(
                    &loaded.app.voice.models_manifest_path,
                )?)
            } else {
                None
            };

            let piper =
                PiperEngine::from_manifest_or_disabled(&tts_cfg, models_manifest.as_ref());
            println!("[tts/engine] {:?}", piper.availability());

            let engine: Arc<dyn TtsEngine> = if piper.availability().is_ready() {
                Arc::new(piper)
            } else {
                let sr = tts_cfg.sample_rate_hz;
                Arc::new(ScriptedTtsEngine::new_test_double(
                    tts_cfg.voice_id.clone(),
                    sr,
                    move |req, _| {
                        let samples_len = (req.spoken_text.chars().count().max(1) * 400).min(22_050);
                        Ok(vec![0.05_f32; samples_len])
                    },
                ))
            };

            let sink = Arc::new(InMemoryAudioOutputSink::new_test_double(
                "default-speakers-48k",
                48_000,
                2,
                12,
            ));

            let controller = TtsPlaybackController::new(
                tts_cfg,
                normalizer.clone(),
                cache,
                engine,
                sink.clone(),
            );

            let phrases = match text {
                Some(t) => vec![t],
                None => vec![
                    "Привет, Джарвис готов! Частота дискретизации 8 кГц и 16 ГБ RAM проверены 2026-11-01 в 14:30.".to_string(),
                    "Версия rustc v1.99.1 и т.д. Подробности на https://example.com/docs и в каталоге проекта.".to_string(),
                ],
            };

            let gate = PublicationGate::new(ClaimVerifier::new());
            let verify_ctx = VerificationContext::default();
            let req_id = RequestId::new_v7();
            let gen_id = GenerationId::new_v7();

            println!("=== Проверка озвучки и нормализации Этапа 9 ===");
            for (idx, raw) in phrases.iter().enumerate() {
                let norm_preview =
                    normalizer.normalize_for_speech(raw, controller.lifecycle_state().active_generation.map_or(loaded.app.voice.tts.formatting_mode, |_| loaded.app.voice.tts.formatting_mode));
                println!("  [Вход #{idx}]       {raw}");
                println!("  [Нормализация]  {}", norm_preview.spoken_text);
                if let Some(seg) = gate.evaluate_and_build_segment(
                    req_id,
                    gen_id,
                    idx as u32,
                    raw,
                    Some(crate::skills::gate::ResponsePolicy::LowRiskConversationalStreaming),
                    &verify_ctx,
                ) {
                    match controller.submit_verified_segment(&seg) {
                        Ok(count) => println!("  [Синтезировано] {count} предл."),
                        Err(rej) => println!("  [Пропуск TTS]   {rej:?} (показано только текстом)"),
                    }
                }
                if test_cancel && idx == 0 {
                    let _ = controller.cancel_generation(Some(gen_id));
                    let m = controller.metrics_snapshot();
                    println!(
                        "  [Отмена]        logical_stop={:?} ms, audible_stop={:?} ms, queued_after={} ms",
                        m.last_logical_stop_latency_ms,
                        m.last_audible_stop_latency_ms,
                        sink.queued_duration_ms()
                    );
                    break;
                }
            }
            if !test_cancel {
                let _ = controller.finish_generation(gen_id);
            }
            let m = controller.metrics_snapshot();
            println!(
                "=== Метрики TTS: accepted={}, synthesized={}, cache_hits={}, late_dropped={} ===",
                m.segments_accepted, m.phrases_synthesized, m.cache_hits, m.late_chunks_dropped
            );
            Ok(())
        }
        VoiceCliCommand::Stop => {
            use crate::voice::barge_in::DuplexVoiceController;
            use crate::voice::playback::{InMemoryAudioOutputSink, TtsPlaybackController};
            use crate::voice::tts::ScriptedTtsEngine;
            use crate::voice::tts_cache::TtsAudioCache;
            use crate::voice::tts_normalizer::{PhoneticsDictionary, TtsTextNormalizer};

            let client = LlamaHttpClient::with_api_key(
                loaded.app.llm.clone(),
                loaded.secrets.llm_api_key.clone(),
            )?;
            let scheduler = Arc::new(LlmScheduler::with_llama_client(
                client,
                &loaded.app.limits,
                SlotProfile::ProfileA,
            ));
            let storage = StorageDb::open(loaded.app.storage.clone())?;
            let cpu_pool = CpuPool::new(loaded.app.cpu_pool.clone())?;
            let core = CoreHandle::new(
                scheduler,
                storage,
                cpu_pool,
                loaded.app.limits.clone(),
                Duration::from_millis(loaded.app.llm.overall_timeout_ms),
            );

            let owner = UserId::new_v7();
            let mut duplex =
                DuplexVoiceController::from_config(loaded.app.voice.duplex.clone(), owner)?;

            let normalizer = TtsTextNormalizer::new(PhoneticsDictionary::default());
            let cache = TtsAudioCache::new(loaded.app.voice.tts.cache.clone())?;
            let engine = Arc::new(ScriptedTtsEngine::new_test_double(
                "stop-cli",
                22_050,
                |_, _| Ok(vec![0.0; 160]),
            ));
            let sink = Arc::new(InMemoryAudioOutputSink::new_test_double(
                "cli-sink",
                48_000,
                2,
                5,
            ));
            let playback = TtsPlaybackController::new(
                loaded.app.voice.tts.clone(),
                normalizer,
                cache,
                engine,
                sink,
            );

            let decision = duplex.trigger_unified_stop(Channel::Cli, &core, &playback);
            println!(
                "=== Jarvis Stop (Channel::Cli) ===\n  interrupted={}, mode={}, reason={:?}",
                decision.interrupted,
                decision.effective_mode.as_str(),
                decision.reason
            );
            let _ = core.shutdown().await;
            Ok(())
        }
        VoiceCliCommand::DuplexStatus => {
            use crate::voice::barge_in::{
                BargeInEvaluationReport, DoubleTalkCorpusCase, DoubleTalkScenarioKind,
                DuplexVoiceController,
            };

            let owner = UserId::new_v7();
            let duplex =
                DuplexVoiceController::from_config(loaded.app.voice.duplex.clone(), owner)?;
            let diag = duplex.diagnostics();

            println!("=== Диагностика дуплекса и AEC (Этап 10) ===");
            println!("  Режим в конфиге  : {}", diag.configured_mode.as_str());
            println!("  Активный режим   : {}", diag.effective_mode.as_str());
            println!("  TTS ducking gain : {:.2}", diag.tts_ducking_gain);
            println!("  AEC backend      : {}", diag.aec_metadata.backend_id);
            println!("  Supported OS     : {:?}", diag.aec_metadata.supported_os);
            println!(
                "  Frame / Rate     : {} samples @ {} Hz",
                diag.aec_metadata.frame_samples, diag.aec_metadata.sample_rate_hz
            );
            println!("  Dependencies     : {}", diag.aec_metadata.dependencies);
            println!("  License          : {}", diag.aec_metadata.license);
            println!("  Double-talk      : {}", diag.aec_metadata.double_talk_behavior);
            println!(
                "  Delay estimation : {}",
                diag.aec_metadata.supports_delay_estimation
            );

            let sample_corpus = vec![
                DoubleTalkCorpusCase {
                    name: "tts_echo_only_10m".to_string(),
                    kind: DoubleTalkScenarioKind::VaryingVolumeAndDistanceEchoOnly,
                    duration_secs: 600.0,
                    tts_spoken_text: "Система готова. Проверка акустики комнаты.".to_string(),
                    simulated_echo_transcript: Some("система готова".to_string()),
                    user_barge_in_transcript: None,
                    expected_interruption: false,
                    expected_first_token: None,
                    observed_interruption: false,
                    observed_audible_stop_ms: None,
                    observed_stt_transcript: None,
                    audio_dropouts: 0,
                },
                DoubleTalkCorpusCase {
                    name: "user_stop_during_tts".to_string(),
                    kind: DoubleTalkScenarioKind::SimultaneousUserStopDuringTts,
                    duration_secs: 4.0,
                    tts_spoken_text: "Продолжаю рассказывать длинный отчёт...".to_string(),
                    simulated_echo_transcript: None,
                    user_barge_in_transcript: Some("стоп".to_string()),
                    expected_interruption: true,
                    expected_first_token: Some("стоп".to_string()),
                    observed_interruption: true,
                    observed_audible_stop_ms: Some(14.0),
                    observed_stt_transcript: Some("стоп".to_string()),
                    audio_dropouts: 0,
                },
            ];
            let report = BargeInEvaluationReport::evaluate_corpus(
                diag.effective_mode,
                loaded.app.voice.duplex.max_false_interruptions_per_hour as f64,
                &sample_corpus,
            );
            println!("\n{}", report.format_markdown());
            Ok(())
        }
    }
}
fn run_config_cmd(loaded: &LoadedConfig) -> Result<(), AppError> {
    let toml_str = loaded
        .app
        .to_effective_non_secret_toml()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    println!("# Effective non-secret configuration (from {})", loaded.config_path.display());
    println!("{toml_str}");
    Ok(())
}

async fn run_serve_cmd(loaded: &LoadedConfig) -> Result<(), AppError> {
    use crate::adapters::web_ui::state::ServiceHealthSnapshot;
    use crate::adapters::web_ui::WebUiAdapter;

    let client = LlamaHttpClient::with_api_key(
        loaded.app.llm.clone(),
        loaded.secrets.llm_api_key.clone(),
    )?;
    let profile = if loaded.app.llm.profile.eq_ignore_ascii_case("B") {
        SlotProfile::ProfileB
    } else {
        SlotProfile::ProfileA
    };
    let scheduler = Arc::new(LlmScheduler::with_llama_client(
        client.clone(),
        &loaded.app.limits,
        profile,
    ));
    let storage = StorageDb::open(loaded.app.storage.clone())?;
    let cpu_pool = CpuPool::new(loaded.app.cpu_pool.clone())?;
    let request_timeout = Duration::from_millis(loaded.app.llm.overall_timeout_ms);

    let core = CoreHandle::new(
        scheduler,
        storage,
        cpu_pool,
        loaded.app.limits.clone(),
        request_timeout,
    );
    core.register_skill(Arc::new(EchoReadOnlyTestSkill::new()));

    let mut web_cfg = loaded.app.web_ui.clone();
    web_cfg.enabled = true;
    // Если собранный фронтенд лежит в `ui/dist`, автоматически раздаём `ui/dist`
    if web_cfg.static_dir == Path::new("ui") && Path::new("ui/dist/index.html").exists() {
        web_cfg.static_dir = PathBuf::from("ui/dist");
    }

    let adapter = WebUiAdapter::new(web_cfg.clone(), core.clone())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;

    let llama_ok = get_json_or_text(&client, "/health")
        .await
        .map(|(code, _)| code == 200)
        .unwrap_or(false);
    adapter.state().set_service_health(ServiceHealthSnapshot {
        llama_online: llama_ok,
        llama_detail: loaded.app.llm.base_url.clone(),
        searxng_online: false,
        searxng_detail: loaded.app.web.searxng.base_url.clone(),
        telegram_online: loaded.app.telegram.enabled,
        telegram_detail: if loaded.app.telegram.enabled {
            "enabled".to_string()
        } else {
            "disabled".to_string()
        },
    });

    println!("=== Jarvis Web UI & Core Server ===");
    println!("  URL в браузере : http://{}", web_cfg.bind_addr);
    println!("  Статика UI     : {}", web_cfg.static_dir.display());
    println!("  Токен UI       : {}", web_cfg.token_path.display());
    println!("  llama-server   : {} (online={})", loaded.app.llm.base_url, llama_ok);
    println!("Нажмите Ctrl+C для корректной остановки.");

    let cancel = CancellationToken::new();
    let cancel_ctrl_c = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("\n[jarvis] получен сигнал Ctrl+C, останавливаем сервер...");
            cancel_ctrl_c.cancel();
        }
    });

    adapter
        .run(cancel)
        .await
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
    let _ = core.shutdown().await;
    Ok(())
}

async fn run_ask_cmd(
    loaded: &LoadedConfig,
    prompt: &str,
    no_think: bool,
    cancel_after_ms: Option<u64>,
) -> Result<(), AppError> {
    let client = LlamaHttpClient::with_api_key(
        loaded.app.llm.clone(),
        loaded.secrets.llm_api_key.clone(),
    )?;
    let profile = if loaded.app.llm.profile.eq_ignore_ascii_case("B") {
        SlotProfile::ProfileB
    } else {
        SlotProfile::ProfileA
    };
    let scheduler = Arc::new(LlmScheduler::with_llama_client(
        client,
        &loaded.app.limits,
        profile,
    ));
    let storage = StorageDb::open(loaded.app.storage.clone())?;
    let cpu_pool = CpuPool::new(loaded.app.cpu_pool.clone())?;
    let request_timeout = Duration::from_millis(loaded.app.llm.overall_timeout_ms);

    let core = CoreHandle::new(
        scheduler,
        storage,
        cpu_pool,
        loaded.app.limits.clone(),
        request_timeout,
    );
    core.register_skill(Arc::new(EchoReadOnlyTestSkill::new()));

    let mut ui_rx = core.subscribe();
    let user_id = UserId::new_v7();
    let inbound = InboundMessage {
        channel: Channel::Cli,
        user: user_id,
        session: None,
        text: prompt.to_string(),
        raw_text: None,
        voice: None,
        received_at: jiff::Timestamp::now(),
    };

    let enable_thinking = if no_think { Some(false) } else { None };
    let handle = core
        .submit_with_options(inbound, Priority::User, None, enable_thinking)
        .await?;
    let req_id = handle.id;

    info!(
        request_id = %req_id,
        no_think = no_think,
        prompt_chars = prompt.chars().count(),
        "submitted CLI ask request via CoreHandle"
    );

    if let Some(delay_ms) = cancel_after_ms {
        let core_cancel = core.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            core_cancel.cancel(CancelTarget::Request(req_id));
        });
    }

    let core_ctrl_c = core.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            core_ctrl_c.cancel(CancelTarget::Request(req_id));
        }
    });

    // Читаем и печатаем сегменты из шины UiEvent (прошедшие через PassThroughGate)
    let printer_task = tokio::spawn(async move {
        loop {
            match ui_rx.recv().await {
                Ok(UiEvent::ResponseSegment(seg)) if seg.request == req_id => {
                    print!("{}", seg.text);
                    let _ = std::io::stdout().flush();
                }
                Ok(UiEvent::RequestState { request, state })
                    if request == req_id && state.is_terminal() =>
                {
                    break;
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let outcome = handle
        .rx
        .await
        .map_err(|_| AppError::Core(CoreError::Cancelled))?;
    let _ = tokio::time::timeout(Duration::from_millis(200), printer_task).await;
    println!();

    let _ = core.shutdown().await;

    match outcome.final_state {
        RequestState::Completed => Ok(()),
        RequestState::Cancelled => {
            eprintln!("[cancelled] operation was cancelled cleanly via CoreHandle");
            Err(AppError::Core(CoreError::Cancelled))
        }
        _ => {
            let err = outcome
                .error
                .unwrap_or_else(|| CoreError::Storage("request failed".to_string()));
            Err(AppError::Core(err))
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GgufHashCacheEntry {
    path: String,
    size_bytes: u64,
    mtime_unix_secs: u64,
    sha256: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct GgufHashCacheFile {
    entries: BTreeMap<String, GgufHashCacheEntry>,
}

struct DoctorReportData {
    checked_at: String,
    rustc_version: String,
    os_arch: String,
    llama_server_version: String,
    base_url: String,
    health_status: String,
    props_summary: String,
    models_summary: String,
    slot_field_names: String,
    slot_state_semantics: String,
    capabilities: LlmCapabilities,
    thinking_disable_details: String,
    chat_json_schema_details: String,
    completion_json_schema_details: String,
    tool_calls_details: String,
    gguf_path_display: String,
    gguf_size_bytes: Option<u64>,
    gguf_sha256: String,
    vram_total_mb: Option<u64>,
    vram_used_mb: Option<u64>,
    process_rss_mb: Option<u64>,
}

async fn run_doctor_cmd(loaded: &LoadedConfig) -> Result<(), AppError> {
    eprintln!("=== Jarvis Doctor (Stage 0) ===");
    let client = LlamaHttpClient::with_api_key(
        loaded.app.llm.clone(),
        loaded.secrets.llm_api_key.clone(),
    )?;
    let gate = LlmPermitGate::with_llama_client(client.clone());

    let checked_at = jiff::Timestamp::now().to_string();
    let rustc_version = detect_rustc_version();
    let os_arch = format!("{} / {}", std::env::consts::OS, std::env::consts::ARCH);

    let mut llama_server_version = loaded
        .app
        .llm
        .llama_server_exe
        .as_deref()
        .and_then(detect_llama_server_exe_version)
        .unwrap_or_else(|| "unknown".to_string());

    let mut caps = LlmCapabilities::default();

    // 1. GET /health
    let health_status = match get_json_or_text(&client, "/health").await {
        Ok((status, val)) => format!("HTTP {} ({})", status, compact_json(&val)),
        Err(e) => format!("unreachable ({e})"),
    };
    eprintln!("[doctor] /health -> {health_status}");

    // 2. GET /props
    let mut props_summary = "unknown".to_string();
    if let Ok((status, val)) = get_json_or_text(&client, "/props").await {
        if status == 200 {
            if llama_server_version == "unknown" {
                if let Some(bi) = val.get("build_info").and_then(Value::as_str) {
                    llama_server_version = format!("{bi} (from /props)");
                }
            }
            let default_n_ctx = val
                .get("default_generation_settings")
                .and_then(|s| s.get("n_ctx"))
                .and_then(Value::as_u64);
            let total_slots = val.get("total_slots").and_then(Value::as_u64);
            let model_path = val.get("model_path").and_then(Value::as_str);
            props_summary = format!(
                "total_slots={}, default_n_ctx={}, model_path={}",
                total_slots
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "unknown".to_string()),
                default_n_ctx
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "unknown".to_string()),
                model_path.unwrap_or("unknown")
            );
        }
    }
    eprintln!("[doctor] /props -> {props_summary}");

    // 3. GET /v1/models
    let mut models_summary = "unknown".to_string();
    if let Ok((status, val)) = get_json_or_text(&client, "/v1/models").await {
        if status == 200 {
            if let Some(first_id) = val
                .get("data")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|m| m.get("id"))
                .and_then(Value::as_str)
            {
                caps.model_id = Some(first_id.to_string());
                models_summary = first_id.to_string();
            } else {
                models_summary = compact_json(&val);
            }
        }
    }
    eprintln!("[doctor] /v1/models -> {models_summary}");

    // 4. GET /slots — фактические поля, n_parallel, n_ctx, kv_unified
    let mut slot_field_names = "unknown".to_string();
    let mut slot_state_semantics = "unknown".to_string();
    match get_json_or_text(&client, "/slots").await {
        Ok((200, val)) => {
            caps.slots_endpoint = CapabilityState::Supported;
            if let Some(arr) = val.as_array() {
                let n_parallel = arr.len() as u32;
                caps.n_parallel = Some(n_parallel);
                if let Some(first) = arr.first().and_then(Value::as_object) {
                    let keys: Vec<String> = first.keys().cloned().collect();
                    slot_field_names = keys.join(", ");

                    let is_proc = first.get("is_processing");
                    let state_val = first.get("state");
                    slot_state_semantics = format!(
                        "is_processing={:?}, state={:?}",
                        is_proc, state_val
                    );

                    if let Some(n_ctx_slot) = first.get("n_ctx").and_then(Value::as_u64) {
                        caps.n_ctx_per_slot = Some(n_ctx_slot as u32);
                    }
                    if let Some(kv_u) = first
                        .get("kv_unified")
                        .or_else(|| first.get("is_kv_unified"))
                        .and_then(Value::as_bool)
                    {
                        caps.kv_unified = Some(kv_u);
                    }
                }
                if let Some(per_slot) = caps.n_ctx_per_slot {
                    caps.n_ctx_total = Some(match caps.kv_unified {
                        Some(true) => per_slot,
                        _ => per_slot.saturating_mul(n_parallel),
                    });
                }
            }
        }
        Ok((status, _)) => {
            caps.slots_endpoint = CapabilityState::Unsupported;
            slot_state_semantics = format!("HTTP {status}");
        }
        Err(_) => {
            caps.slots_endpoint = CapabilityState::Unknown;
        }
    }
    eprintln!(
        "[doctor] /slots -> status={}, n_parallel={:?}, n_ctx_per_slot={:?}, fields=[{}]",
        caps.slots_endpoint.as_str(),
        caps.n_parallel,
        caps.n_ctx_per_slot,
        slot_field_names
    );

    // 5. POST /tokenize
    caps.tokenize = probe_tokenize(&client).await;
    eprintln!("[doctor] /tokenize -> {}", caps.tokenize.as_str());

    // 6. GET /metrics
    caps.metrics_endpoint = match get_json_or_text(&client, "/metrics").await {
        Ok((200, _)) => CapabilityState::Supported,
        Ok(_) => CapabilityState::Unsupported,
        Err(_) => CapabilityState::Unknown,
    };
    eprintln!("[doctor] /metrics -> {}", caps.metrics_endpoint.as_str());

    // 7. Пробный запрос: reasoning_content (при дефолтном thinking) и отключение через chat_template_kwargs.enable_thinking = false
    let (reasoning_state, thinking_disable_state, thinking_disable_details) =
        probe_reasoning_and_disable_thinking(&gate).await;
    caps.reasoning_content = reasoning_state;
    caps.enable_thinking_param = thinking_disable_state;
    eprintln!(
        "[doctor] reasoning_content={}, enable_thinking_param={} ({})",
        caps.reasoning_content.as_str(),
        caps.enable_thinking_param.as_str(),
        thinking_disable_details
    );

    // 8. Пробный запрос: tool calls в /v1/chat/completions
    let (tc_state, tool_calls_details) = probe_tool_calls(&gate).await;
    caps.tool_calls = tc_state;
    eprintln!(
        "[doctor] tool_calls={} ({})",
        caps.tool_calls.as_str(),
        tool_calls_details
    );

    // 9. Пробный запрос: response_format json_schema в /v1/chat/completions
    let (chat_schema_state, chat_json_schema_details) = probe_chat_json_schema(&gate).await;
    caps.chat_json_schema = chat_schema_state;
    eprintln!(
        "[doctor] chat_json_schema={} ({})",
        caps.chat_json_schema.as_str(),
        chat_json_schema_details
    );

    // 10. Пробный запрос: json_schema в /completion
    let (comp_schema_state, completion_json_schema_details) =
        probe_completion_json_schema(&client).await;
    caps.completion_json_schema = comp_schema_state;
    eprintln!(
        "[doctor] completion_json_schema={} ({})",
        caps.completion_json_schema.as_str(),
        completion_json_schema_details
    );

    // 11. VRAM через NVML и RAM процесса
    let vram = sample_gpu_vram_used_bytes();
    let vram_total_mb = vram.map(|(tot, _)| tot / (1024 * 1024));
    let vram_used_mb = vram.map(|(_, used)| used / (1024 * 1024));
    let process_rss_mb = sample_current_process_rss_bytes().map(|b| b / (1024 * 1024));

    // 12. Потоковый SHA-256 файла GGUF с кэшем по (path, size, mtime)
    let (gguf_path_display, gguf_size_bytes, gguf_sha256) = match &loaded.app.llm.model_gguf_path {
        Some(p) => compute_or_load_gguf_sha256(p, &loaded.app.paths.cache_dir),
        None => ("unknown (not configured)".to_string(), None, "unknown".to_string()),
    };

    caps.server_version = if llama_server_version == "unknown" {
        None
    } else {
        Some(llama_server_version.clone())
    };

    let report = DoctorReportData {
        checked_at,
        rustc_version,
        os_arch,
        llama_server_version,
        base_url: loaded.app.llm.base_url.clone(),
        health_status,
        props_summary,
        models_summary,
        slot_field_names,
        slot_state_semantics,
        capabilities: caps,
        thinking_disable_details,
        chat_json_schema_details,
        completion_json_schema_details,
        tool_calls_details,
        gguf_path_display,
        gguf_size_bytes,
        gguf_sha256,
        vram_total_mb,
        vram_used_mb,
        process_rss_mb,
    };

    write_compatibility_doc(&loaded.app.paths.compatibility_doc_path, &report)?;
    println!(
        "Compatibility passport written to {}",
        loaded.app.paths.compatibility_doc_path.display()
    );
    Ok(())
}

fn detect_rustc_version() -> String {
    Command::new("rustc")
        .arg("--version")
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "unknown".to_string())
}

fn detect_llama_server_exe_version(exe_path: &Path) -> Option<String> {
    if !exe_path.exists() {
        return None;
    }
    let out = Command::new(exe_path).arg("--version").output().ok()?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let first_line = combined
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    Some(first_line.to_string())
}

async fn get_json_or_text(
    client: &LlamaHttpClient,
    path: &str,
) -> Result<(u16, Value), String> {
    let url = client.endpoint_url(path);
    let resp = client
        .http()
        .get(&url)
        .timeout(Duration::from_millis(client.config().connect_timeout_ms))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    let val = serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text));
    Ok((status, val))
}

async fn probe_tokenize(client: &LlamaHttpClient) -> CapabilityState {
    let url = client.endpoint_url("/tokenize");
    let resp = client
        .http()
        .post(&url)
        .timeout(Duration::from_millis(client.config().connect_timeout_ms))
        .json(&json!({ "content": "Проверка токенизации Jarvis" }))
        .send()
        .await;

    match resp {
        Ok(r) if r.status().is_success() => {
            if let Ok(val) = r.json::<Value>().await {
                if val.get("tokens").and_then(Value::as_array).is_some() {
                    return CapabilityState::Supported;
                }
            }
            CapabilityState::Unsupported
        }
        Ok(_) => CapabilityState::Unsupported,
        Err(_) => CapabilityState::Unknown,
    }
}

async fn probe_reasoning_and_disable_thinking(
    gate: &LlmPermitGate,
) -> (CapabilityState, CapabilityState, String) {
    // 1. Запрос с дефолтным thinking (enable_thinking = Some(true))
    let mut req_think = LlmRequest::new_simple_user("Ответь одним словом: да", Some(true));
    req_think.options.max_tokens = Some(96);
    req_think.options.temperature = Some(0.0);

    let mut saw_reasoning_with_think = false;
    let res_think = gate
        .execute_exclusive(req_think, CancellationToken::new(), |ev| {
            if matches!(ev, LlmEvent::ReasoningDelta(s) if !s.is_empty()) {
                saw_reasoning_with_think = true;
            }
        })
        .await;

    // 2. Запрос с отключённым thinking (chat_template_kwargs.enable_thinking = false)
    let mut req_nothink = LlmRequest::new_simple_user("Ответь одним словом: да", Some(false));
    req_nothink.options.max_tokens = Some(32);
    req_nothink.options.temperature = Some(0.0);

    let mut saw_reasoning_when_disabled = false;
    let mut saw_content_when_disabled = false;
    let res_nothink = gate
        .execute_exclusive(req_nothink, CancellationToken::new(), |ev| match ev {
            LlmEvent::ReasoningDelta(s) if !s.is_empty() => {
                saw_reasoning_when_disabled = true;
            }
            LlmEvent::ContentDelta(s) if !s.is_empty() => {
                saw_content_when_disabled = true;
            }
            _ => {}
        })
        .await;

    let reasoning_state = match res_think {
        Ok(_) if saw_reasoning_with_think => CapabilityState::Supported,
        Ok(_) => CapabilityState::Unsupported,
        Err(_) => CapabilityState::Unknown,
    };

    let (disable_state, details) = match res_nothink {
        Ok(_) if !saw_reasoning_when_disabled && saw_content_when_disabled => (
            CapabilityState::Supported,
            "chat_template_kwargs.enable_thinking=false suppressed reasoning_content and produced direct content".to_string(),
        ),
        Ok(_) if saw_reasoning_when_disabled => (
            CapabilityState::Unsupported,
            "reasoning deltas still emitted despite enable_thinking=false".to_string(),
        ),
        Ok(_) => (
            CapabilityState::Unknown,
            "completed without reasoning or content delta".to_string(),
        ),
        Err(e) => (CapabilityState::Unknown, format!("probe failed: {e}")),
    };

    (reasoning_state, disable_state, details)
}

async fn probe_tool_calls(gate: &LlmPermitGate) -> (CapabilityState, String) {
    let mut req = LlmRequest::new_simple_user(
        "Вызови функцию get_current_time без аргументов.",
        Some(false),
    );
    req.options.max_tokens = Some(128);
    req.options.temperature = Some(0.0);
    req.options.tools = Some(vec![json!({
        "type": "function",
        "function": {
            "name": "get_current_time",
            "description": "Возвращает текущее локальное время",
            "parameters": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }
    })]);

    let mut assembled_count = 0usize;
    let mut saw_tool_delta = false;
    let res = gate
        .execute_exclusive(req, CancellationToken::new(), |ev| match ev {
            LlmEvent::ToolCallDelta { .. } => {
                saw_tool_delta = true;
            }
            LlmEvent::Finished { tool_calls, .. } => {
                assembled_count = tool_calls.len();
            }
            _ => {}
        })
        .await;

    match res {
        Ok(_) if assembled_count > 0 || saw_tool_delta => (
            CapabilityState::Supported,
            format!("assembled {assembled_count} tool call(s)"),
        ),
        Ok(_) => (
            CapabilityState::Unsupported,
            "request succeeded but model returned plain content instead of tool_calls".to_string(),
        ),
        Err(LlmError::Protocol(msg)) => (CapabilityState::Unsupported, msg),
        Err(e) => (CapabilityState::Unknown, format!("probe error: {e}")),
    }
}

async fn probe_chat_json_schema(gate: &LlmPermitGate) -> (CapabilityState, String) {
    let schema = json!({
        "type": "object",
        "properties": {
            "ok": { "type": "boolean" }
        },
        "required": ["ok"],
        "additionalProperties": false
    });

    let mut req = LlmRequest::new_simple_user(
        "Верни JSON с полем ok = true.",
        Some(false),
    );
    req.options.max_tokens = Some(64);
    req.options.temperature = Some(0.0);
    req.options.json_schema = Some(schema);

    let mut collected = String::new();
    let res = gate
        .execute_exclusive(req, CancellationToken::new(), |ev| {
            if let LlmEvent::ContentDelta(s) = ev {
                collected.push_str(s);
            }
        })
        .await;

    match res {
        Ok(_) => match serde_json::from_str::<Value>(collected.trim()) {
            Ok(v) if v.get("ok").and_then(Value::as_bool).is_some() => (
                CapabilityState::Supported,
                format!("valid JSON returned: {}", collected.trim()),
            ),
            Ok(v) => (
                CapabilityState::Unsupported,
                format!("JSON did not match required field 'ok': {v}"),
            ),
            Err(e) => (
                CapabilityState::Unsupported,
                format!("non-JSON output '{}': {e}", collected.trim()),
            ),
        },
        Err(LlmError::Protocol(msg)) => (CapabilityState::Unsupported, msg),
        Err(e) => (CapabilityState::Unknown, format!("probe error: {e}")),
    }
}

async fn probe_completion_json_schema(client: &LlamaHttpClient) -> (CapabilityState, String) {
    let url = client.endpoint_url("/completion");
    let schema = json!({
        "type": "object",
        "properties": {
            "ok": { "type": "boolean" }
        },
        "required": ["ok"],
        "additionalProperties": false
    });

    let body = json!({
        "prompt": "Return JSON {\"ok\": true}: ",
        "n_predict": 32,
        "temperature": 0.0,
        "stream": false,
        "json_schema": schema
    });

    let resp = client
        .http()
        .post(&url)
        .timeout(Duration::from_millis(client.config().read_timeout_ms))
        .json(&body)
        .send()
        .await;

    match resp {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(val) => {
                let content = val
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim();
                match serde_json::from_str::<Value>(content) {
                    Ok(parsed) if parsed.get("ok").and_then(Value::as_bool).is_some() => (
                        CapabilityState::Supported,
                        format!("valid JSON from /completion: {content}"),
                    ),
                    _ => (
                        CapabilityState::Unsupported,
                        format!("unexpected /completion content: {content}"),
                    ),
                }
            }
            Err(e) => (CapabilityState::Unsupported, format!("invalid response JSON: {e}")),
        },
        Ok(r) => (
            CapabilityState::Unsupported,
            format!("HTTP {}", r.status().as_u16()),
        ),
        Err(e) => (CapabilityState::Unknown, format!("request failed: {e}")),
    }
}

fn compute_or_load_gguf_sha256(
    gguf_path: &Path,
    cache_dir: &Path,
) -> (String, Option<u64>, String) {
    let display_path = gguf_path.display().to_string();
    let meta = match fs::metadata(gguf_path) {
        Ok(m) => m,
        Err(e) => {
            return (
                format!("{display_path} (not accessible: {e})"),
                None,
                "unknown".to_string(),
            );
        }
    };

    let size_bytes = meta.len();
    let mtime_unix_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let canonical_key = fs::canonicalize(gguf_path)
        .unwrap_or_else(|_| gguf_path.to_path_buf())
        .display()
        .to_string();

    let cache_file_path = cache_dir.join("gguf_sha256_cache.json");
    let mut cache_data: GgufHashCacheFile = fs::read_to_string(&cache_file_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    if let Some(hit) = cache_data.entries.get(&canonical_key) {
        if hit.size_bytes == size_bytes && hit.mtime_unix_secs == mtime_unix_secs {
            eprintln!(
                "[doctor] GGUF SHA-256 loaded from cache ({} MB): {}",
                size_bytes / (1024 * 1024),
                hit.sha256
            );
            return (display_path, Some(size_bytes), hit.sha256.clone());
        }
    }

    let mut file = match File::open(gguf_path) {
        Ok(f) => f,
        Err(e) => {
            return (
                format!("{display_path} (open error: {e})"),
                Some(size_bytes),
                "unknown".to_string(),
            );
        }
    };

    eprintln!(
        "[doctor] computing streaming SHA-256 for {} ({} MB)...",
        display_path,
        size_bytes / (1024 * 1024)
    );

    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 8 * 1024 * 1024]; // 8 МБ буфер без загрузки 5+ ГБ в RAM
    let mut processed: u64 = 0;
    let mut last_report = Instant::now();

    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                return (
                    format!("{display_path} (read error: {e})"),
                    Some(size_bytes),
                    "unknown".to_string(),
                );
            }
        };
        hasher.update(&buf[..n]);
        processed += n as u64;

        if last_report.elapsed() >= Duration::from_millis(500) && size_bytes > 0 {
            let pct = (processed * 100) / size_bytes;
            eprintln!(
                "[doctor] SHA-256 progress: {pct}% ({} / {} MB)",
                processed / (1024 * 1024),
                size_bytes / (1024 * 1024)
            );
            last_report = Instant::now();
        }
    }

    let digest_hex = format!("{:x}", hasher.finalize());
    eprintln!("[doctor] GGUF SHA-256 = {digest_hex}");

    cache_data.entries.insert(
        canonical_key.clone(),
        GgufHashCacheEntry {
            path: canonical_key,
            size_bytes,
            mtime_unix_secs,
            sha256: digest_hex.clone(),
        },
    );

    if fs::create_dir_all(cache_dir).is_ok() {
        if let Ok(json_str) = serde_json::to_string_pretty(&cache_data) {
            let _ = fs::write(&cache_file_path, json_str);
        }
    }

    (display_path, Some(size_bytes), digest_hex)
}

fn compact_json(val: &Value) -> String {
    let s = serde_json::to_string(val).unwrap_or_else(|_| "unknown".to_string());
    if s.chars().count() > 160 {
        let head: String = s.chars().take(160).collect();
        format!("{head}...")
    } else {
        s
    }
}

fn write_compatibility_doc(path: &Path, r: &DoctorReportData) -> Result<(), AppError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let existing_dep_section = fs::read_to_string(path)
        .ok()
        .and_then(|old| {
            old.find("## 5. Проверка совместной сборки тяжёлых зависимостей")
                .map(|idx| old[idx..].to_string())
        })
        .unwrap_or_else(|| {
            "## 5. Проверка совместной сборки тяжёлых зависимостей (tools/dep_probe)\n\n- Статус: `pending` (заполняется после запуска `cargo build --release` в `tools/dep_probe`).\n".to_string()
        });

    let doc = format!(
        "# Паспорт совместимости Jarvis (COMPATIBILITY)\n\n\
        Сформировано командой `jarvis doctor`: `{checked_at}`\n\n\
        ## 1. Инструментарий и ОС\n\n\
        | Параметр | Значение |\n\
        | :--- | :--- |\n\
        | Версия Rust (`rustc`) | `{rustc}` |\n\
        | ОС и архитектура | `{os_arch}` |\n\
        | Версия / commit `llama-server` | `{llama_ver}` |\n\
        | Проверенный API endpoint | `{base_url}` |\n\
        | Статус `GET /health` | `{health}` |\n\
        | Сводка `GET /props` | `{props}` |\n\n\
        ## 2. Модель и аппаратные ресурсы\n\n\
        | Параметр | Значение |\n\
        | :--- | :--- |\n\
        | Идентификатор модели (`/v1/models`) | `{model_id}` |\n\
        | Локальный путь GGUF | `{gguf_path}` |\n\
        | Размер GGUF (байт) | `{gguf_size}` |\n\
        | SHA-256 GGUF | `{gguf_sha256}` |\n\
        | VRAM (после загрузки модели, NVML) | `total = {vram_tot}, used = {vram_used}` |\n\
        | RAM процесса `jarvis.exe` | `{rss}` |\n\n\
        ## 3. Контекст и слоты (`GET /slots`)\n\n\
        | Параметр | Значение |\n\
        | :--- | :--- |\n\
        | Доступность `GET /slots` | `{slots_ep}` |\n\
        | Число слотов (`n_parallel`) | `{n_parallel}` |\n\
        | Контекст на слот (`n_ctx_per_slot`) | `{n_ctx_slot}` |\n\
        | Общий контекст (`n_ctx_total`) | `{n_ctx_total}` |\n\
        | `kv_unified` | `{kv_unified}` |\n\
        | Фактические поля элемента `/slots` | `{slot_fields}` |\n\
        | Семантика состояния слота | `{slot_semantics}` |\n\n\
        ## 4. Проверенные возможности API\n\n\
        | Возможность | Статус | Примечание |\n\
        | :--- | :--- | :--- |\n\
        | Tokenization (`POST /tokenize`) | `{tokenize}` | Для `token_budget` этапа 3 |\n\
        | Отдельное поле `reasoning_content` | `{reasoning}` | В `/v1/chat/completions` |\n\
        | Отключение thinking (`chat_template_kwargs.enable_thinking`) | `{enable_thinking}` | `{thinking_details}` |\n\
        | Tool calls (`/v1/chat/completions`) | `{tool_calls}` | `{tool_details}` |\n\
        | `response_format` `json_schema` (`/v1/chat/completions`) | `{chat_schema}` | `{chat_schema_details}` |\n\
        | `json_schema` (`/completion`) | `{comp_schema}` | `{comp_schema_details}` |\n\
        | Metrics (`GET /metrics`) | `{metrics_ep}` | Prometheus/серверные метрики |\n\n\
        {dep_section}",
        checked_at = r.checked_at,
        rustc = r.rustc_version,
        os_arch = r.os_arch,
        llama_ver = r.llama_server_version,
        base_url = r.base_url,
        health = r.health_status,
        props = r.props_summary,
        model_id = r
            .capabilities
            .model_id
            .as_deref()
            .unwrap_or(&r.models_summary),
        gguf_path = r.gguf_path_display,
        gguf_size = r
            .gguf_size_bytes
            .map(|v| v.to_string())
            .unwrap_or_else(|| "unknown".to_string()),
        gguf_sha256 = r.gguf_sha256,
        vram_tot = r
            .vram_total_mb
            .map(|v| format!("{v} MiB"))
            .unwrap_or_else(|| "unknown".to_string()),
        vram_used = r
            .vram_used_mb
            .map(|v| format!("{v} MiB"))
            .unwrap_or_else(|| "unknown".to_string()),
        rss = r
            .process_rss_mb
            .map(|v| format!("{v} MiB"))
            .unwrap_or_else(|| "unknown".to_string()),
        slots_ep = r.capabilities.slots_endpoint.as_str(),
        n_parallel = r
            .capabilities
            .n_parallel
            .map(|v| v.to_string())
            .unwrap_or_else(|| "unknown".to_string()),
        n_ctx_slot = r
            .capabilities
            .n_ctx_per_slot
            .map(|v| v.to_string())
            .unwrap_or_else(|| "unknown".to_string()),
        n_ctx_total = r
            .capabilities
            .n_ctx_total
            .map(|v| v.to_string())
            .unwrap_or_else(|| "unknown".to_string()),
        kv_unified = r
            .capabilities
            .kv_unified
            .map(|v| v.to_string())
            .unwrap_or_else(|| "unknown".to_string()),
        slot_fields = r.slot_field_names,
        slot_semantics = r.slot_state_semantics,
        tokenize = r.capabilities.tokenize.as_str(),
        reasoning = r.capabilities.reasoning_content.as_str(),
        enable_thinking = r.capabilities.enable_thinking_param.as_str(),
        thinking_details = r.thinking_disable_details,
        tool_calls = r.capabilities.tool_calls.as_str(),
        tool_details = r.tool_calls_details,
        chat_schema = r.capabilities.chat_json_schema.as_str(),
        chat_schema_details = r.chat_json_schema_details,
        comp_schema = r.capabilities.completion_json_schema.as_str(),
        comp_schema_details = r.completion_json_schema_details,
        metrics_ep = r.capabilities.metrics_endpoint.as_str(),
        dep_section = existing_dep_section,
    );

    fs::write(path, doc)?;
    Ok(())
}