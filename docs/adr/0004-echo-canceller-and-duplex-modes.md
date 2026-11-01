<!-- docs/adr/0004-echo-canceller-and-duplex-modes.md -->
# ADR-0004: Контракт `EchoCanceller`, синхронизация таймлайнов capture/render и режимы дуплекса на колонках

- **Статус:** Принято (Этап 10)
- **Дата:** 2026-11-01
- **Контекст:** У владельца целевой машины (Windows 10 x64, Ryzen 5 5500) используются колонки, а не наушники (`Ядро.md` §4, `10.md`). Во время работы TTS звук из колонок попадает в микрофон с акустической задержкой, возможным расхождением частот дискретизации (clock drift между USB-микрофоном и выходом звуковой карты) и нелинейными искажениями. Требуется обеспечить надёжную остановку ассистента («Джарвис, стоп», UI-кнопка, `/stop`, CLI) через единый `CoreHandle::cancel(CancelTarget::CurrentInteractive)` без обещаний, что AEC устранит любое эхо, и добавить в контракт трейт `EchoCanceller`.

## Решение

1. **Единый контракт `EchoCanceller` (`src/voice/aec.rs`):**
   - Вводится публичный трейт `EchoCanceller` с паспортом `AecBackendMetadata`, явно документирующим:
     - `supported_os`: `["windows-x86_64", "linux-x86_64", "macos"]`;
     - `frame_samples`: `160` (10 мс при 16 кГц mono; буферизатор принимает чанки кратные 160 или 512 отсчётам);
     - `sample_rate_hz`: `16_000`;
     - `dependencies`: чистый Rust (`std`), без внешних C++/CMake/ort зависимостей, чтобы не нарушать правило одного ONNX Runtime в процессе (`Ядро.md` §5) и гарантировать сборку под `x86_64-pc-windows-msvc`;
     - `license`: `MIT OR Apache-2.0`;
     - `double_talk_behavior`: заморозка шага адаптации весов фильтра (Geigel / энергетический детектор double-talk) для сохранения речи пользователя без разрушения коэффициентов фильтра;
     - `supports_delay_estimation`: `true`.
   - Поддерживаемые реализации:
     - `NlmsEchoCanceller` — блочный нормализованный адаптивный фильтр (NLMS) с оценкой акустической задержки по взаимной корреляции (`DelayEstimator`), защитой от double-talk, нелинейным подавлением остаточного эха (NLP/center-clipping при отсутствии double-talk) и расчётом метрик `erle_db` и `echo_return_similarity`.
     - `WindowsVoiceDspProbeBackend` — диагностическая обёртка системного WASAPI Voice Capture DSP на Windows 10 (проверяет конфигурацию устройства; если аппаратный/системный AEC не подтверждён на выбранном микрофоне, делегирует в встроенный `NlmsEchoCanceller` и рекомендует режим `SpeakersHalfDuplexWake`).
     - `PassthroughEchoCanceller` и `ScriptedEchoCanceller` (`is_test_double = true`).

2. **Синхронизация таймлайнов `EchoReferenceTimeline`:**
   - Вместо наивного вычитания несинхронных массивов вводится `EchoReferenceTimeline`, ведущий:
     - `capture_sample_index` и `render_sample_index` (16 кГц mono после `tts_ducking_gain` и финального ресемплинга);
     - оценку задержки `estimated_delay_samples` в окне `[0 .. max_delay_samples]`;
     - оценку `drift_ppm` между часами захвата и вывода с дробной линейной интерполяцией reference-окна;
     - детектор разрывов `discontinuity_count` с автоматическим мягким сбросом (`reset`) при пропуске кадров или смене `GenerationId`.

3. **Четыре явно видимых режима дуплекса (`DuplexMode` в `src/voice/barge_in.rs`):**
   - `Headphones` — полный дуплекс (не основной для владельца).
   - `SpeakersWithAec` — полный дуплекс после акустических испытаний (включает wake-word barge-in и опциональный free barge-in с гистерезисом, минимальной длительностью и контролем остаточного эха).
   - `SpeakersHalfDuplexWake` (**по умолчанию для колонок**) — во время TTS работают микрофон, `tts_ducking_gain`, AEC/reference-фильтр, строгий порог `speaking_threshold` и `EchoTextFilter`; принимаются только команды после «Джарвис» («стоп», «хватит», «подожди» или новый запрос).
   - `HalfDuplexStrict` (резерв при плохой акустике) — во время TTS голосом распознаётся только «Джарвис, стоп/хватит/подожди»; кнопка UI и `/stop` работают всегда.
   - При превышении допустимого FAR во время озвучки выполняется автоматическая деградация `SpeakersWithAec -> SpeakersHalfDuplexWake -> HalfDuplexStrict` без занижения порога KWS.

## Последствия
- Сборка `x86_64-pc-windows-msvc` остаётся на 100% воспроизводимой без внешних C/C++ SDK.
- Ассистент остаётся полностью управляемым при любой акустике комнаты.