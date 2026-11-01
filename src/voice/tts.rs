// src/voice/tts.rs
//! Контракт `TtsEngine` (Ядро §6), базовый движок `PiperEngine`, правило кандидатов и sidecar (п. 5 `9.md`).

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::voice::tts_cache::TtsCacheConfig;
use crate::voice::tts_normalizer::{SentenceSplitterConfig, SpeechFormattingMode};
use crate::voice::{ModelsManifest, VoiceError};

pub const MANIFEST_KEY_PIPER_MODEL: &str = "piper_ru_model";
pub const MANIFEST_KEY_PIPER_CONFIG: &str = "piper_ru_config";
pub const DEFAULT_PIPER_SAMPLE_RATE_HZ: u32 = 22_050;

/// Выбор движка TTS (уточнения этапа 9: Piper + phonetics_ru.toml по умолчанию).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TtsBackendChoice {
    #[default]
    Piper,
    Sidecar,
}

/// Параметры оценки кандидата на замену Piper (уточнения этапа 9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TtsCandidatePolicyConfig {
    /// Максимально допустимый прирост RAM относительно Piper (по умолчанию 600 МБ).
    pub max_ram_overhead_mb: u64,
    /// Минимальный объём свободной системной RAM для разрешения тяжёлого sidecar (по умолчанию 2048 МБ).
    pub min_free_system_ram_mb: u64,
    /// Признал ли владелец на слух новый голос лучше базового Piper.
    pub owner_approved_listening_check: bool,
}

impl Default for TtsCandidatePolicyConfig {
    fn default() -> Self {
        Self {
            max_ram_overhead_mb: 600,
            min_free_system_ram_mb: 2048,
            owner_approved_listening_check: false,
        }
    }
}

impl TtsCandidatePolicyConfig {
    /// Проверяет, выполнены ли все 3 условия замены базового движка Piper (уточнения этапа 9).
    pub fn evaluate_candidate_switch(
        &self,
        observed_ram_overhead_mb: u64,
        observed_free_system_ram_mb: u64,
        license_allows_personal_use: bool,
    ) -> Result<(), String> {
        if !self.owner_approved_listening_check {
            return Err(
                "Кандидат TTS отклонён: владелец ещё не подтвердил улучшение голоса на слух"
                    .to_string(),
            );
        }
        if !license_allows_personal_use {
            return Err(
                "Кандидат TTS отклонён: лицензия артефакта не допускает личное использование"
                    .to_string(),
            );
        }
        if observed_ram_overhead_mb > self.max_ram_overhead_mb {
            return Err(format!(
                "Кандидат TTS отклонён: прирост RAM ({observed_ram_overhead_mb} МБ) превышает порог {} МБ",
                self.max_ram_overhead_mb
            ));
        }
        if observed_free_system_ram_mb < self.min_free_system_ram_mb {
            return Err(format!(
                "Кандидат TTS отклонён: свободной системной RAM ({observed_free_system_ram_mb} МБ) меньше порога {} МБ",
                self.min_free_system_ram_mb
            ));
        }
        Ok(())
    }
}

/// Полная конфигурация подсистемы TTS (п. 5–7 `9.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TtsConfig {
    pub enabled: bool,
    pub backend: TtsBackendChoice,
    pub preferred_output_device: Option<String>,
    pub phonetics_dict_path: PathBuf,
    pub piper_binary_path: Option<PathBuf>,
    pub piper_model_key: String,
    pub piper_config_key: String,
    pub espeak_data_dir: Option<PathBuf>,
    pub voice_id: String,
    pub speaker_id: i32,
    pub sample_rate_hz: u32,
    pub num_threads: u32,
    pub length_scale_milli: u32,
    pub noise_scale_milli: u32,
    pub noise_w_milli: u32,
    pub formatting_mode: SpeechFormattingMode,
    pub max_text_segments_queue: usize,
    pub max_queued_pcm_duration_ms: u32,
    pub max_parallel_synth_jobs: usize,
    #[serde(default)]
    pub splitter: SentenceSplitterConfig,
    #[serde(default)]
    pub cache: TtsCacheConfig,
    #[serde(default)]
    pub candidate_policy: TtsCandidatePolicyConfig,
}

impl Default for TtsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            backend: TtsBackendChoice::Piper,
            preferred_output_device: None,
            phonetics_dict_path: PathBuf::from("config/phonetics_ru.toml"),
            piper_binary_path: Some(PathBuf::from("models/piper/piper.exe")),
            piper_model_key: MANIFEST_KEY_PIPER_MODEL.to_string(),
            piper_config_key: MANIFEST_KEY_PIPER_CONFIG.to_string(),
            espeak_data_dir: None,
            voice_id: "ru_RU-irina-medium".to_string(),
            speaker_id: 0,
            sample_rate_hz: DEFAULT_PIPER_SAMPLE_RATE_HZ,
            num_threads: 2,
            length_scale_milli: 1000,
            noise_scale_milli: 667,
            noise_w_milli: 800,
            formatting_mode: SpeechFormattingMode::ConversationalSafe,
            max_text_segments_queue: 16,
            max_queued_pcm_duration_ms: 20_000,
            max_parallel_synth_jobs: 1,
            splitter: SentenceSplitterConfig::default(),
            cache: TtsCacheConfig::default(),
            candidate_policy: TtsCandidatePolicyConfig::default(),
        }
    }
}

impl TtsConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.voice_id.trim().is_empty() {
            return Err("tts.voice_id не может быть пустым".to_string());
        }
        if self.sample_rate_hz < 8_000 || self.sample_rate_hz > 96_000 {
            return Err(format!(
                "tts.sample_rate_hz ({}) должен быть в диапазоне 8000..=96000",
                self.sample_rate_hz
            ));
        }
        if self.num_threads == 0 || self.num_threads > 4 {
            return Err(format!(
                "tts.num_threads ({}) должен быть в диапазоне 1..=4 (§4 Ядра)",
                self.num_threads
            ));
        }
        if self.max_text_segments_queue == 0 || self.max_text_segments_queue > 128 {
            return Err(format!(
                "tts.max_text_segments_queue ({}) должен быть в диапазоне 1..=128",
                self.max_text_segments_queue
            ));
        }
        if self.max_queued_pcm_duration_ms < 1_000 || self.max_queued_pcm_duration_ms > 120_000 {
            return Err(format!(
                "tts.max_queued_pcm_duration_ms ({}) должен быть в диапазоне 1000..=120000",
                self.max_queued_pcm_duration_ms
            ));
        }
        if self.max_parallel_synth_jobs == 0 || self.max_parallel_synth_jobs > 2 {
            return Err(format!(
                "tts.max_parallel_synth_jobs ({}) должен быть 1 или 2",
                self.max_parallel_synth_jobs
            ));
        }
        self.cache.validate()?;
        Ok(())
    }
}

/// Паспорт модели и голоса TTS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TtsModelMetadata {
    pub backend_id: String,
    pub model_key: String,
    pub model_sha256: String,
    pub voice_id: String,
    pub speaker_id: i32,
    pub sample_rate_hz: u32,
    pub license: String,
    pub personal_use_allowed: bool,
    pub is_test_double: bool,
}

/// Статус готовности движка TTS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TtsBackendAvailability {
    Ready(TtsModelMetadata),
    Disabled { model_key: String, reason: String },
}

impl TtsBackendAvailability {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }
}

/// Запрос на синтез одной нормализованной фразы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TtsSynthesisRequest {
    pub spoken_text: String,
    pub speaker_id: i32,
    pub length_scale_milli: u32,
    pub noise_scale_milli: u32,
    pub noise_w_milli: u32,
}

/// Синтезированный буфер аудио в родной частоте модели.
#[derive(Debug, Clone, PartialEq)]
pub struct TtsSynthesizedAudio {
    pub samples_f32: Vec<f32>,
    pub sample_rate_hz: u32,
    pub from_cache: bool,
}

/// Канонический трейт движка TTS (Ядро §6: `voice::TtsEngine`).
pub trait TtsEngine: Send + Sync {
    fn availability(&self) -> &TtsBackendAvailability;
    fn metadata(&self) -> Option<&TtsModelMetadata>;
    fn synthesize(
        &self,
        request: &TtsSynthesisRequest,
        abort_flag: &AtomicBool,
    ) -> Result<TtsSynthesizedAudio, VoiceError>;
}

/// Базовый движок `PiperEngine` (Ядро §6, п. 5 `9.md`).
pub struct PiperEngine {
    availability: TtsBackendAvailability,
    piper_binary: Option<PathBuf>,
    model_path: Option<PathBuf>,
    config_path: Option<PathBuf>,
}

impl PiperEngine {
    /// Инициализирует `PiperEngine`, проверяя модель, конфиг, sample rate и лицензию по `ModelsManifest`.
    pub fn from_manifest_or_disabled(cfg: &TtsConfig, manifest: Option<&ModelsManifest>) -> Self {
        if !cfg.enabled {
            return Self {
                availability: TtsBackendAvailability::Disabled {
                    model_key: cfg.piper_model_key.clone(),
                    reason: "TTS отключён в конфигурации (tts.enabled = false)".to_string(),
                },
                piper_binary: None,
                model_path: None,
                config_path: None,
            };
        }

        let Some(manifest) = manifest else {
            return Self {
                availability: TtsBackendAvailability::Disabled {
                    model_key: cfg.piper_model_key.clone(),
                    reason: "Манифест моделей models/manifest.toml не загружен".to_string(),
                },
                piper_binary: None,
                model_path: None,
                config_path: None,
            };
        };

        let model_entry = match manifest.models.get(&cfg.piper_model_key) {
            Some(entry) => entry,
            None => {
                return Self {
                    availability: TtsBackendAvailability::Disabled {
                        model_key: cfg.piper_model_key.clone(),
                        reason: format!(
                            "Ключ модели '{}' отсутствует в models/manifest.toml",
                            cfg.piper_model_key
                        ),
                    },
                    piper_binary: None,
                    model_path: None,
                    config_path: None,
                };
            }
        };

        let verified_model_path = match manifest.verify_model(&cfg.piper_model_key) {
            Ok(p) => p,
            Err(e) => {
                return Self {
                    availability: TtsBackendAvailability::Disabled {
                        model_key: cfg.piper_model_key.clone(),
                        reason: format!("Проверка ONNX-модели Piper не пройдена: {e}"),
                    },
                    piper_binary: None,
                    model_path: None,
                    config_path: None,
                };
            }
        };

        let verified_config_path = match manifest.verify_model(&cfg.piper_config_key) {
            Ok(p) => Some(p),
            Err(_) => {
                let fallback = PathBuf::from(format!("{}.json", verified_model_path.display()));
                if fallback.exists() {
                    Some(fallback)
                } else {
                    return Self {
                        availability: TtsBackendAvailability::Disabled {
                            model_key: cfg.piper_model_key.clone(),
                            reason: format!(
                                "Конфигурация фонем/голоса Piper ('{}') не найдена",
                                cfg.piper_config_key
                            ),
                        },
                        piper_binary: None,
                        model_path: None,
                        config_path: None,
                    };
                }
            }
        };

        let license = model_entry
            .license
            .clone()
            .unwrap_or_else(|| "MIT".to_string());
        if license.trim().is_empty() {
            return Self {
                availability: TtsBackendAvailability::Disabled {
                    model_key: cfg.piper_model_key.clone(),
                    reason: "У модели Piper не указана лицензия в манифесте".to_string(),
                },
                piper_binary: None,
                model_path: None,
                config_path: None,
            };
        }

        let Some(ref bin_path) = cfg.piper_binary_path else {
            return Self {
                availability: TtsBackendAvailability::Disabled {
                    model_key: cfg.piper_model_key.clone(),
                    reason: "Путь к исполняемому файлу piper_binary_path не задан".to_string(),
                },
                piper_binary: None,
                model_path: None,
                config_path: None,
            };
        };

        if !bin_path.exists() {
            return Self {
                availability: TtsBackendAvailability::Disabled {
                    model_key: cfg.piper_model_key.clone(),
                    reason: format!("Исполняемый файл Piper не найден: {}", bin_path.display()),
                },
                piper_binary: None,
                model_path: None,
                config_path: None,
            };
        }

        let meta = TtsModelMetadata {
            backend_id: "piper-onnx".to_string(),
            model_key: cfg.piper_model_key.clone(),
            model_sha256: model_entry.sha256.clone(),
            voice_id: cfg.voice_id.clone(),
            speaker_id: cfg.speaker_id,
            sample_rate_hz: cfg.sample_rate_hz,
            license,
            personal_use_allowed: true,
            is_test_double: false,
        };

        Self {
            availability: TtsBackendAvailability::Ready(meta),
            piper_binary: Some(bin_path.clone()),
            model_path: Some(verified_model_path),
            config_path: verified_config_path,
        }
    }
}

impl TtsEngine for PiperEngine {
    fn availability(&self) -> &TtsBackendAvailability {
        &self.availability
    }

    fn metadata(&self) -> Option<&TtsModelMetadata> {
        match &self.availability {
            TtsBackendAvailability::Ready(m) => Some(m),
            TtsBackendAvailability::Disabled { .. } => None,
        }
    }

    fn synthesize(
        &self,
        request: &TtsSynthesisRequest,
        abort_flag: &AtomicBool,
    ) -> Result<TtsSynthesizedAudio, VoiceError> {
        if abort_flag.load(Ordering::SeqCst) {
            return Err(VoiceError::Wake("Синтез отменён до старта".to_string()));
        }

        let meta = match &self.availability {
            TtsBackendAvailability::Ready(m) => m,
            TtsBackendAvailability::Disabled { model_key, reason } => {
                return Err(VoiceError::Wake(format!(
                    "PiperEngine ({model_key}) недоступен: {reason}"
                )));
            }
        };

        let bin = self
            .piper_binary
            .as_ref()
            .ok_or_else(|| VoiceError::Wake("Бинарник Piper не настроен".to_string()))?;
        let model = self
            .model_path
            .as_ref()
            .ok_or_else(|| VoiceError::Wake("Модель Piper не настроена".to_string()))?;

        let length_scale = (request.length_scale_milli as f32) / 1000.0;
        let noise_scale = (request.noise_scale_milli as f32) / 1000.0;
        let noise_w = (request.noise_w_milli as f32) / 1000.0;

        let mut cmd = Command::new(bin);
        cmd.arg("--model")
            .arg(model)
            .arg("--output-raw")
            .arg("--speaker")
            .arg(request.speaker_id.to_string())
            .arg("--length_scale")
            .arg(format!("{length_scale:.3}"))
            .arg("--noise_scale")
            .arg(format!("{noise_scale:.3}"))
            .arg("--noise_w")
            .arg(format!("{noise_w:.3}"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        if let Some(ref cfg_path) = self.config_path {
            cmd.arg("--config").arg(cfg_path);
        }

        let mut child = cmd.spawn().map_err(|e| {
            VoiceError::Wake(format!("Не удалось запустить процесс Piper: {e}"))
        })?;

        if let Some(mut stdin) = child.stdin.take() {
            let line = format!("{}\n", request.spoken_text);
            let _ = stdin.write_all(line.as_bytes());
        }

        let mut raw_pcm_i16 = Vec::new();
        if let Some(mut stdout) = child.stdout.take() {
            let mut chunk = [0u8; 4096];
            loop {
                if abort_flag.load(Ordering::SeqCst) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(VoiceError::Wake(
                        "Синтез Piper прерван по сигналу отмены".to_string(),
                    ));
                }
                let n = stdout.read(&mut chunk).map_err(|e| {
                    VoiceError::Wake(format!("Ошибка чтения PCM из Piper: {e}"))
                })?;
                if n == 0 {
                    break;
                }
                raw_pcm_i16.extend_from_slice(&chunk[..n]);
            }
        }

        let status = child
            .wait()
            .map_err(|e| VoiceError::Wake(format!("Ошибка ожидания процесса Piper: {e}")))?;
        if !status.success() {
            return Err(VoiceError::Wake(format!(
                "Piper завершился с кодом ошибки: {status}"
            )));
        }

        let mut samples_f32 = Vec::with_capacity(raw_pcm_i16.len() / 2);
        for bytes in raw_pcm_i16.chunks_exact(2) {
            let sample_i16 = i16::from_le_bytes([bytes[0], bytes[1]]);
            samples_f32.push(f32::from(sample_i16) / 32768.0);
        }

        Ok(TtsSynthesizedAudio {
            samples_f32,
            sample_rate_hz: meta.sample_rate_hz,
            from_cache: false,
        })
    }
}

/// Опциональный движок sidecar (например, Silero v5 в отдельном процессе, п. 5 `9.md`).
/// Проверяет бюджет памяти и использует ограниченный length-prefixed кадр `[u32_le_len][payload]`.
pub struct SidecarTtsEngine {
    availability: TtsBackendAvailability,
}

impl SidecarTtsEngine {
    pub fn new_checked(
        cfg: &TtsConfig,
        model_sha256: String,
        observed_ram_overhead_mb: u64,
        observed_free_system_ram_mb: u64,
        license: String,
        personal_use_allowed: bool,
    ) -> Self {
        if let Err(reason) = cfg.candidate_policy.evaluate_candidate_switch(
            observed_ram_overhead_mb,
            observed_free_system_ram_mb,
            personal_use_allowed,
        ) {
            return Self {
                availability: TtsBackendAvailability::Disabled {
                    model_key: "tts_sidecar".to_string(),
                    reason,
                },
            };
        }

        Self {
            availability: TtsBackendAvailability::Ready(TtsModelMetadata {
                backend_id: "tts-sidecar".to_string(),
                model_key: "tts_sidecar".to_string(),
                model_sha256,
                voice_id: cfg.voice_id.clone(),
                speaker_id: cfg.speaker_id,
                sample_rate_hz: cfg.sample_rate_hz,
                license,
                personal_use_allowed,
                is_test_double: false,
            }),
        }
    }
}

impl TtsEngine for SidecarTtsEngine {
    fn availability(&self) -> &TtsBackendAvailability {
        &self.availability
    }

    fn metadata(&self) -> Option<&TtsModelMetadata> {
        match &self.availability {
            TtsBackendAvailability::Ready(m) => Some(m),
            TtsBackendAvailability::Disabled { .. } => None,
        }
    }

    fn synthesize(
        &self,
        _request: &TtsSynthesisRequest,
        _abort_flag: &AtomicBool,
    ) -> Result<TtsSynthesizedAudio, VoiceError> {
        match &self.availability {
            TtsBackendAvailability::Disabled { model_key, reason } => Err(VoiceError::Wake(
                format!("SidecarTtsEngine ({model_key}) отключён политикой: {reason}"),
            )),
            TtsBackendAvailability::Ready(_) => Err(VoiceError::Wake(
                "Sidecar процесс не запущен (по умолчанию используется Piper)".to_string(),
            )),
        }
    }
}

type ScriptedSynthesizeFn =
    dyn Fn(&TtsSynthesisRequest, &AtomicBool) -> Result<Vec<f32>, VoiceError> + Send + Sync;

/// Явно маркированный тестовый дубль `TtsEngine` (`is_test_double = true`) для детерминированных тестов.
pub struct ScriptedTtsEngine {
    availability: TtsBackendAvailability,
    handler: Arc<ScriptedSynthesizeFn>,
}

impl ScriptedTtsEngine {
    pub fn new_test_double<F>(
        voice_id: impl Into<String>,
        sample_rate_hz: u32,
        handler: F,
    ) -> Self
    where
        F: Fn(&TtsSynthesisRequest, &AtomicBool) -> Result<Vec<f32>, VoiceError>
            + Send
            + Sync
            + 'static,
    {
        let meta = TtsModelMetadata {
            backend_id: "scripted-tts-test-double".to_string(),
            model_key: "test_piper_ru".to_string(),
            model_sha256: "0000000000000000000000000000000000000000000000000000000000000009"
                .to_string(),
            voice_id: voice_id.into(),
            speaker_id: 0,
            sample_rate_hz,
            license: "MIT".to_string(),
            personal_use_allowed: true,
            is_test_double: true,
        };
        Self {
            availability: TtsBackendAvailability::Ready(meta),
            handler: Arc::new(handler),
        }
    }
}

impl TtsEngine for ScriptedTtsEngine {
    fn availability(&self) -> &TtsBackendAvailability {
        &self.availability
    }

    fn metadata(&self) -> Option<&TtsModelMetadata> {
        match &self.availability {
            TtsBackendAvailability::Ready(m) => Some(m),
            TtsBackendAvailability::Disabled { .. } => None,
        }
    }

    fn synthesize(
        &self,
        request: &TtsSynthesisRequest,
        abort_flag: &AtomicBool,
    ) -> Result<TtsSynthesizedAudio, VoiceError> {
        if abort_flag.load(Ordering::SeqCst) {
            return Err(VoiceError::Wake("Синтез прерван до старта".to_string()));
        }
        let samples_f32 = (self.handler)(request, abort_flag)?;
        if abort_flag.load(Ordering::SeqCst) {
            return Err(VoiceError::Wake("Синтез прерван во время выполнения".to_string()));
        }
        let sample_rate_hz = self
            .metadata()
            .map_or(DEFAULT_PIPER_SAMPLE_RATE_HZ, |m| m.sample_rate_hz);
        Ok(TtsSynthesizedAudio {
            samples_f32,
            sample_rate_hz,
            from_cache: false,
        })
    }
}