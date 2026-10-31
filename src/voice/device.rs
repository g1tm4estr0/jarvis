// src/voice/device.rs
//! Согласование формата аудиоустройства (`cpal` / WASAPI), перечисление микрофонов,
//! отслеживание потери/смены устройства и генерация отчёта для `docs/COMPATIBILITY.md`.

use cpal::traits::{DeviceTrait, HostTrait};
use serde::{Deserialize, Serialize};

use crate::core::events::{UiEvent, VoiceState};
use crate::core::request::{AudioFormat, VoiceMeta};
use crate::voice::{VoiceError, INTERNAL_SAMPLE_RATE};

/// Описание одного диапазона поддерживаемых форматов устройства захвата.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupportedFormatDescriptor {
    pub channels: u16,
    pub min_sample_rate: u32,
    pub max_sample_rate: u32,
    pub sample_format: AudioFormat,
}

impl SupportedFormatDescriptor {
    /// Проверяет, входит ли заданная частота дискретизации в поддерживаемый диапазон.
    pub fn supports_rate(&self, rate: u32) -> bool {
        rate >= self.min_sample_rate && rate <= self.max_sample_rate
    }
}

/// Паспорт обнаруженного аудиоустройства ввода (для логов и `docs/COMPATIBILITY.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDeviceReport {
    pub name: String,
    pub is_default: bool,
    pub default_format: Option<NegotiatedAudioFormat>,
    pub supported_formats: Vec<SupportedFormatDescriptor>,
}

/// Согласованный формат захвата с физического микрофона.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NegotiatedAudioFormat {
    pub device_name: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub sample_format: AudioFormat,
    pub requires_downmix: bool,
    pub requires_resample: bool,
}

impl NegotiatedAudioFormat {
    /// Конвертирует согласованный формат устройства в канонический `VoiceMeta` (Ядро §6).
    pub fn to_voice_meta(&self) -> VoiceMeta {
        VoiceMeta {
            sample_rate: self.sample_rate,
            channels: u8::try_from(self.channels).unwrap_or(u8::MAX),
            device_name: Some(self.device_name.clone()),
            format: self.sample_format,
        }
    }

    /// Преобразует в `cpal::StreamConfig` для вызова `build_input_stream`.
    pub fn to_cpal_stream_config(&self) -> cpal::StreamConfig {
        cpal::StreamConfig {
            channels: self.channels,
            sample_rate: cpal::SampleRate(self.sample_rate),
            buffer_size: cpal::BufferSize::Default,
        }
    }
}

/// Состояние физического аудиоустройства в рантайме.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceStatus {
    /// Устройство активно и поставляет callback-фреймы.
    Connected {
        device_name: String,
        sample_rate: u32,
        channels: u16,
    },
    /// Устройство потеряно (ошибка потока или превышен тайм-аут молчания callback).
    Disconnected {
        last_device_name: Option<String>,
        reason: String,
    },
    /// Произошла смена активного устройства ввода.
    Switched {
        previous_device: String,
        new_device: String,
        new_sample_rate: u32,
        new_channels: u16,
    },
}

/// Детектор отключения и смены аудиоустройства (п. 1 `7.md`).
#[derive(Debug, Clone)]
pub struct DeviceLossDetector {
    timeout_ns: u64,
    active_device: Option<String>,
    active_rate: u32,
    active_channels: u16,
    in_error_state: bool,
}

impl DeviceLossDetector {
    pub fn new(timeout_ms: u64) -> Self {
        Self {
            timeout_ns: timeout_ms.saturating_mul(1_000_000),
            active_device: None,
            active_rate: 0,
            active_channels: 0,
            in_error_state: false,
        }
    }

    pub fn is_in_error_state(&self) -> bool {
        self.in_error_state
    }

    pub fn active_device(&self) -> Option<&str> {
        self.active_device.as_deref()
    }

    /// Регистрирует подключение или смену рабочего микрофона.
    pub fn on_device_connected(&mut self, negotiated: &NegotiatedAudioFormat) -> DeviceStatus {
        self.in_error_state = false;
        let prev = self.active_device.replace(negotiated.device_name.clone());
        self.active_rate = negotiated.sample_rate;
        self.active_channels = negotiated.channels;

        if let Some(previous_device) = prev {
            if previous_device != negotiated.device_name {
                return DeviceStatus::Switched {
                    previous_device,
                    new_device: negotiated.device_name.clone(),
                    new_sample_rate: negotiated.sample_rate,
                    new_channels: negotiated.channels,
                };
            }
        }

        DeviceStatus::Connected {
            device_name: negotiated.device_name.clone(),
            sample_rate: negotiated.sample_rate,
            channels: negotiated.channels,
        }
    }

    /// Проверяет, не отвалилось ли устройство по счётчику ошибок потока или тайм-ауту callback.
    /// При переходе в ошибку возвращает `(DeviceStatus::Disconnected, Some(UiEvent::VoiceState { state: DeviceError, .. }))`.
    pub fn check_health(
        &mut self,
        last_callback_ns: u64,
        now_ns: u64,
        stream_errors: u64,
    ) -> Option<(DeviceStatus, UiEvent)> {
        if self.in_error_state {
            return None;
        }

        if stream_errors > 0 {
            self.in_error_state = true;
            let status = DeviceStatus::Disconnected {
                last_device_name: self.active_device.clone(),
                reason: format!("stream reported {stream_errors} hardware error(s)"),
            };
            let event = UiEvent::VoiceState {
                state: VoiceState::DeviceError,
                at: jiff::Timestamp::now(),
            };
            return Some((status, event));
        }

        if last_callback_ns > 0 && now_ns > last_callback_ns {
            let elapsed_ns = now_ns - last_callback_ns;
            if elapsed_ns >= self.timeout_ns {
                self.in_error_state = true;
                let elapsed_ms = elapsed_ns / 1_000_000;
                let status = DeviceStatus::Disconnected {
                    last_device_name: self.active_device.clone(),
                    reason: format!("callback heartbeat lost for {elapsed_ms} ms"),
                };
                let event = UiEvent::VoiceState {
                    state: VoiceState::DeviceError,
                    at: jiff::Timestamp::now(),
                };
                return Some((status, event));
            }
        }

        None
    }
}

fn map_cpal_sample_format(fmt: cpal::SampleFormat) -> Option<AudioFormat> {
    match fmt {
        cpal::SampleFormat::F32 => Some(AudioFormat::F32),
        cpal::SampleFormat::I16 => Some(AudioFormat::I16),
        cpal::SampleFormat::U16 => Some(AudioFormat::U16),
        _ => None,
    }
}

/// Чистая функция согласования оптимального формата из списка поддерживаемых диапазонов устройства.
///
/// Не требует от микрофона нативных 16 кГц:
/// - Формат сэмплов: `F32` / `F32Le` > `I16` / `Pcm16Le` > `U16`.
/// - Частота: если поддерживается `16000` Гц — выбирается `16000`; иначе `48000` (кратна 16 кГц 3:1),
///   затем `44100`, `32000`, либо частота по умолчанию / ближайшая к 48 кГц в диапазоне.
/// - Каналы: 1 канал (mono) > 2 канала (stereo) > минимальное доступное число каналов (1..=8).
pub fn negotiate_input_format_from_list(
    device_name: &str,
    default_candidate: Option<(u32, u16, AudioFormat)>,
    supported: &[SupportedFormatDescriptor],
) -> Result<NegotiatedAudioFormat, VoiceError> {
    let valid_descriptors: Vec<&SupportedFormatDescriptor> = supported
        .iter()
        .filter(|d| d.channels >= 1 && d.max_sample_rate >= 8_000)
        .collect();

    if valid_descriptors.is_empty() {
        if let Some((rate, channels, fmt)) = default_candidate {
            if channels >= 1 && rate >= 8_000 {
                return Ok(NegotiatedAudioFormat {
                    device_name: device_name.to_string(),
                    sample_rate: rate,
                    channels,
                    sample_format: fmt,
                    requires_downmix: channels > 1,
                    requires_resample: rate != INTERNAL_SAMPLE_RATE,
                });
            }
        }
        return Err(VoiceError::FormatNegotiationFailed {
            device: device_name.to_string(),
            reason: "device exposed no valid input format ranges".to_string(),
        });
    }

    let candidate_rates: [u32; 5] = [16_000, 48_000, 44_100, 32_000, 24_000];

    let pick_rate = |desc: &SupportedFormatDescriptor| -> u32 {
        for &preferred in &candidate_rates {
            if desc.supports_rate(preferred) {
                return preferred;
            }
        }
        if let Some((def_rate, _, _)) = default_candidate {
            if desc.supports_rate(def_rate) {
                return def_rate;
            }
        }
        desc.max_sample_rate.clamp(desc.min_sample_rate, 48_000)
    };

    let score_descriptor = |desc: &SupportedFormatDescriptor| -> i64 {
        let fmt_score: i64 = match desc.sample_format {
            AudioFormat::F32 | AudioFormat::F32Le => 1_000,
            AudioFormat::I16 | AudioFormat::Pcm16Le => 700,
            AudioFormat::U16 => 400,
        };
        let rate = pick_rate(desc);
        let rate_score: i64 = match rate {
            16_000 => 500,
            48_000 => 480,
            32_000 => 460,
            44_100 => 440,
            24_000 => 420,
            _ => 200,
        };
        let ch_score: i64 = match desc.channels {
            1 => 300,
            2 => 260,
            c if c <= 8 => 200 - i64::from(c) * 10,
            _ => 0,
        };
        fmt_score + rate_score + ch_score
    };

    let best = valid_descriptors
        .into_iter()
        .max_by_key(|d| score_descriptor(d))
        .ok_or_else(|| VoiceError::FormatNegotiationFailed {
            device: device_name.to_string(),
            reason: "no suitable format candidate".to_string(),
        })?;

    let chosen_rate = pick_rate(best);
    let chosen_channels = best.channels;

    Ok(NegotiatedAudioFormat {
        device_name: device_name.to_string(),
        sample_rate: chosen_rate,
        channels: chosen_channels,
        sample_format: best.sample_format,
        requires_downmix: chosen_channels > 1,
        requires_resample: chosen_rate != INTERNAL_SAMPLE_RATE,
    })
}

/// Перечисляет все доступные входные аудиоустройства системы через `cpal`.
pub fn enumerate_input_devices() -> Result<Vec<AudioDeviceReport>, VoiceError> {
    let host = cpal::default_host();
    let default_name = host
        .default_input_device()
        .and_then(|d| d.name().ok());

    let devices = host
        .input_devices()
        .map_err(|e| VoiceError::NoInputDevice(e.to_string()))?;

    let mut reports = Vec::new();
    for dev in devices {
        let name = dev.name().unwrap_or_else(|_| "<unknown-device>".to_string());
        let is_default = default_name.as_deref() == Some(name.as_str());

        let default_format = dev.default_input_config().ok().and_then(|cfg| {
            let sample_format = map_cpal_sample_format(cfg.sample_format())?;
            let channels = cfg.channels();
            let sample_rate = cfg.sample_rate().0;
            Some(NegotiatedAudioFormat {
                device_name: name.clone(),
                sample_rate,
                channels,
                sample_format,
                requires_downmix: channels > 1,
                requires_resample: sample_rate != INTERNAL_SAMPLE_RATE,
            })
        });

        let mut supported_formats = Vec::new();
        if let Ok(ranges) = dev.supported_input_configs() {
            for r in ranges {
                if let Some(sample_format) = map_cpal_sample_format(r.sample_format()) {
                    supported_formats.push(SupportedFormatDescriptor {
                        channels: r.channels(),
                        min_sample_rate: r.min_sample_rate().0,
                        max_sample_rate: r.max_sample_rate().0,
                        sample_format,
                    });
                }
            }
        }

        reports.push(AudioDeviceReport {
            name,
            is_default,
            default_format,
            supported_formats,
        });
    }

    Ok(reports)
}

/// Выбирает устройство ввода (предпочитаемое по имени или системное по умолчанию)
/// и согласует его формат захвата.
pub fn negotiate_input_format(
    preferred_device_name: Option<&str>,
) -> Result<(cpal::Device, NegotiatedAudioFormat), VoiceError> {
    let host = cpal::default_host();

    let device = if let Some(target_name) = preferred_device_name {
        let mut found = None;
        let devices = host
            .input_devices()
            .map_err(|e| VoiceError::NoInputDevice(e.to_string()))?;
        for dev in devices {
            if let Ok(name) = dev.name() {
                if name == target_name || name.contains(target_name) {
                    found = Some(dev);
                    break;
                }
            }
        }
        found.ok_or_else(|| VoiceError::PreferredDeviceNotFound(target_name.to_string()))?
    } else {
        host.default_input_device().ok_or_else(|| {
            VoiceError::NoInputDevice("system default input device is not present".to_string())
        })?
    };

    let device_name = device
        .name()
        .unwrap_or_else(|_| "<unknown-device>".to_string());

    let default_candidate = device.default_input_config().ok().and_then(|cfg| {
        let fmt = map_cpal_sample_format(cfg.sample_format())?;
        Some((cfg.sample_rate().0, cfg.channels(), fmt))
    });

    let mut supported_list = Vec::new();
    if let Ok(ranges) = device.supported_input_configs() {
        for r in ranges {
            if let Some(sample_format) = map_cpal_sample_format(r.sample_format()) {
                supported_list.push(SupportedFormatDescriptor {
                    channels: r.channels(),
                    min_sample_rate: r.min_sample_rate().0,
                    max_sample_rate: r.max_sample_rate().0,
                    sample_format,
                });
            }
        }
    }

    let negotiated =
        negotiate_input_format_from_list(&device_name, default_candidate, &supported_list)?;
    Ok((device, negotiated))
}

/// Форматирует Markdown-секцию с перечнем аудиоустройств и согласованных форматов
/// для записи в `docs/COMPATIBILITY.md` (требование `7.md`).
pub fn format_devices_compatibility_section(reports: &[AudioDeviceReport]) -> String {
    let mut out = String::new();
    out.push_str("## 8. Аудиоустройства ввода WASAPI / `cpal` — Этап 7A\n\n");
    if reports.is_empty() {
        out.push_str("- Входные аудиоустройства не обнаружены (`0 devices`).\n");
        return out;
    }

    out.push_str(
        "| Устройство | По умолчанию | Формат по умолчанию | Согласованный тракт 16 кГц |\n",
    );
    out.push_str("| :--- | :--- | :--- | :--- |\n");

    for rep in reports {
        let def_mark = if rep.is_default { "`yes`" } else { "`no`" };
        let def_fmt_str = match &rep.default_format {
            Some(f) => format!(
                "`{} Hz, {} ch, {:?}`",
                f.sample_rate, f.channels, f.sample_format
            ),
            None => "`unknown`".to_string(),
        };
        let default_tuple = rep
            .default_format
            .as_ref()
            .map(|f| (f.sample_rate, f.channels, f.sample_format));
        let negotiated_str = match negotiate_input_format_from_list(
            &rep.name,
            default_tuple,
            &rep.supported_formats,
        ) {
            Ok(neg) => format!(
                "`{} Hz ({} ch, {:?}) -> downmix={} -> rubato={} -> 16000 Hz mono`",
                neg.sample_rate,
                neg.channels,
                neg.sample_format,
                neg.requires_downmix,
                neg.requires_resample
            ),
            Err(e) => format!("`error: {e}`"),
        };

        let safe_name = rep.name.replace('|', "\\|");
        out.push_str(&format!(
            "| `{safe_name}` | {def_mark} | {def_fmt_str} | {negotiated_str} |\n"
        ));
    }

    out
}