<!-- docs/HANDOFF.md -->
# HANDOFF после Этапа 9 (Низколатентный TTS, нормализация речи, кэш аудио и мгновенная отмена)
Сделано в Этапе 9:
- `src/voice/tts_normalizer.rs` + `config/phonetics_ru.toml`: реализованы потоковый `StatefulSentenceSplitter` (сокращения, десятичные дроби, версии `v1.99.1`, инициалы, URL, скобки, код и лимит длины) и детерминированный `TtsTextNormalizer` (разделение «Экран vs Голос» через `SpeechFormattingMode::{ConversationalSafe, ReadFull}`, чтение чисел/единиц «8 кГц → восемь килогерц», дат, времени, аббревиатур и латинских терминов по границам слов, а также полная блокировка слова «Джарвис» / «Jarvis» для защиты от самоактивации через колонки).
- `src/voice/tts_cache.rs`: дисковый кэш `TtsAudioCache` с SHA-256 ключом от `(text_sha256, model_sha256, voice_id, speaker_id, sample_rate_hz, normalizer_version, length_scale, noise_scale, noise_w)` и проверкой JSON-метаданных формата и SHA-256 PCM при чтении.
- `src/voice/tts.rs`: канонический трейт `TtsEngine`, базовый движок `PiperEngine` (с валидацией SHA-256 модели и лицензии по `models/manifest.toml`), правило отбора кандидатов `TtsCandidatePolicyConfig::evaluate_candidate_switch` (одобрение владельцем на слух + прирост RAM ≤ 600 МБ + свободной RAM ≥ 2048 МБ + личная лицензия), `SidecarTtsEngine` и тестовый `ScriptedTtsEngine` (`is_test_double = true`).
- `src/voice/playback.rs`: `TtsPlaybackController` принимает исключительно `ResponseSegment` после `PublicationGate` / `PassThroughGate`, отвергает `SpeechPolicy::TextOnly`, `VerificationState::Disputed` и непроверенные `VerifyBeforeSpeak` (инвариант N13), ограничивает очереди сегментов и длительности PCM (N6), выполняет ресемплинг к формату выходного устройства вне RT-колбэка, по `cancel_generation` мгновенно инвалидирует `GenerationId`, глушит `AudioOutputSink`, отбрасывает late chunks (N5) и фиксирует `last_logical_stop_latency_ms` и `last_audible_stop_latency_ms`.
- Подготовлен буфер `drain_aec_reference_16k` (16 кГц mono после финального микширования/ресемплинга) для AEC этапа 10, а также связка `TtsSpeakingLifecycleState` с `VoiceSessionPipeline::update_downstream_lifecycle` (`VoiceState::Speaking` и `EchoTextFilter`).
- `src/adapters/cli.rs` и `tests/stage9_tts_normalizer_playback_and_cancel_tests.rs`: добавлена команда `jarvis voice speak` (`--mode safe|full`, `--test-cancel`) и интеграционные тесты этапа 9.

Не сделано (предмет Этапа 10 и последующих этапов):
- Этап 10: подавление акустического эха (AEC) с использованием reference-сигнала `drain_aec_reference_16k`, дуплексный/полудуплексный контур и barge-in (прерывание голосом во время `Speaking`).
- Этапы 11 (файловые и системные навыки), 12A и 12B (финальная стабилизация и проверка бюджетов).

Ветка/тег: `stage-9` → `main` / `done-9`.

Принятые ADR:
- `ADR-0001`: собственный runner миграций SQLite с `schema_metadata` и SHA-256.
- `ADR-0002`: плоский YAML-frontmatter для совместимости с Obsidian.
- `ADR-0003`: автономный планировщик `JobScheduler` на `jiff` с leases и идемпотентной доставкой.

Ловушки для Этапа 10:
- У владельца КОЛОНКИ (не наушники, §4 Ядра): если оценка качества подавления эха (ERLE / задержка выравнивания между `drain_aec_reference_16k` и микрофоном) оказывается недостаточной, контур обязан автоматически переключаться в надёжный полудуплекс (повышенные пороги `speaking_threshold` + `EchoTextFilter`), не допуская ложной самоактивации.

Первый шаг следующей части (Этап 10):
- В новом чате прочитать `Ядро.md`, `10.md`, `для этапа 7-12.md`, `docs/FILE_MAP.md`, `docs/HANDOFF.md`, `docs/IMPLEMENTATION_STATUS.md` и выдать план Этапа 10 без кода.