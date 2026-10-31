// tests/stage7a_audio_pipeline_and_vad_tests.rs
//! Интеграционные тесты Части 7A (пп. 1–3 `7.md` + Silero VAD):
//! - `ring wraparound` (`AudioHistory`, `pre-roll`, `WakeAnchor`, `StreamRangeCursor`);
//! - `rate conversion` (`Downmixer` + `StatefulResampler16k` / `AudioDspProcessor` 48 кГц / 44.1 кГц → 16 кГц);
//! - `device loss` & format negotiation (`negotiate_input_format_from_list`, `DeviceLossDetector`, `VoiceState::DeviceError`);
//! - `overflow` (`SpscAudioBridge`, `OverflowPolicy::DropNewest`, `CallbackTelemetry`);
//! - `Silero VAD` contract (`Vad`, `EnergyGateVad`, `VoiceStateTracker`, `ModelsManifest` SHA-256).

use std::f32::consts::PI;
use std::fs;

use sha2::{Digest, Sha256};
use tempfile::tempdir;

use jarvis::core::events::{UiEvent, VoiceState};
use jarvis::core::request::{AudioFormat, VoiceSessionId};
use jarvis::voice::{
    enumerate_input_devices, format_devices_compatibility_section, negotiate_input_format_from_list,
    process_callback_f32, process_callback_i16, process_callback_u16, AudioDspProcessor,
    AudioHistory, DeviceLossDetector, DeviceStatus, Downmixer, EnergyGateVad, ModelArtifactEntry,
    ModelsManifest, OverflowPolicy, SileroVadConfig, SpscAudioBridge, StatefulResampler16k,
    StreamRangeCursor, SupportedFormatDescriptor, Vad, VadEvent, VoiceConfig, VoiceError,
    VoiceStateTracker, INTERNAL_SAMPLE_RATE, VAD_FRAME_SAMPLES,
};

#[test]
fn test_ring_wraparound_exact_range_and_no_duplicates_or_gaps() {
    // Кольцо на 1000 отсчётов с pre-roll 200 отсчётов.
    let capacity = 1_000usize;
    let pre_roll = 200usize;
    let mut history = AudioHistory::new(capacity, pre_roll).expect("create AudioHistory");

    // Подаём 3 450 отсчётов неровными чанками (более 3 полных оборотов кольца).
    // Значение каждого отсчёта равно его глобальному sample_index as f32.
    let total_samples = 3_450u64;
    let chunk_sizes = [137usize, 256, 512, 333, 419, 600, 512, 681];
    let mut next_idx = 0u64;
    for &c_size in &chunk_sizes {
        let chunk: Vec<f32> = (next_idx..next_idx + c_size as u64)
            .map(|i| i as f32)
            .collect();
        let (start, end) = history
            .push_samples(&chunk, Some(next_idx))
            .expect("push contiguous chunk");
        assert_eq!(start, next_idx);
        assert_eq!(end, next_idx + c_size as u64);
        next_idx = end;
    }
    assert_eq!(history.latest_sample_index(), total_samples);
    assert_eq!(history.oldest_available_sample_index(), total_samples - capacity as u64);
    assert!(history.wraparound_count() >= 3);

    // Фиксируем wake-событие на [2800..2950).
    // Идеальный pre-roll начинается в 2800 - 200 = 2600 (доступно в кольце, т.к. oldest = 2450).
    // Физический буфер длиной 1000 пересекает границу wraparound ровно на индексе 3000!
    let session = VoiceSessionId::new_v7();
    let now = jiff::Timestamp::now();
    let anchor = history
        .record_wake_event(session, 2_800, 2_950, now)
        .expect("record wake event");
    assert_eq!(anchor.pre_roll_start_sample, 2_600);
    assert_eq!(anchor.wake_start_sample, 2_800);
    assert_eq!(anchor.wake_end_sample, 2_950);

    // Извлекаем диапазон [2600..3250), который пересекает границу кольца (3000).
    let mut extracted_buf = Vec::new();
    let range_meta = history
        .extract_exact_range(anchor.pre_roll_start_sample, 3_250, &mut extracted_buf)
        .expect("extract across wraparound");
    assert!(range_meta.crossed_wraparound_boundary);
    assert_eq!(range_meta.sample_count, 650);
    assert_eq!(extracted_buf.len(), 650);
    for (offset, &val) in extracted_buf.iter().enumerate() {
        let expected_idx = 2_600 + offset as u64;
        assert_eq!(
            val, expected_idx as f32,
            "mismatch at offset {offset} (expected sample_index {expected_idx})"
        );
    }

    // Проверяем потоковую выдачу в STT через StreamRangeCursor от pre_roll_start_sample до конца
    // маленькими порциями по 111 отсчётов, а также дописывая новые данные на лету.
    let mut cursor = StreamRangeCursor::new(anchor.pre_roll_start_sample, None);
    let mut stt_stream_received = Vec::new();
    let mut temp_out = Vec::new();

    loop {
        let meta = history
            .read_next_for_cursor(&mut cursor, 111, &mut temp_out)
            .expect("cursor read");
        if meta.sample_count == 0 {
            break;
        }
        stt_stream_received.extend_from_slice(&temp_out);
    }

    // Дописываем ещё 150 отсчётов [3450..3600) и дочитываем тем же курсором.
    let extra_chunk: Vec<f32> = (3_450..3_600).map(|i| i as f32).collect();
    history
        .push_samples(&extra_chunk, Some(3_450))
        .expect("push extra chunk");
    loop {
        let meta = history
            .read_next_for_cursor(&mut cursor, 64, &mut temp_out)
            .expect("cursor read extra");
        if meta.sample_count == 0 {
            break;
        }
        stt_stream_received.extend_from_slice(&temp_out);
    }

    // В STT должно прийти ровно 1000 отсчётов [2600..3600) без единого пропуска или дубликата.
    assert_eq!(stt_stream_received.len(), 1_000);
    for (i, &sample) in stt_stream_received.iter().enumerate() {
        assert_eq!(sample, (2_600 + i as u64) as f32);
    }

    // Попытка прочитать уже перезаписанный диапазон (< 2600) должна вернуть явную ошибку.
    let overwritten_err = history
        .extract_exact_range(2_500, 2_700, &mut temp_out)
        .expect_err("must reject overwritten range");
    assert!(matches!(
        overwritten_err,
        VoiceError::HistoryRangeOverwritten {
            requested_start: 2_500,
            oldest_available: 2_600,
            ..
        }
    ));
}

#[test]
fn test_rate_conversion_48k_and_44_1k_stereo_to_16k_mono_preserves_tone() {
    // 1. Проверяем 48 000 Гц stereo -> 16 000 Гц mono (ровно 1 секунда синуса 440 Гц).
    // Левый канал = 0.8 * sin, правый канал = 0.4 * sin -> после downmix амплитуда = 0.6 * sin.
    let in_rate_48k = 48_000u32;
    let freq_hz = 440.0f32;
    let mut dsp_48k = AudioDspProcessor::new(in_rate_48k, 2, 1024).expect("create 48k DSP");

    let total_frames_48k = in_rate_48k as usize;
    let mut stereo_48k = Vec::with_capacity(total_frames_48k * 2);
    for n in 0..total_frames_48k {
        let t = (n as f32) / (in_rate_48k as f32);
        let s = (2.0 * PI * freq_hz * t).sin();
        stereo_48k.push(0.8 * s);
        stereo_48k.push(0.4 * s);
    }

    let mut output_16k = Vec::new();
    let mut expected_sample_idx = 0u64;
    for (seq, chunk) in stereo_48k.chunks(960 * 2).enumerate() {
        if let Some(dsp_chunk) = dsp_48k
            .process_interleaved_slice(chunk, seq as u64 + 1)
            .expect("process 48k slice")
        {
            assert_eq!(dsp_chunk.start_sample_index, expected_sample_idx);
            assert_eq!(
                dsp_chunk.end_sample_index,
                expected_sample_idx + dsp_chunk.len() as u64
            );
            expected_sample_idx = dsp_chunk.end_sample_index;
            output_16k.extend_from_slice(&dsp_chunk.samples);
        }
    }

    // За 1 секунду с учётом размера чанка 1024 должно выйти ~14 500..16 000 отсчётов 16 кГц.
    assert!(
        output_16k.len() >= 14_000 && output_16k.len() <= 16_000,
        "unexpected 16k output length from 48k: {}",
        output_16k.len()
    );

    // Пропускаем переходный процесс фильтра на краях (первые 1000 и последние 500 отсчётов)
    // и проверяем RMS (~0.6 / sqrt(2) ≈ 0.424) и частоту по пересечениям нуля.
    let steady = &output_16k[1_000..output_16k.len() - 500];
    let rms = EnergyGateVad::compute_rms(steady);
    assert!(
        (rms - 0.424).abs() < 0.04,
        "expected RMS ~0.424 after stereo downmix + 48k->16k resample, got {rms}"
    );

    let mut positive_crossings = 0usize;
    for w in steady.windows(2) {
        if w[0] <= 0.0 && w[1] > 0.0 {
            positive_crossings += 1;
        }
    }
    let duration_secs = (steady.len() as f32) / (INTERNAL_SAMPLE_RATE as f32);
    let estimated_freq = (positive_crossings as f32) / duration_secs;
    assert!(
        (estimated_freq - freq_hz).abs() < 8.0,
        "expected ~440 Hz after 48k->16k resample, got {estimated_freq} Hz"
    );

    // 2. Проверяем нестандартное отношение 44 100 Гц -> 16 000 Гц.
    let in_rate_44k = 44_100u32;
    let mut resampler_44k =
        StatefulResampler16k::new(in_rate_44k, 1024).expect("create 44.1k resampler");
    let mono_44k: Vec<f32> = (0..in_rate_44k as usize)
        .map(|n| (2.0 * PI * freq_hz * (n as f32) / (in_rate_44k as f32)).sin() * 0.5)
        .collect();
    let mut out_from_44k = Vec::new();
    for chunk in mono_44k.chunks(512) {
        resampler_44k
            .process_mono_into(chunk, &mut out_from_44k)
            .expect("resample 44.1k chunk");
    }
    assert!(out_from_44k.len() >= 14_000 && out_from_44k.len() <= 16_000);

    // 3. Проверяем passthrough-режим для нативных 16 000 Гц.
    let mut resampler_16k = StatefulResampler16k::new(16_000, 512).expect("create 16k passthrough");
    assert!(resampler_16k.is_passthrough());
    let mut out_16k_direct = Vec::new();
    let direct_in = vec![0.25f32; 512];
    let n = resampler_16k
        .process_mono_into(&direct_in, &mut out_16k_direct)
        .expect("passthrough process");
    assert_eq!(n, 512);
    assert_eq!(out_16k_direct, direct_in);

    // 4. Проверяем 4-канальный Downmixer отдельно.
    let downmixer_4ch = Downmixer::new(4);
    let mut mono_out = Vec::new();
    downmixer_4ch.downmix_into(&[0.2, 0.4, 0.6, 0.8, -0.5, -0.5, 0.5, 0.5], &mut mono_out);
    assert_eq!(mono_out.len(), 2);
    assert!((mono_out[0] - 0.5).abs() < 1e-6);
    assert!(mono_out[1].abs() < 1e-6);
}

#[test]
fn test_callback_overflow_drop_newest_and_no_blocking() {
    // Ёмкость 256 сэмплов stereo (128 кадров по 2 канала).
    let (mut producer, mut consumer, telemetry) =
        SpscAudioBridge::new(256, 2, OverflowPolicy::DropNewest);

    let cap = producer.available_slots();
    assert_eq!(cap, 256);

    // 1. Записываем 200 сэмплов (100 stereo-кадров) — всё помещается без потерь.
    let batch1: Vec<f32> = (0..200).map(|i| i as f32).collect();
    let (written1, dropped1) = process_callback_f32(&mut producer, &batch1, 1_000_000);
    assert_eq!(written1, 200);
    assert_eq!(dropped1, 0);

    // 2. Consumer не читает. Пытаемся записать ещё 120 сэмплов:
    // свободно только 56 сэмплов (28 stereo-кадров), остальные 64 должны быть мгновенно отброшены.
    let batch2: Vec<f32> = (200..320).map(|i| i as f32).collect();
    let (written2, dropped2) = process_callback_f32(&mut producer, &batch2, 2_000_000);
    assert_eq!(written2, 56);
    assert_eq!(dropped2, 64);

    // 3. Буфер полностью полон (0 свободных слотов). Очередной вызов callback не блокируется!
    let batch3 = vec![1.0f32; 64];
    let (written3, dropped3) = process_callback_f32(&mut producer, &batch3, 3_000_000);
    assert_eq!(written3, 0);
    assert_eq!(dropped3, 64);

    let snap = telemetry.snapshot();
    assert_eq!(snap.callback_invocations, 3);
    assert_eq!(snap.sequence_number, 3);
    assert_eq!(snap.captured_samples, 256);
    assert_eq!(snap.captured_frames, 128);
    assert_eq!(snap.dropped_samples, 128);
    assert_eq!(snap.overrun_events, 2);
    assert_eq!(snap.last_callback_timestamp_ns, 3_000_000);

    // 4. Вычитываем из consumer в pre-allocated срез и проверяем сохранность первых 256 сэмплов.
    let mut read_buf = vec![0.0f32; 300];
    let popped = consumer.pop_into_slice(&mut read_buf);
    assert_eq!(popped, 256);
    for (idx, &val) in read_buf[..256].iter().enumerate() {
        assert_eq!(val, idx as f32);
    }

    // 5. Проверяем конвертацию i16 и u16 в RT-callback после освобождения очереди.
    let i16_samples: [i16; 4] = [0, 16384, -16384, 32767];
    let (w_i16, d_i16) = process_callback_i16(&mut producer, &i16_samples, 4_000_000);
    assert_eq!(w_i16, 4);
    assert_eq!(d_i16, 0);

    let u16_samples: [u16; 2] = [32768, 49152];
    let (w_u16, d_u16) = process_callback_u16(&mut producer, &u16_samples, 5_000_000);
    assert_eq!(w_u16, 2);
    assert_eq!(d_u16, 0);

    let mut conv_out = [0.0f32; 6];
    let n_conv = consumer.pop_into_slice(&mut conv_out);
    assert_eq!(n_conv, 6);
    assert!(conv_out[0].abs() < 1e-5);
    assert!((conv_out[1] - 0.5).abs() < 1e-4);
    assert!((conv_out[2] + 0.5).abs() < 1e-4);
    assert!(conv_out[4].abs() < 1e-5);
    assert!((conv_out[5] - 0.5).abs() < 1e-4);
}

#[test]
fn test_device_negotiation_and_device_loss_recovery() {
    // 1. Устройство WASAPI, поддерживающее только 48 кГц и 44.1 кГц (без нативных 16 кГц).
    let supported = vec![
        SupportedFormatDescriptor {
            channels: 2,
            min_sample_rate: 44_100,
            max_sample_rate: 44_100,
            sample_format: AudioFormat::I16,
        },
        SupportedFormatDescriptor {
            channels: 2,
            min_sample_rate: 48_000,
            max_sample_rate: 48_000,
            sample_format: AudioFormat::F32,
        },
    ];

    let negotiated = negotiate_input_format_from_list(
        "Microphone (Realtek High Definition Audio)",
        Some((48_000, 2, AudioFormat::F32)),
        &supported,
    )
    .expect("negotiate format without native 16k");

    assert_eq!(negotiated.sample_rate, 48_000);
    assert_eq!(negotiated.channels, 2);
    assert_eq!(negotiated.sample_format, AudioFormat::F32);
    assert!(negotiated.requires_downmix);
    assert!(negotiated.requires_resample);

    let meta = negotiated.to_voice_meta();
    assert_eq!(meta.sample_rate, 48_000);
    assert_eq!(meta.channels, 2);

    // 2. Детекция потери устройства по тайм-ауту и аппаратной ошибке потока.
    let mut detector = DeviceLossDetector::new(1_000); // тайм-аут 1000 мс
    let status = detector.on_device_connected(&negotiated);
    assert!(matches!(status, DeviceStatus::Connected { .. }));
    assert!(!detector.is_in_error_state());

    // Прошло 500 мс — норма.
    assert!(detector
        .check_health(1_000_000_000, 1_500_000_000, 0)
        .is_none());

    // Прошло 1 200 мс без callback — переход в VoiceState::DeviceError.
    let (lost_status, ui_event) = detector
        .check_health(1_000_000_000, 2_200_000_000, 0)
        .expect("must detect callback timeout");
    assert!(detector.is_in_error_state());
    assert!(matches!(lost_status, DeviceStatus::Disconnected { .. }));
    assert!(matches!(
        ui_event,
        UiEvent::VoiceState {
            state: VoiceState::DeviceError,
            ..
        }
    ));

    // Повторный опрос в состоянии ошибки не спамит дублирующими событиями.
    assert!(detector
        .check_health(1_000_000_000, 3_000_000_000, 0)
        .is_none());

    // Переключение на другое устройство восстанавливает работу и сообщает Switched.
    let mut usb_mic = negotiated.clone();
    usb_mic.device_name = "USB Condenser Mic".to_string();
    usb_mic.channels = 1;
    usb_mic.requires_downmix = false;

    let switched = detector.on_device_connected(&usb_mic);
    assert!(!detector.is_in_error_state());
    assert!(matches!(
        switched,
        DeviceStatus::Switched {
            ref previous_device,
            ref new_device,
            ..
        } if previous_device.contains("Realtek") && new_device == "USB Condenser Mic"
    ));

    // Ошибка самого потока cpal (stream_errors > 0) мгновенно переводит в DeviceError.
    let (_, err_event) = detector
        .check_health(3_000_000_000, 3_010_000_000, 1)
        .expect("must detect stream hardware error");
    assert!(matches!(
        err_event,
        UiEvent::VoiceState {
            state: VoiceState::DeviceError,
            ..
        }
    ));

    // 3. Проверяем генерацию таблицы совместимости для docs/COMPATIBILITY.md.
    let host_reports = enumerate_input_devices().unwrap_or_default();
    let md_section = format_devices_compatibility_section(&host_reports);
    assert!(md_section.contains("## 8. Аудиоустройства ввода WASAPI / `cpal` — Этап 7A"));
}

#[test]
fn test_vad_lifecycle_and_models_manifest_sha256_verification() {
    // 1. Проверяем жизненный цикл VAD: Silence -> SpeechStart -> SpeechContinue -> SpeechEnd
    // и синхронные переходы VoiceStateTracker (Standby <-> SpeechDetected).
    let mut vad = EnergyGateVad::new_test_double(0.10, 2, 3);
    let mut tracker = VoiceStateTracker::new(VoiceState::Standby);

    let silence_frame = vec![0.005f32; VAD_FRAME_SAMPLES];
    let speech_frame = vec![0.35f32; VAD_FRAME_SAMPLES];
    let mut sample_cursor = 0u64;

    // 2 тихих фрейма -> Silence, состояние остаётся Standby.
    for _ in 0..2 {
        let ev = vad
            .accept(&silence_frame, sample_cursor)
            .expect("vad silence");
        sample_cursor += VAD_FRAME_SAMPLES as u64;
        assert!(matches!(ev, VadEvent::Silence { .. }));
        assert!(tracker.on_vad_event(&ev).is_none());
    }
    assert_eq!(tracker.state(), VoiceState::Standby);

    // 1-й громкий фрейм (начало на sample 1024) — ещё ждёт подтверждения (min_speech_frames = 2).
    let ev_cand = vad
        .accept(&speech_frame, sample_cursor)
        .expect("vad candidate");
    sample_cursor += VAD_FRAME_SAMPLES as u64;
    assert!(matches!(ev_cand, VadEvent::Silence { .. }));

    // 2-й громкий фрейм -> SpeechStart с точным speech_start_sample = 1024!
    let ev_start = vad
        .accept(&speech_frame, sample_cursor)
        .expect("vad speech start");
    sample_cursor += VAD_FRAME_SAMPLES as u64;
    assert_eq!(
        ev_start,
        VadEvent::SpeechStart {
            speech_start_sample: 1_024,
            frame_end_sample: 2_048,
        }
    );
    let ui_ev1 = tracker
        .on_vad_event(&ev_start)
        .expect("must emit SpeechDetected");
    assert!(matches!(
        ui_ev1,
        UiEvent::VoiceState {
            state: VoiceState::SpeechDetected,
            ..
        }
    ));

    // 3-й громкий фрейм -> SpeechContinue.
    let ev_cont = vad
        .accept(&speech_frame, sample_cursor)
        .expect("vad continue");
    sample_cursor += VAD_FRAME_SAMPLES as u64;
    assert!(matches!(
        ev_cont,
        VadEvent::SpeechContinue {
            speech_start_sample: 1_024,
            ..
        }
    ));
    assert!(tracker.on_vad_event(&ev_cont).is_none());

    // 3 тихих фрейма подряд -> на 3-м срабатывает SpeechEnd.
    for i in 0..3 {
        let ev_sil = vad
            .accept(&silence_frame, sample_cursor)
            .expect("vad trailing silence");
        sample_cursor += VAD_FRAME_SAMPLES as u64;
        if i < 2 {
            assert!(matches!(ev_sil, VadEvent::SpeechContinue { .. }));
        } else {
            assert_eq!(
                ev_sil,
                VadEvent::SpeechEnd {
                    speech_start_sample: 1_024,
                    speech_end_sample: sample_cursor,
                }
            );
            let ui_ev2 = tracker.on_vad_event(&ev_sil).expect("must return to Standby");
            assert!(matches!(
                ui_ev2,
                UiEvent::VoiceState {
                    state: VoiceState::Standby,
                    ..
                }
            ));
        }
    }

    // 2. Проверяем валидацию VoiceConfig / SileroVadConfig и проверку SHA-256 в ModelsManifest.
    let cfg = VoiceConfig::default();
    assert!(cfg.validate().is_ok());

    let mut bad_vad_cfg = SileroVadConfig::default();
    bad_vad_cfg.window_size_samples = 256;
    assert!(bad_vad_cfg.validate().is_err());

    let dir = tempdir().expect("tempdir");
    let fake_model_path = dir.path().join("silero_vad.onnx");
    let fake_bytes = b"dummy-onnx-weights-for-sha256-check";
    fs::write(&fake_model_path, fake_bytes).expect("write dummy model");

    let mut hasher = Sha256::new();
    hasher.update(fake_bytes);
    let actual_sha = format!("{:x}", hasher.finalize());

    let mut manifest = ModelsManifest::default();
    manifest.models.insert(
        "silero_vad".to_string(),
        ModelArtifactEntry {
            path: fake_model_path.clone(),
            sha256: actual_sha,
            license: Some("MIT".to_string()),
            personal_use_only: false,
        },
    );

    let verified_path = manifest
        .verify_model("silero_vad")
        .expect("SHA-256 must match");
    assert_eq!(verified_path, fake_model_path);

    // Портим ожидаемый хеш — должна вернуться ошибка ModelChecksumMismatch.
    manifest.models.get_mut("silero_vad").unwrap().sha256 =
        "0000000000000000000000000000000000000000000000000000000000000000".to_string();
    let mismatch = manifest
        .verify_model("silero_vad")
        .expect_err("must detect SHA-256 mismatch");
    assert!(matches!(mismatch, VoiceError::ModelChecksumMismatch { .. }));
}