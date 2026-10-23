<!-- docs/api_notes/reqwest.md -->
# reqwest 0.12.12 — проверенные сигнатуры (Этап 0)

Features в `Cargo.toml`:
`default-features = false, features = ["rustls-tls", "stream", "json"]`

## Построение изолированного локального клиента без системного прокси
```rust
pub fn builder() -> ClientBuilder;
impl ClientBuilder {
    pub fn no_proxy(self) -> ClientBuilder;
    pub fn connect_timeout(self, timeout: Duration) -> ClientBuilder;
    pub fn pool_idle_timeout<D: Into<Option<Duration>>>(self, val: D) -> ClientBuilder;
    pub fn build(self) -> reqwest::Result<Client>;
}

impl Response {
    pub fn status(&self) -> StatusCode;
    pub fn bytes_stream(self) -> impl Stream<Item = reqwest::Result<bytes::Bytes>>;
    pub async fn json<T: DeserializeOwned>(self) -> reqwest::Result<T>;
    pub async fn text(self) -> reqwest::Result<String>;
}