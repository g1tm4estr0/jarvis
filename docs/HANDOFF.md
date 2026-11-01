<!-- docs/HANDOFF.md -->
# HANDOFF после Этапа 7B (Wake-конвейер «Джарвис», Training, препроцессинг и метрики FAR/FRR)
Сделано в Этапе 7B (этап 7 завершён целиком):
- `src/voice/features.rs`: версионированная схема `FeatureConfigV1` (`schema_version = 1`, 16 кГц, окно STFT 400 / шаг 160, FFT 512, 32 mel-бина, окно классификатора 1200 мс / шаг 80 мс), инкрементальный `LogMelFeatureExtractor` и решатель `WakeDecisionGate` (совместная калибровка `threshold`, `speaking_threshold`, `consecutive_detections`, `hysteresis_release_threshold`, `cooldown`; `raw_score` явно не называется откалиброванной вероятностью).
- `config/wake_ru.toml` и `src/voice/matcher.rs`: русская нормализация (`ё -> е`, снятие пунктуации) + фонетическая свёртка `дж/ж/ч`, проверка ведущей позиции (`leading`: начало фразы или после паузы `>= min_leading_pause_ms`), отсев похожих слов (`Джафар`, `Чарльз`, `жар весь`, `сервис`), отсев «Джарвис» в середине фразы, анти-эхо `EchoTextFilter` для состояния `VoiceState::Speaking` и детекция голосовых команд отмены («Джарвис, стоп/хватит»).
- `src/voice/wake.rs`: контракт `WakeDetector`, `OwwWake` на чистом Rust (`tract-onnx` под `feature = "oww"` без второго C++ ORT + test-double скорер), `SherpaStreamingWakeAsr` (`feature = "voice"`, по выписке `docs/api_notes/sherpa-onnx.md`) + `ScriptedWakeAsr`, `AsrDutyCycleTracker` (лимит `wake.asr_duty_cycle_max`, «секунд ASR в минуту»), `AsrTextWake` с немедленной очисткой не-wake текста и оркестратор `WakePipeline` (режимы `both`, `oww`, `asr_text`, `either`, автоматический захват `CapturedVoiceQuery` после wake, окно `followup_window_ms`).
- `src/voice/training.rs` и `src/adapters/cli.rs`: режим `Training` (`jarvis training record wake --count N` и `jarvis training record background --duration S`) с реальной записью с микрофона в `data/kws_samples/` (16 кГц mono PCM16 WAV через `hound` + манифест с SHA-256).
- `src/voice/metrics.rs` и `jarvis voice evaluate`: расчёт FAR/час, FRR, задержки `p50/p95/max`, времени CPU и дельты RAM с предупреждением при длительности негативного теста `< 1 ч`.
- `tools/kws/{pipeline.py,README.md}`: валидация манифеста, сплиты `train/val/test` по непересекающимся `(speaker, session_id)`, `negative mining`, проверка совпадения препроцессинга с `FeatureConfigV1` и экспорт кандидата в ONNX.
- `tests/stage7b_wake_pipeline_training_and_metrics_tests.rs`: все 10 тестов зелёные.

Не сделано (предмет Этапа 8 и последующих этапов):
- Этап 8: финальный STT (`StreamingRecognizer` / `OfflineRecognizer`) на захваченном `CapturedVoiceQuery`, нормализация числительных/команд и отправка `InboundMessage { channel: Channel::Voice }` в `CoreHandle::submit`.
- Этапы 9 (TTS Piper и координация `Speaking`), 10 (AEC и barge-in), 11, 12A, 12B.

Ветка/тег: `stage-7b` → `main` / `done-7b`.

Принятые ADR:
- `ADR-0001`: собственный runner миграций SQLite с `schema_metadata` и SHA-256.
- `ADR-0002`: плоский YAML-frontmatter для совместимости с Obsidian.
- `ADR-0003`: автономный планировщик `JobScheduler` на `jiff` с leases и идемпотентной доставкой.

Ловушки для Этапа 8:
- Граница начала текста запроса в `AudioHistory` берётся строго из `CapturedVoiceQuery::query_start_sample` (`WakeAnchor::wake_end_sample`), чтобы само слово «Джарвис» не дублировалось в тексте запроса к LLM, но и первые слоги запроса не терялись.
- Повторное распознавание окна offline-моделью не называть streaming-интерфейсом (`StreamingRecognizer` и `OfflineRecognizer` — разные трейты, Приложение А).

Первый шаг следующей части (Этап 8):
- В новом чате прочитать `Ядро.md`, `8.md`, `для этапа 7-12.md`, `docs/api_notes/sherpa-onnx.md`, `docs/FILE_MAP.md`, `docs/HANDOFF.md`, `docs/IMPLEMENTATION_STATUS.md` и выдать план Этапа 8 без кода.