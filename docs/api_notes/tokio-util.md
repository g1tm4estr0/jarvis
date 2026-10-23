<!-- docs/api_notes/tokio-util.md -->
# tokio-util 0.7.13 — проверенные сигнатуры (Этап 0)

Features в `Cargo.toml`: `features = ["rt"]`

## CancellationToken
```rust
use tokio_util::sync::CancellationToken;

impl CancellationToken {
    pub fn new() -> Self;
    pub fn cancel(&self);
    pub fn is_cancelled(&self) -> bool;
    pub fn cancelled(&self) -> WaitForCancellationFuture<'_>;
    pub fn child_token(&self) -> Self;
}