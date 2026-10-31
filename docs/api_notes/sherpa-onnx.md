<!-- docs/api_notes/sherpa-onnx.md -->
# API Notes: `sherpa-onnx` (docs.rs)

- **Crate в `Cargo.toml`**: `sherpa-onnx = { version = "2.0.1", optional = true }` (feature `voice`)
- **Импорт в Rust**: `use sherpa_onnx::*;`
- **Документация**: <https://docs.rs/sherpa-onnx/2.0.1/sherpa_onnx/>
- **Правило линковки (Ядро §5)**: по умолчанию `sherpa-onnx` статически линкует собственный ONNX Runtime. Второй `ort` в том же процессе запрещён. При локальной сборке можно указать `SHERPA_ONNX_LIB_DIR` или `SHERPA_ONNX_ARCHIVE_DIR`.

## 1. Voice Activity Detection (Silero VAD — Часть 7A)

```rust
pub struct SileroVadModelConfig {
    pub model: Option<String>,
    pub threshold: f32,
    pub min_silence_duration: f32,
    pub min_speech_duration: f32,
    pub max_speech_duration: f32,
    pub window_size: i32,
}

pub struct VadModelConfig {
    pub silero_vad: SileroVadModelConfig,
    pub ten_vad: TenVadModelConfig,
    pub sample_rate: i32,
    pub num_threads: i32,
    pub provider: Option<String>,
    pub debug: bool,
}

pub struct SpeechSegment { /* RAII wrapper */ }
impl SpeechSegment {
    pub fn start(&self) -> i32;
    pub fn samples(&self) -> &[f32];
}

pub struct VoiceActivityDetector { /* RAII wrapper over SherpaOnnxVoiceActivityDetector */ }
impl VoiceActivityDetector {
    pub fn create(config: &VadModelConfig, buffer_size_in_seconds: f32) -> Option<Self>;
    pub fn accept_waveform(&self, samples: &[f32]);
    pub fn is_empty(&self) -> bool;
    pub fn detected(&self) -> bool;
    pub fn front(&self) -> Option<SpeechSegment>;
    pub fn pop(&self);
    pub fn clear(&self);
    pub fn reset(&self);
    pub fn flush(&self);
}

2. Streaming ASR (OnlineRecognizer — Часть 7B / Этап 8)
Rust
pub struct OnlineTransducerModelConfig {
    pub encoder: Option<String>,
    pub decoder: Option<String>,
    pub joiner: Option<String>,
}

pub struct OnlineZipformer2CtcModelConfig {
    pub model: Option<String>,
}

pub struct OnlineToneCtcModelConfig {
    pub model: Option<String>,
}

pub struct OnlineModelConfig {
    pub transducer: OnlineTransducerModelConfig,
    pub paraformer: OnlineParaformerModelConfig,
    pub zipformer2_ctc: OnlineZipformer2CtcModelConfig,
    pub nemo_ctc: OnlineNemoCtcModelConfig,
    pub tone_ctc: OnlineToneCtcModelConfig,
    pub tokens: Option<String>,
    pub num_threads: i32,
    pub warm_up: i32,
    pub provider: Option<String>,
    pub debug: bool,
    pub model_type: Option<String>,
    pub modeling_unit: Option<String>,
    pub bpe_vocab: Option<String>,
}

pub struct OnlineRecognizerConfig {
    pub feat_config: FeatureConfig,
    pub model_config: OnlineModelConfig,
    pub decoding_method: Option<String>,
    pub max_active_paths: i32,
    pub enable_endpoint: bool,
    pub rule1_min_trailing_silence: f32,
    pub rule2_min_trailing_silence: f32,
    pub rule3_min_utterance_length: f32,
    pub hotwords_file: Option<String>,
    pub hotwords_score: f32,
    pub blank_penalty: f32,
}

pub struct RecognizerResult {
    pub text: String,
    pub tokens: Vec<String>,
    pub timestamps: Vec<f32>,
}

pub struct OnlineStream { /* RAII wrapper */ }
impl OnlineStream {
    pub fn accept_waveform(&self, sample_rate: i32, samples: &[f32]);
    pub fn input_finished(&self);
}

pub struct OnlineRecognizer { /* RAII wrapper */ }
impl OnlineRecognizer {
    pub fn create(config: &OnlineRecognizerConfig) -> Option<Self>;
    pub fn create_stream(&self) -> OnlineStream;
    pub fn create_stream_with_hotwords(&self, hotwords: &str) -> OnlineStream;
    pub fn is_ready(&self, stream: &OnlineStream) -> bool;
    pub fn decode(&self, stream: &OnlineStream);
    pub fn get_result(&self, stream: &OnlineStream) -> Option<RecognizerResult>;
    pub fn is_endpoint(&self, stream: &OnlineStream) -> bool;
    pub fn reset(&self, stream: &OnlineStream);
}