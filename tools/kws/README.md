<!-- tools/kws/README.md -->
# Инструментарий подготовки данных и обучения KWS (`tools/kws`)

Каталог `tools/kws` предназначен для офлайн-обработки записей владельца из `data/kws_samples/`,
разбиения выборок, поиска трудных негативных примеров (`negative mining`), сверки препроцессинга
с Rust-модулем `src/voice/features.rs` (`FeatureConfigV1`) и экспорта модели в ONNX (п. 5 `7.md`).

Production-оркестратор всегда остаётся на Rust (`jarvis.exe`, `OwwWake` на `tract-onnx` + `AsrTextWake`).
Любая обученная или сторонняя модель считается **кандидатом**, пока не пройдёт проверку
`jarvis voice evaluate` (FAR/час, FRR, задержка) на реальных записях владельца.

## Конвейер команд

1. **Запись реальных примеров через CLI (или кнопку в Web UI / оверлее):**
   ```powershell
   cargo run -- training record wake --count 10 --speaker owner --distance 50 --noise quiet
   cargo run -- training record background --duration 60 --speaker tv_news --distance 150 --noise tv