<!-- docs/HANDOFF.md -->
# HANDOFF после Этапа 7A (Аудиоустройства, RT-Safe Callback, DSP Resampler, AudioHistory & Silero VAD)
Сделано в Этапе 7A:
- Созданы выписки с docs.rs в `docs/api_notes/sherpa-onnx.md` (`sherpa-onnx 2.0.1`) и `docs/api_notes/tract-onnx.md` (`tract-onnx 0.23.9`).
- `src/voice/device.rs`: согласование формата аудиовхода `cpal` (WASAPI) без требования нативных 16 кГц (`negotiate_input_format_from_list` / `negotiate_input_format`), детектор отключения и смены устройства `DeviceLossDetector` с переводом в `VoiceState::DeviceError` и генерация секции для `docs/COMPATIBILITY.md`.
- `src/voice/callback.rs`: RT-safe callback без аллокаций, мьютексов и синхронных логов поверх lock-free SPSC буфера `rtrb` (`SpscAudioBridge`), политика переполнения `OverflowPolicy::DropNewest` и атомарные счётчики `CallbackTelemetry` (`dropped_samples`, `overrun_events`, `sequence_number`).
- `src/voice/dsp.rs`: выделенный тракт `Downmixer` ($N \to 1$) + `StatefulResampler16k` (`rubato::FftFixedIn`) + `AudioDspProcessor` с выдачей блоков 16 кГц mono и глобального монотонного `sample_index`.
- `src/voice/history.rs`: 30-секундный кольцевой буфер `AudioHistory` (480 000 отсчётов @ 16 кГц) с настраиваемым `pre-roll`, фиксацией `WakeAnchor` и передачей точного диапазона в STT (`extract_exact_range`, `StreamRangeCursor`) без дубликатов и пропусков при многократном `wraparound`.
- `src/voice/vad.rs` и `src/voice/mod.rs`: валидация `ModelsManifest` по SHA-256 без автоскачивания, трейт `voice::Vad`, `SherpaSileroVad` (`feature = "voice"`), детерминированный test double `EnergyGateVad` и `VoiceStateTracker` (`Standby ↔ SpeechDetected`).
- `tests/stage7a_audio_pipeline_and_vad_tests.rs`: все тесты (`ring wraparound`, `rate conversion`, `device loss`, `overflow`, `vad lifecycle & manifest sha256`) зелёные.

Не сделано (предмет Части 7B и последующих этапов):
- Часть 7B: пункты 4–7 `7.md` (`WakeDetector`, `OwwWake` на `tract-onnx`, `AsrTextWake` + `WakeMatcher` с `config/wake_ru.toml`, защита от эха во время `Speaking`, CLI `jarvis training record wake/background`, каталог `tools/kws`, метрики FAR/FRR и тесты wake-конвейера).
- Этапы 8, 9, 10, 11, 12A, 12B.

Ветка/тег: `stage-7a` → `main` / `done-7a`.

Принятые ADR:
- `ADR-0001`: собственный runner миграций SQLite с `schema_metadata` и SHA-256.
- `ADR-0002`: плоский YAML-frontmatter для совместимости с Obsidian.
- `ADR-0003`: автономный планировщик `JobScheduler` на `jiff` с leases и идемпотентной доставкой.

Ловушки для Части 7B:
- Не вызывать второй C++ ONNX Runtime (`ort`) в одном процессе с `sherpa-onnx`; `OwwWake` реализуется строго на `tract-onnx` (или через чистое Rust-ядро признаков + граф `tract-onnx`).
- Текст, распознанный до подтверждения wake-word, никогда не сохраняется в БД, логи или UI (сохраняются только обезличенные счётчики).
- «Джарвис» в середине фразы (без паузы `>= min_leading_pause_ms`) не должен вызывать активацию.

Первый шаг следующей части (7B):
- В новом чате прочитать `Ядро.md`, `7.md`, `для этапа 7-12.md`, `docs/api_notes/{sherpa-onnx,tract-onnx}.md`, `docs/FILE_MAP.md`, `docs/HANDOFF.md`, `docs/IMPLEMENTATION_STATUS.md` и выдать план Части 7B без кода.