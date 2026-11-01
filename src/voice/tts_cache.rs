// src/voice/tts_cache.rs
//! Дисковый и in-memory кэш синтезированного PCM с метаданными формата (п. 7 `9.md`).

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::voice::VoiceError;

/// Параметры, однозначно определяющие ключ аудиокэша (п. 7 `9.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TtsCacheKeyInputs {
    pub normalized_text: String,
    pub model_sha256: String,
    pub voice_id: String,
    pub speaker_id: i32,
    pub sample_rate_hz: u32,
    pub normalizer_version: u32,
    pub length_scale_milli: u32,
    pub noise_scale_milli: u32,
    pub noise_w_milli: u32,
}

impl TtsCacheKeyInputs {
    pub fn text_sha256(&self) -> String {
        sha256_hex(self.normalized_text.as_bytes())
    }

    pub fn compute_key(&self) -> TtsCacheKey {
        let mut hasher = Sha256::new();
        hasher.update(b"jarvis-tts-cache-v1\0");
        hasher.update(self.text_sha256().as_bytes());
        hasher.update(b"\0");
        hasher.update(self.model_sha256.as_bytes());
        hasher.update(b"\0");
        hasher.update(self.voice_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(self.speaker_id.to_le_bytes());
        hasher.update(self.sample_rate_hz.to_le_bytes());
        hasher.update(self.normalizer_version.to_le_bytes());
        hasher.update(self.length_scale_milli.to_le_bytes());
        hasher.update(self.noise_scale_milli.to_le_bytes());
        hasher.update(self.noise_w_milli.to_le_bytes());
        let digest = hasher.finalize();
        TtsCacheKey(bytes_to_hex(&digest))
    }
}

/// SHA-256 ключ записи в аудиокэше.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TtsCacheKey(pub String);

impl TtsCacheKey {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Метаданные формата, сохраняемые рядом с каждым PCM-файлом (п. 7 `9.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CachedPcmMetadata {
    pub cache_key: String,
    pub text_sha256: String,
    pub model_sha256: String,
    pub voice_id: String,
    pub speaker_id: i32,
    pub sample_rate_hz: u32,
    pub channels: u8,
    pub sample_count: usize,
    pub pcm_sha256: String,
    pub normalizer_version: u32,
    pub length_scale_milli: u32,
    pub noise_scale_milli: u32,
    pub noise_w_milli: u32,
    pub created_at_utc: String,
}

impl CachedPcmMetadata {
    /// Проверяет, что метаданные кэша строго соответствуют запрошенным параметрам голоса и модели.
    pub fn matches_inputs(&self, inputs: &TtsCacheKeyInputs, expected_key: &TtsCacheKey) -> bool {
        self.cache_key == expected_key.0
            && self.text_sha256 == inputs.text_sha256()
            && self.model_sha256 == inputs.model_sha256
            && self.voice_id == inputs.voice_id
            && self.speaker_id == inputs.speaker_id
            && self.sample_rate_hz == inputs.sample_rate_hz
            && self.channels == 1
            && self.normalizer_version == inputs.normalizer_version
            && self.length_scale_milli == inputs.length_scale_milli
            && self.noise_scale_milli == inputs.noise_scale_milli
            && self.noise_w_milli == inputs.noise_w_milli
    }
}

/// Запись, прочитанная из кэша.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedTtsAudio {
    pub metadata: CachedPcmMetadata,
    pub samples_f32: Vec<f32>,
}

/// Конфигурация дискового кэша TTS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TtsCacheConfig {
    pub enabled: bool,
    pub cache_dir: PathBuf,
    pub max_entries: usize,
}

impl Default for TtsCacheConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            cache_dir: PathBuf::from("data/tts_cache"),
            max_entries: 512,
        }
    }
}

impl TtsCacheConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.enabled && self.max_entries == 0 {
            return Err("tts.cache.max_entries должен быть >= 1 при включённом кэше".to_string());
        }
        Ok(())
    }
}

/// Потокобезопасный кэш синтезированных PCM-сегментов.
#[derive(Debug, Clone)]
pub struct TtsAudioCache {
    config: TtsCacheConfig,
}

impl TtsAudioCache {
    pub fn new(config: TtsCacheConfig) -> Result<Self, VoiceError> {
        config.validate().map_err(VoiceError::Wake)?;
        if config.enabled {
            fs::create_dir_all(&config.cache_dir).map_err(|e| VoiceError::Training {
                path: config.cache_dir.display().to_string(),
                reason: format!("Не удалось создать каталог кэша TTS: {e}"),
            })?;
        }
        Ok(Self { config })
    }

    pub fn config(&self) -> &TtsCacheConfig {
        &self.config
    }

    pub fn get(&self, inputs: &TtsCacheKeyInputs) -> Result<Option<CachedTtsAudio>, VoiceError> {
        if !self.config.enabled {
            return Ok(None);
        }
        let key = inputs.compute_key();
        let meta_path = self.meta_path(&key);
        let pcm_path = self.pcm_path(&key);

        if !meta_path.exists() || !pcm_path.exists() {
            return Ok(None);
        }

        let meta_raw = match fs::read_to_string(&meta_path) {
            Ok(s) => s,
            Err(_) => return Ok(None),
        };
        let metadata: CachedPcmMetadata = match serde_json::from_str(&meta_raw) {
            Ok(m) => m,
            Err(_) => {
                let _ = fs::remove_file(&meta_path);
                let _ = fs::remove_file(&pcm_path);
                return Ok(None);
            }
        };

        if !metadata.matches_inputs(inputs, &key) {
            return Ok(None);
        }

        let pcm_bytes = match fs::read(&pcm_path) {
            Ok(b) => b,
            Err(_) => return Ok(None),
        };

        if pcm_bytes.len() != metadata.sample_count.saturating_mul(4) {
            let _ = fs::remove_file(&meta_path);
            let _ = fs::remove_file(&pcm_path);
            return Ok(None);
        }

        let actual_pcm_hash = sha256_hex(&pcm_bytes);
        if actual_pcm_hash != metadata.pcm_sha256 {
            let _ = fs::remove_file(&meta_path);
            let _ = fs::remove_file(&pcm_path);
            return Ok(None);
        }

        let mut samples_f32 = Vec::with_capacity(metadata.sample_count);
        for chunk in pcm_bytes.chunks_exact(4) {
            let val = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            if !val.is_finite() {
                return Ok(None);
            }
            samples_f32.push(val);
        }

        Ok(Some(CachedTtsAudio {
            metadata,
            samples_f32,
        }))
    }

    pub fn put(
        &self,
        inputs: &TtsCacheKeyInputs,
        samples_f32: &[f32],
    ) -> Result<CachedPcmMetadata, VoiceError> {
        let key = inputs.compute_key();
        let mut pcm_bytes = Vec::with_capacity(samples_f32.len() * 4);
        for &sample in samples_f32 {
            let clamped = if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            pcm_bytes.extend_from_slice(&clamped.to_le_bytes());
        }

        let pcm_sha256 = sha256_hex(&pcm_bytes);
        let metadata = CachedPcmMetadata {
            cache_key: key.0.clone(),
            text_sha256: inputs.text_sha256(),
            model_sha256: inputs.model_sha256.clone(),
            voice_id: inputs.voice_id.clone(),
            speaker_id: inputs.speaker_id,
            sample_rate_hz: inputs.sample_rate_hz,
            channels: 1,
            sample_count: samples_f32.len(),
            pcm_sha256,
            normalizer_version: inputs.normalizer_version,
            length_scale_milli: inputs.length_scale_milli,
            noise_scale_milli: inputs.noise_scale_milli,
            noise_w_milli: inputs.noise_w_milli,
            created_at_utc: jiff::Timestamp::now().to_string(),
        };

        if !self.config.enabled {
            return Ok(metadata);
        }

        self.enforce_capacity_before_insert()?;

        let pcm_path = self.pcm_path(&key);
        let meta_path = self.meta_path(&key);
        let meta_json = serde_json::to_string_pretty(&metadata).map_err(|e| VoiceError::Training {
            path: meta_path.display().to_string(),
            reason: e.to_string(),
        })?;

        write_atomic(&pcm_path, &pcm_bytes)?;
        write_atomic(&meta_path, meta_json.as_bytes())?;

        Ok(metadata)
    }

    pub fn invalidate_all(&self) -> Result<usize, VoiceError> {
        if !self.config.cache_dir.exists() {
            return Ok(0);
        }
        let mut removed = 0usize;
        let entries = fs::read_dir(&self.config.cache_dir).map_err(|e| VoiceError::Training {
            path: self.config.cache_dir.display().to_string(),
            reason: e.to_string(),
        })?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext == "pcm" || ext == "json" || ext == "tmp")
            {
                if fs::remove_file(&path).is_ok() {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    fn pcm_path(&self, key: &TtsCacheKey) -> PathBuf {
        self.config.cache_dir.join(format!("{}.pcm", key.as_str()))
    }

    fn meta_path(&self, key: &TtsCacheKey) -> PathBuf {
        self.config.cache_dir.join(format!("{}.json", key.as_str()))
    }

    fn enforce_capacity_before_insert(&self) -> Result<(), VoiceError> {
        if !self.config.cache_dir.exists() {
            return Ok(());
        }
        let entries = fs::read_dir(&self.config.cache_dir).map_err(|e| VoiceError::Training {
            path: self.config.cache_dir.display().to_string(),
            reason: e.to_string(),
        })?;

        let mut json_files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                json_files.push((mtime, path));
            }
        }

        if json_files.len() < self.config.max_entries {
            return Ok(());
        }

        json_files.sort_by_key(|(mtime, _)| *mtime);
        let to_evict = (json_files.len() + 1).saturating_sub(self.config.max_entries);
        for (_, meta_path) in json_files.into_iter().take(to_evict) {
            let pcm_path = meta_path.with_extension("pcm");
            let _ = fs::remove_file(&meta_path);
            let _ = fs::remove_file(&pcm_path);
        }
        Ok(())
    }
}

fn write_atomic(target: &Path, bytes: &[u8]) -> Result<(), VoiceError> {
    let tmp = target.with_extension("tmp");
    fs::write(&tmp, bytes).map_err(|e| VoiceError::Training {
        path: tmp.display().to_string(),
        reason: e.to_string(),
    })?;
    fs::rename(&tmp, target).map_err(|e| VoiceError::Training {
        path: target.display().to_string(),
        reason: e.to_string(),
    })
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    bytes_to_hex(&hasher.finalize())
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}