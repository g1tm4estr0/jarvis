### 2. `docs/api_notes/tract-onnx.md` (целиком)

```markdown
<!-- docs/api_notes/tract-onnx.md -->
# API Notes: `tract-onnx` (docs.rs)

- **Crate в `Cargo.toml`**: `tract-onnx = { version = "0.23.9", optional = true }` (feature `oww`)
- **Импорт в Rust**: `use tract_onnx::prelude::*;`
- **Документация**: <https://docs.rs/tract-onnx/0.23.9/tract_onnx/>
- **Назначение (Ядро §5, `7.md`)**: чистый Rust-движок для конвейера `openWakeWord` (`melspectrogram.onnx` → `embedding_model.onnx` → классификатор `jarvis.onnx`) без создания второго экземпляра C++ ONNX Runtime в процессе.

## Основные типы и сигнатуры (`tract_onnx::prelude`)

```rust
use std::path::Path;
use tract_onnx::prelude::*;

// Точка входа фреймворка ONNX:
pub fn onnx() -> tract_onnx::Onnx;

// Трейт Framework (реализован для Onnx):
pub trait Framework<ProtoModel, Model> {
    fn model_for_path(&self, p: impl AsRef<Path>) -> TractResult<Model>;
    fn model_for_read(&self, r: &mut dyn std::io::Read) -> TractResult<Model>;
}

// Загрузка и типизация графа:
impl InferenceModel {
    pub fn with_input_fact(
        self,
        input_id: usize,
        fact: InferenceFact,
    ) -> TractResult<Self>;

    pub fn into_optimized(self) -> TractResult<TypedModel>;
    pub fn into_typed(self) -> TractResult<TypedModel>;
}

impl TypedModel {
    pub fn into_optimized(self) -> TractResult<TypedModel>;
    pub fn into_runnable(self) -> TractResult<TypedRunnableModel<TypedModel>>;
}

// Псевдоним плана исполнения:
pub type SimplePlan<F, O, M> = TypedRunnableModel<M>;

// Запуск инференса на CPU:
impl TypedRunnableModel<TypedModel> {
    pub fn run(&self, inputs: TVec<TValue>) -> TractResult<TVec<TValue>>;
}

// Формирование входного тензора и чтение результата:
// let input: Tensor = tract_ndarray::Array2::<f32>::from_shape_vec((1, n_samples), data)?
//     .into_tensor();
// let outputs: TVec<TValue> = runnable.run(tvec!(input.into()))?;
// let scores: &[f32] = outputs[0].as_slice::<f32>()?;