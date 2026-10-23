<!-- docs/api_notes/wiremock.md -->
# wiremock 0.6.2 — проверенные сигнатуры (Этап 0)

```rust
use wiremock::{Mock, MockServer, ResponseTemplate};
use wiremock::matchers::{method, path};

impl MockServer {
    pub async fn start() -> Self;
    pub fn uri(&self) -> String;
}

impl ResponseTemplate {
    pub fn new<S: Into<StatusCode>>(s: S) -> Self;
    pub fn insert_header<K, V>(self, key: K, value: V) -> Self;
    pub fn set_body_string<T: Into<String>>(self, body: T) -> Self;
    pub fn set_body_bytes<B: Into<Vec<u8>>>(self, body: B) -> Self;
}