<!-- docs/HANDOFF.md -->
# HANDOFF после Этапа 10 (Дуплекс, AEC, полудуплекс, barge-in и надёжный stop на колонках)
Сделано в Этапе 10:
- `docs/adr/0004-echo-canceller-and-duplex-modes.md`: принят `ADR-0004`, вводящий в контракт трейт `EchoCanceller`, паспорт `AecBackendMetadata`, синхронизатор `EchoReferenceTimeline` и 4 режима дуплекса `DuplexMode`.
- `src/voice/aec.rs`: реализованы `EchoReferenceTimeline` (выравнивание `capture_sample_index` и `render_sample_index` 16 кГц mono после `speech_gain`, оценка задержки по взаимной корреляции, оценка и компенсация clock drift через дробную интерполяцию, сброс при разрыве `discontinuity_gap_samples`), трейт `EchoCanceller`, `NlmsEchoCanceller` (адаптивный блочный NLMS с защитой от double-talk и NLP), `WindowsVoiceDspProbeBackend`, `PassthroughEchoCanceller` и `ScriptedEchoCanceller`.
- `src/voice/barge_in.rs`: реализованы 4 явно видимых режима `DuplexMode::{Headphones, SpeakersWithAec, SpeakersHalfDuplexWake, HalfDuplexStrict}` (по умолчанию `SpeakersHalfDuplexWake` для колонок владельца), `DuplexVoiceController`, единый надёжный stop `trigger_unified_stop` через `CoreHandle::cancel(CancelTarget::CurrentInteractive)` + мгновенное глушение `TtsPlaybackController` (не требует ответа LLM, свободного GPU или очереди), wake-word barge-in и опциональный free barge-in с гистерезисом, минимальной длительностью и признаками остаточного эха.
- `src/voice/playback.rs`: добавлено управление `set_speech_gain` / `tts_ducking_gain`, применяемое одновременно к выходному PCM устройства и к `drain_aec_reference_16k`.
- `src/adapters/cli.rs` и `tests/stage10_aec_duplex_barge_in_and_stop_tests.rs`: добавлены CLI-команды `jarvis voice stop` и `jarvis voice duplex-status`, а также интеграционные тесты всех сценариев и 6 метрик `BargeInEvaluationReport`.

Не сделано (предмет Этапов 11, 12A и 12B):
- Этап 11: локальные файловые и системные навыки с проверками безопасности и подтверждениями (`cap-std`, `dunce`, `ignore`).
- Этапы 12A и 12B: сквозная стабилизация, нагрузочные испытания, проверка бюджетов RAM/VRAM/CPU и release profile.

Ветка/тег: `stage-10` → `main` / `done-10`.

Принятые ADR:
- `ADR-0001`: собственный runner миграций SQLite с `schema_metadata` и SHA-256.
- `ADR-0002`: плоский YAML-frontmatter для совместимости с Obsidian.
- `ADR-0003`: автономный планировщик `JobScheduler` на `jiff` с leases и идемпотентной доставкой.
- `ADR-0004`: трейт `EchoCanceller`, синхронизация таймлайнов capture/render и режимы дуплекса с безопасным fallback на колонках.

Первый шаг следующей части (Этап 11):
- В новом чате прочитать `Ядро.md`, `11.md`, `docs/FILE_MAP.md`, `docs/HANDOFF.md`, `docs/IMPLEMENTATION_STATUS.md` и выдать план Этапа 11 без кода.