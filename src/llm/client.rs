// src/llm/client.rs
use std::collections::VecDeque;
use std::pin::Pin;
use std::time::{Duration, Instant};
use futures::stream::{self, Stream, StreamExt};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use crate::config::LlmConfig;
use crate::error::LlmError;
use crate::llm::output_parser::StatefulOutputParser;
use crate::llm::protocol::{
    FinishReason, LlmEvent, LlmRequest, TokenUsage, ToolCallAccumulator,
};
use crate::llm::{LlmBackend, LlmEventStream};

#[derive(Clone)]
pub struct LlamaHttpClient {
    inner: Client,
    cfg: LlmConfig,
    api_key: Option<String>,
}

impl LlamaHttpClient {
    pub fn new(cfg: LlmConfig) -> Result<Self, LlmError> {
        Self::with_api_key(cfg, None)
    }

    pub fn with_api_key(cfg: LlmConfig, api_key: Option<String>) -> Result<Self, LlmError> {
        let inner = Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_millis(cfg.connect_timeout_ms))
            .pool_idle_timeout(Duration::from_secs(90))
            .build()
            .map_err(|e| LlmError::Transport(format!("failed to build reqwest client: {e}")))?;

        Ok(Self {
            inner,
            cfg,
            api_key,
        })
    }

    pub fn config(&self) -> &LlmConfig {
        &self.cfg
    }

    pub fn http(&self) -> &Client {
        &self.inner
    }

    pub fn endpoint_url(&self, path: &str) -> String {
        let base = self.cfg.base_url.trim_end_matches('/');
        let suffix = path.trim_start_matches('/');
        format!("{base}/{suffix}")
    }

    /// Проверяет по GET /slots, остановилась ли генерация на всех слотах сервера.
    /// Возвращает:
    /// - `Ok(Some(true))` — все слоты свободны (`is_processing == false` и `state == 0`, если поля присутствуют);
    /// - `Ok(Some(false))` — хотя бы один слот ещё занят;
    /// - `Ok(None)` — endpoint `/slots` отключён или не содержит данных о занятости.
    pub async fn check_slots_idle(&self) -> Result<Option<bool>, LlmError> {
        let url = self.endpoint_url("/slots");
        let mut req = self
            .inner
            .get(&url)
            .timeout(Duration::from_millis(self.cfg.connect_timeout_ms.min(2000)));
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(_) => return Ok(None),
        };
        if !resp.status().is_success() {
            return Ok(None);
        }

        let body: Value = match resp.json().await {
            Ok(v) => v,
            Err(_) => return Ok(None),
        };

        let Some(arr) = body.as_array() else {
            return Ok(None);
        };
        if arr.is_empty() {
            return Ok(None);
        }

        let mut saw_status_field = false;
        for slot in arr {
            if let Some(proc_flag) = slot.get("is_processing").and_then(Value::as_bool) {
                saw_status_field = true;
                if proc_flag {
                    return Ok(Some(false));
                }
            } else if let Some(state_num) = slot.get("state").and_then(Value::as_u64) {
                saw_status_field = true;
                if state_num != 0 {
                    return Ok(Some(false));
                }
            }
        }

        if saw_status_field {
            Ok(Some(true))
        } else {
            Ok(None)
        }
    }

    /// Ожидает освобождения слота на сервере после закрытия SSE-потока при отмене.
    /// Возвращает `true`, если остановка подтверждена через `/slots`, или `false`,
    /// если `/slots` недоступен либо истёк `cancel_grace_timeout_ms`.
    pub async fn wait_until_backend_stopped(&self) -> bool {
        let deadline = Instant::now() + Duration::from_millis(self.cfg.cancel_grace_timeout_ms);
        let poll_interval = Duration::from_millis(60);

        loop {
            match self.check_slots_idle().await {
                Ok(Some(true)) => return true,
                Ok(Some(false)) => {
                    if Instant::now() >= deadline {
                        return false;
                    }
                    tokio::time::sleep(poll_interval).await;
                }
                Ok(None) | Err(_) => {
                    // Сервер не отдаёт наблюдаемый статус слотов — выдерживаем консервативную паузу
                    let fallback_wait =
                        Duration::from_millis(self.cfg.cancel_grace_timeout_ms.min(250));
                    tokio::time::sleep(fallback_wait).await;
                    return false;
                }
            }
        }
    }

    pub fn build_chat_completions_body(req: &LlmRequest) -> Value {
        let mut body = json!({
            "messages": req.messages,
            "stream": true,
            "stream_options": { "include_usage": true },
        });

        if let Some(max_tokens) = req.options.max_tokens {
            body["max_tokens"] = json!(max_tokens);
        }
        if let Some(temp) = req.options.temperature {
            body["temperature"] = json!(temp);
        }
        if let Some(top_p) = req.options.top_p {
            body["top_p"] = json!(top_p);
        }
        if let Some(seed) = req.options.seed {
            body["seed"] = json!(seed);
        }
        if let Some(enable_thinking) = req.options.enable_thinking {
            body["chat_template_kwargs"] = json!({
                "enable_thinking": enable_thinking
            });
        }
        if let Some(schema) = &req.options.json_schema {
            body["response_format"] = json!({
                "type": "json_schema",
                "json_schema": {
                    "name": "response",
                    "strict": true,
                    "schema": schema
                }
            });
        }
        if let Some(tools) = &req.options.tools {
            if !tools.is_empty() {
                body["tools"] = Value::Array(tools.clone());
            }
        }

        body
    }
}

impl LlmBackend for LlamaHttpClient {
    fn stream(
        &self,
        req: LlmRequest,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>>
    {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(LlmError::Cancelled);
            }

            let started_at = Instant::now();
            let connect_timeout = Duration::from_millis(self.cfg.connect_timeout_ms);
            let read_timeout = Duration::from_millis(self.cfg.read_timeout_ms);
            let overall_timeout = Duration::from_millis(self.cfg.overall_timeout_ms);
            let overall_deadline = started_at + overall_timeout;

            let url = self.endpoint_url("/v1/chat/completions");
            let body = Self::build_chat_completions_body(&req);

            let mut http_req = self.inner.post(&url).json(&body);
            if let Some(key) = &self.api_key {
                http_req = http_req.bearer_auth(key);
            }

            let send_fut = http_req.send();
            let response = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(LlmError::Cancelled),
                res = tokio::time::timeout(connect_timeout.min(overall_timeout), send_fut) => {
                    match res {
                        Ok(Ok(resp)) => resp,
                        Ok(Err(err)) => return Err(classify_reqwest_error(err, started_at)),
                        Err(_) => {
                            return Err(LlmError::Timeout {
                                phase: "connect".to_string(),
                                elapsed_ms: started_at.elapsed().as_millis() as u64,
                            });
                        }
                    }
                }
            };

            let status = response.status();
            if !status.is_success() {
                let err_body = response.text().await.unwrap_or_default();
                return Err(classify_http_status_error(status, &err_body));
            }

            let byte_stream = response.bytes_stream();
            let decoder = SseStreamState::new(
                byte_stream,
                cancel,
                started_at,
                read_timeout,
                overall_deadline,
                self.cfg.max_sse_event_bytes,
                self.cfg.max_response_bytes,
            );

            let stream = stream::unfold(decoder, |mut state| async move {
                let item = state.next_event().await?;
                Some((item, state))
            });

            Ok(Box::pin(stream) as LlmEventStream)
        })
    }
}

/// Побайтовый декодер UTF-8 + SSE поверх произвольных сетевых чанков.
pub struct SseByteStreamDecoder {
    utf8_tail: Vec<u8>,
    line_buf: String,
    current_event_data: Vec<String>,
    current_event_bytes: usize,
    total_received_bytes: usize,
    max_sse_event_bytes: usize,
    max_response_bytes: usize,
    output_parser: StatefulOutputParser,
    tool_accum: ToolCallAccumulator,
    pending_finish_reason: Option<FinishReason>,
    finished_emitted: bool,
}

impl SseByteStreamDecoder {
    pub fn new(max_sse_event_bytes: usize, max_response_bytes: usize) -> Self {
        Self {
            utf8_tail: Vec::with_capacity(4),
            line_buf: String::new(),
            current_event_data: Vec::new(),
            current_event_bytes: 0,
            total_received_bytes: 0,
            max_sse_event_bytes,
            max_response_bytes,
            output_parser: StatefulOutputParser::new(),
            tool_accum: ToolCallAccumulator::new(),
            pending_finish_reason: None,
            finished_emitted: false,
        }
    }

    pub fn is_finished(&self) -> bool {
        self.finished_emitted
    }

    pub fn push_bytes(&mut self, chunk: &[u8]) -> Result<Vec<LlmEvent>, LlmError> {
        if self.finished_emitted || chunk.is_empty() {
            return Ok(Vec::new());
        }

        self.total_received_bytes = self.total_received_bytes.saturating_add(chunk.len());
        if self.total_received_bytes > self.max_response_bytes {
            return Err(LlmError::Protocol(format!(
                "accumulated response size ({}) exceeded max_response_bytes ({})",
                self.total_received_bytes, self.max_response_bytes
            )));
        }

        let decoded_str = self.decode_utf8_streaming(chunk)?;
        self.line_buf.push_str(&decoded_str);

        if self.line_buf.len() > self.max_sse_event_bytes {
            return Err(LlmError::Protocol(format!(
                "SSE line buffer ({}) exceeded max_sse_event_bytes ({})",
                self.line_buf.len(),
                self.max_sse_event_bytes
            )));
        }

        let mut out = Vec::new();
        while let Some(nl_pos) = self.line_buf.find('\n') {
            let mut line = self.line_buf[..nl_pos].to_string();
            self.line_buf.drain(..=nl_pos);
            if line.ends_with('\r') {
                line.pop();
            }

            self.process_sse_line(&line, &mut out)?;
            if self.finished_emitted {
                break;
            }
        }

        Ok(out)
    }

    pub fn finish_eof(&mut self) -> Result<Vec<LlmEvent>, LlmError> {
        if self.finished_emitted {
            return Ok(Vec::new());
        }

        if !self.utf8_tail.is_empty() {
            return Err(LlmError::Protocol(
                "incomplete UTF-8 sequence at end of HTTP stream".to_string(),
            ));
        }

        let mut out = Vec::new();
        if !self.line_buf.is_empty() {
            let mut tail_line = std::mem::take(&mut self.line_buf);
            if tail_line.ends_with('\r') {
                tail_line.pop();
            }
            self.process_sse_line(&tail_line, &mut out)?;
        }

        if !self.current_event_data.is_empty() && !self.finished_emitted {
            self.dispatch_sse_event(&mut out)?;
        }

        if !self.finished_emitted {
            if let Some(reason) = self.pending_finish_reason.take() {
                self.emit_final_events(reason, &mut out)?;
            } else {
                return Err(LlmError::Protocol(
                    "unexpected EOF before [DONE] or finish_reason".to_string(),
                ));
            }
        }

        Ok(out)
    }

    fn decode_utf8_streaming(&mut self, chunk: &[u8]) -> Result<String, LlmError> {
        let mut combined = Vec::with_capacity(self.utf8_tail.len() + chunk.len());
        combined.extend_from_slice(&self.utf8_tail);
        combined.extend_from_slice(chunk);
        self.utf8_tail.clear();

        let mut out = String::new();
        let mut cursor = 0;

        while cursor < combined.len() {
            match std::str::from_utf8(&combined[cursor..]) {
                Ok(valid) => {
                    out.push_str(valid);
                    break;
                }
                Err(err) => {
                    let valid_len = err.valid_up_to();
                    if valid_len > 0 {
                        let valid_str =
                            std::str::from_utf8(&combined[cursor..cursor + valid_len])
                                .map_err(|e| LlmError::Protocol(format!("UTF-8 error: {e}")))?;
                        out.push_str(valid_str);
                        cursor += valid_len;
                    }

                    match err.error_len() {
                        None => {
                            // Неполная многобайтовая UTF-8 последовательность на самом конце чанка
                            self.utf8_tail.extend_from_slice(&combined[cursor..]);
                            break;
                        }
                        Some(_) => {
                            return Err(LlmError::Protocol(
                                "invalid UTF-8 byte sequence in SSE stream".to_string(),
                            ));
                        }
                    }
                }
            }
        }

        Ok(out)
    }

    fn process_sse_line(&mut self, line: &str, out: &mut Vec<LlmEvent>) -> Result<(), LlmError> {
        if line.is_empty() {
            // Пустая строка завершает текущее SSE-событие
            if !self.current_event_data.is_empty() {
                self.dispatch_sse_event(out)?;
            }
            return Ok(());
        }

        if line.starts_with(':') {
            // Keepalive-комментарий (`: keepalive` или `: ping`)
            return Ok(());
        }

        if let Some(rest) = line.strip_prefix("data:") {
            let payload = rest.strip_prefix(' ').unwrap_or(rest);
            let added = payload.len() + 1;
            self.current_event_bytes = self.current_event_bytes.saturating_add(added);
            if self.current_event_bytes > self.max_sse_event_bytes {
                return Err(LlmError::Protocol(format!(
                    "single SSE event size ({}) exceeded max_sse_event_bytes ({})",
                    self.current_event_bytes, self.max_sse_event_bytes
                )));
            }
            self.current_event_data.push(payload.to_string());
        }

        Ok(())
    }

    fn dispatch_sse_event(&mut self, out: &mut Vec<LlmEvent>) -> Result<(), LlmError> {
        let data = self.current_event_data.join("\n");
        self.current_event_data.clear();
        self.current_event_bytes = 0;

        let trimmed = data.trim();
        if trimmed.is_empty() {
            return Ok(());
        }

        if trimmed == "[DONE]" {
            if !self.finished_emitted {
                let reason = self
                    .pending_finish_reason
                    .take()
                    .unwrap_or(FinishReason::Stop);
                self.emit_final_events(reason, out)?;
            }
            return Ok(());
        }

        let json_val: Value = serde_json::from_str(trimmed).map_err(|e| {
            LlmError::Protocol(format!("malformed JSON in SSE data payload: {e}"))
        })?;

        if let Some(err_obj) = json_val.get("error") {
            return Err(classify_stream_error_object(err_obj));
        }

        if let Some(usage_obj) = json_val.get("usage").and_then(Value::as_object) {
            let prompt_tokens = usage_obj
                .get("prompt_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            let completion_tokens = usage_obj
                .get("completion_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            let total_tokens = usage_obj
                .get("total_tokens")
                .and_then(Value::as_u64)
                .unwrap_or((prompt_tokens + completion_tokens) as u64)
                as u32;
            let reasoning_tokens = usage_obj
                .get("completion_tokens_details")
                .and_then(|d| d.get("reasoning_tokens"))
                .and_then(Value::as_u64)
                .map(|v| v as u32);

            out.push(LlmEvent::Usage(TokenUsage {
                prompt_tokens,
                completion_tokens,
                reasoning_tokens,
                total_tokens,
            }));
        }

        if let Some(choices) = json_val.get("choices").and_then(Value::as_array) {
            for choice in choices {
                if let Some(delta) = choice.get("delta") {
                    let content = delta.get("content").and_then(Value::as_str);
                    let reasoning = delta
                        .get("reasoning_content")
                        .or_else(|| delta.get("reasoning"))
                        .and_then(Value::as_str);

                    let parsed_events = self.output_parser.push_structured(content, reasoning);
                    out.extend(parsed_events);

                    if let Some(tc_arr) = delta.get("tool_calls").and_then(Value::as_array) {
                        for tc in tc_arr {
                            let idx = tc
                                .get("index")
                                .and_then(Value::as_u64)
                                .map(|v| v as usize);
                            let id = tc.get("id").and_then(Value::as_str);
                            let func = tc.get("function");
                            let name = func
                                .and_then(|f| f.get("name"))
                                .and_then(Value::as_str);
                            let args_frag = func
                                .and_then(|f| f.get("arguments"))
                                .and_then(Value::as_str)
                                .unwrap_or("");

                            let ev = self.tool_accum.push_delta(idx, id, name, args_frag);
                            out.push(ev);
                        }
                    }
                }

                if let Some(fr_str) = choice.get("finish_reason").and_then(Value::as_str) {
                    self.pending_finish_reason = Some(FinishReason::from_wire(fr_str));
                }
            }
        }

        Ok(())
    }

    fn emit_final_events(
        &mut self,
        reason: FinishReason,
        out: &mut Vec<LlmEvent>,
    ) -> Result<(), LlmError> {
        let tail_events = self.output_parser.finish()?;
        out.extend(tail_events);

        let tool_accum = std::mem::take(&mut self.tool_accum);
        let tool_calls = tool_accum.finalize()?;

        self.finished_emitted = true;
        out.push(LlmEvent::Finished { reason, tool_calls });
        Ok(())
    }
}

struct SseStreamState<S> {
    byte_stream: Pin<Box<S>>,
    decoder: SseByteStreamDecoder,
    queued: VecDeque<Result<LlmEvent, LlmError>>,
    cancel: CancellationToken,
    started_at: Instant,
    read_timeout: Duration,
    overall_deadline: Instant,
    terminated: bool,
}

impl<S> SseStreamState<S>
where
    S: Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send,
{
    fn new(
        byte_stream: S,
        cancel: CancellationToken,
        started_at: Instant,
        read_timeout: Duration,
        overall_deadline: Instant,
        max_sse_event_bytes: usize,
        max_response_bytes: usize,
    ) -> Self {
        Self {
            byte_stream: Box::pin(byte_stream),
            decoder: SseByteStreamDecoder::new(max_sse_event_bytes, max_response_bytes),
            queued: VecDeque::new(),
            cancel,
            started_at,
            read_timeout,
            overall_deadline,
            terminated: false,
        }
    }

    async fn next_event(&mut self) -> Option<Result<LlmEvent, LlmError>> {
        loop {
            if let Some(ev) = self.queued.pop_front() {
                if ev.is_err() || matches!(ev, Ok(LlmEvent::Finished { .. })) {
                    self.terminated = true;
                }
                return Some(ev);
            }

            if self.terminated || self.decoder.is_finished() {
                return None;
            }

            if self.cancel.is_cancelled() {
                self.terminated = true;
                return Some(Err(LlmError::Cancelled));
            }

            let now = Instant::now();
            if now >= self.overall_deadline {
                self.terminated = true;
                return Some(Err(LlmError::Timeout {
                    phase: "overall".to_string(),
                    elapsed_ms: self.started_at.elapsed().as_millis() as u64,
                }));
            }

            let remaining_overall = self.overall_deadline.saturating_duration_since(now);
            let wait_limit = self.read_timeout.min(remaining_overall);

            let next_chunk = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => {
                    self.terminated = true;
                    return Some(Err(LlmError::Cancelled));
                }
                res = tokio::time::timeout(wait_limit, self.byte_stream.next()) => {
                    match res {
                        Ok(item) => item,
                        Err(_) => {
                            self.terminated = true;
                            let phase = if remaining_overall <= self.read_timeout {
                                "overall"
                            } else {
                                "read"
                            };
                            return Some(Err(LlmError::Timeout {
                                phase: phase.to_string(),
                                elapsed_ms: self.started_at.elapsed().as_millis() as u64,
                            }));
                        }
                    }
                }
            };

            match next_chunk {
                Some(Ok(bytes)) => match self.decoder.push_bytes(&bytes) {
                    Ok(events) => {
                        for ev in events {
                            self.queued.push_back(Ok(ev));
                        }
                    }
                    Err(err) => {
                        self.terminated = true;
                        return Some(Err(err));
                    }
                },
                Some(Err(err)) => {
                    self.terminated = true;
                    return Some(Err(classify_reqwest_error(err, self.started_at)));
                }
                None => match self.decoder.finish_eof() {
                    Ok(events) => {
                        for ev in events {
                            self.queued.push_back(Ok(ev));
                        }
                        if self.queued.is_empty() {
                            self.terminated = true;
                            return None;
                        }
                    }
                    Err(err) => {
                        self.terminated = true;
                        return Some(Err(err));
                    }
                },
            }
        }
    }
}

fn classify_reqwest_error(err: reqwest::Error, started_at: Instant) -> LlmError {
    if err.is_timeout() {
        return LlmError::Timeout {
            phase: "transport".to_string(),
            elapsed_ms: started_at.elapsed().as_millis() as u64,
        };
    }
    if err.is_connect() {
        return LlmError::BackendUnavailable(format!("connection failed: {err}"));
    }
    LlmError::Transport(err.to_string())
}

fn classify_http_status_error(status: StatusCode, body: &str) -> LlmError {
    let lower = body.to_lowercase();
    if status == StatusCode::PAYLOAD_TOO_LARGE
        || lower.contains("exceed_context_size")
        || lower.contains("context size")
        || lower.contains("maximum context length")
        || lower.contains("n_ctx")
    {
        return LlmError::ContextOverflow {
            requested_tokens: None,
            limit_tokens: None,
            details: format!("HTTP {}: {}", status.as_u16(), body.trim()),
        };
    }

    if matches!(
        status,
        StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT
    ) {
        return LlmError::BackendUnavailable(format!(
            "HTTP {}: {}",
            status.as_u16(),
            body.trim()
        ));
    }

    LlmError::Protocol(format!("HTTP {}: {}", status.as_u16(), body.trim()))
}

fn classify_stream_error_object(err_obj: &Value) -> LlmError {
    let msg = err_obj
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_else(|| err_obj.as_str().unwrap_or("unknown stream error"));
    let err_type = err_obj
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let lower = msg.to_lowercase();

    if err_type == "exceed_context_size_error"
        || lower.contains("context")
        || lower.contains("n_ctx")
    {
        let n_prompt = err_obj
            .get("n_prompt_tokens")
            .and_then(Value::as_u64)
            .map(|v| v as u32);
        let n_ctx = err_obj
            .get("n_ctx")
            .and_then(Value::as_u64)
            .map(|v| v as u32);
        return LlmError::ContextOverflow {
            requested_tokens: n_prompt,
            limit_tokens: n_ctx,
            details: msg.to_string(),
        };
    }

    LlmError::Protocol(format!("stream error from backend: {msg}"))
}