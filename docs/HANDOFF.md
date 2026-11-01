<!-- docs/HANDOFF.md -->
# HANDOFF после Этапа 8 (Финальный и потоковый STT, нормализация речи, автомат голосовой сессии и WAV replay)
Сделано в Этапе 8:
- `src/voice/stt.rs`: разделены трейты `StreamingRecognizer` (`accept_audio_16k -> partial -> finalize -> reset`) и `OfflineRecognizer` (`recognize(segment_16k) -> SttResult`); реализованы `ToneStreamingRecognizer` (8 кГц CTC, чанк 300 мс) и `GigaAmOfflineRecognizer` (16 кГц transducer) с проверкой SHA-256 по `models/manifest.toml` и честным статусом `SttBackendAvailability::Disabled` при отсутствии весов, а также явно маркированные `ScriptedStreamingRecognizer` и `ScriptedOfflineRecognizer` (`is_test_double = true`).
- `src/voice/dsp.rs`: добавлен `StatefulResampler16kTo8k` (`rubato::FftFixedIn`, `16 кГц -> 8 кГц`) с антиалиасинговой НЧ-фильтрацией, `flush_into` и `reset`.
- `src/voice/normalizer.rs`: `VoiceTranscriptNormalizer` сохраняет `raw_text`, удаляет начальное слово «Джарвис» только при подтверждённой начальной активации (сохраняя «как пишется слово Джарвис»), не переписывает отрицания («нет, не ...»), числа, даты и имена, помечает неоднозначные параметры (`AmbiguousParameterNeedsClarification`) и выделяет голосовые команды отмены («стоп», «хватит», «отмена»).
- `src/voice/pipeline.rs`: автомат `VoiceSessionPipeline` с внутренними подшагами `Endpointing`, `Submitted` и `ReadyForNextWake`, которые никогда не публикуются в `UiEvent` (наружу уходят только канонические `VoiceState` из Ядра §6). Реализованы `followup_window_ms`, `end_pause_ms` (650–900 мс), расширение паузы на незавершённых союзах/предлогах (`clause_continuation_pause_ms`), `dictation_mode`, гейтинг `PartialTranscript` строго после `WakeConfirmed`, локальный read-only `SpeculativeContextTracker` с инвалидацией при пересмотре гипотезы и отправка единственного `InboundMessage { channel: Channel::Voice }` в `CoreHandle::submit` (или `CoreHandle::cancel` для «Джарвис, стоп» без обращения к LLM).
- `src/voice/audio_io.rs` и `src/adapters/cli.rs`: трейт `AudioInputSource` (`WavFileInputSource` на `hound` с downmix и ресемплингом в 16 кГц mono, `InMemoryAudioInputSource`) и команда CLI `jarvis voice replay <файл.wav>`.
- `tests/stage8_stt_pipeline_and_replay_tests.rs`: все 8 интеграционных и регрессионных тестов зелёные.

Не сделано (предмет Этапа 9 и последующих этапов):
- Этап 9: синтез речи TTS (Piper с русским голосом), подготовка текста для озвучки (фильтрация кода/URL/таблиц, запрет произнесения слова «Джарвис» для защиты от самоактивации через колонки) и связка очереди воспроизведения TTS с `VoiceSessionPipeline::update_downstream_lifecycle`.
- Этапы 10 (AEC и barge-in), 11, 12A, 12B.

Ветка/тег: `stage-8` → `main` / `done-8`.

Принятые ADR:
- `ADR-0001`: собственный runner миграций SQLite с `schema_metadata` и SHA-256.
- `ADR-0002`: плоский YAML-frontmatter для совместимости с Obsidian.
- `ADR-0003`: автономный планировщик `JobScheduler` на `jiff` с leases и идемпотентной доставкой.

Ловушки для Этапа 9:
- У владельца КОЛОНКИ (не наушники, §4 Ядра): TTS никогда не должен произносить слово «Джарвис», а текущая озвучиваемая фраза должна передаваться в `VoiceSessionPipeline::update_downstream_lifecycle(..., current_tts_utterance)` для `EchoTextFilter` и повышенного порога `speaking_threshold`.
- Статус `VoiceState::Speaking` не должен сбрасываться в `Standby` между предложениями одного ответа, пока `tts_generation_active == true` или очередь воспроизведения не пуста.

Первый шаг следующей части (Этап 9):
- В новом чате прочитать `Ядро.md`, `9.md`, `для этапа 7-12.md`, `docs/FILE_MAP.md`, `docs/HANDOFF.md`, `docs/IMPLEMENTATION_STATUS.md` и выдать план Этапа 9 без кода.