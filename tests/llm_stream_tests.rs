// tests/llm_stream_tests.rs
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use bytes::Bytes;
use futures::stream;
use jarvis::config::LlmConfig;
use jarvis::error::LlmError;
use jarvis::llm::capabilities::{CapabilityState, LlmCapabilities};
use jarvis::llm::client::{LlamaHttpClient, SseByteStreamDecoder};
use jarvis::llm::protocol::{FinishReason, LlmEvent, LlmRequest};
use jarvis::llm::scheduler::LlmPermitGate;
use jarvis::llm::{LlmBackend, LlmEventStream};
use proptest::prelude::*;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn test_llm_config(base_url: String) -> LlmConfig {
    LlmConfig {
        base_url,
        declared_ctx: 8192,
        profile: "auto-detected".to_string(),
        model_gguf_path: None,
        llama_server_exe: None,
        connect_timeout_ms: 2000,
        read_timeout_ms: 2000,
        overall_timeout_ms: 5000,
        cancel_grace_timeout_ms: 200,
        max_sse_event_bytes: 65536,
        max_response_bytes: 1048576,
    }
}

// 1. Property-тест (proptest): произвольное побайтовое разбиение SSE-потока
//    (включая разрывы внутри кириллических UTF-8 символов, тегов <think></think>
//    и фрагментированных JSON-аргументов tool_calls).
proptest! {
    #[test]
    fn arbitrary_chunk_splits_preserve_utf8_tags_and_tool_calls(
        chunk_sizes in prop::collection::vec(1usize..17usize, 1..64)
    ) {
        let sse_stream = concat!(
            ": keepalive\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"<thi\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"nk>Размышление о Джарвисе</think>\\nПри\"}}]}\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"вет, мир!\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_42\",\"function\":{\"name\":\"find_note\",\"arguments\":\"{\\\"топик\\\":\\\"Джа\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"рвис\\\",\\\"limit\\\":3}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: {\"usage\":{\"prompt_tokens\":15,\"completion_tokens\":25,\"total_tokens\":40}}\n\n",
            "data: [DONE]\n\n"
        );

        let raw_bytes = sse_stream.as_bytes();
        let mut decoder = SseByteStreamDecoder::new(65536, 1048576);
        let mut events = Vec::new();

        let mut offset = 0usize;
        let mut step_idx = 0usize;
        while offset < raw_bytes.len() {
            let step = chunk_sizes[step_idx % chunk_sizes.len()];
            let end = (offset + step).min(raw_bytes.len());
            let chunk = &raw_bytes[offset..end];
            let chunk_events = decoder.push_bytes(chunk).expect("arbitrary byte split must succeed");
            events.extend(chunk_events);
            offset = end;
            step_idx += 1;
        }
        events.extend(decoder.finish_eof().expect("EOF after [DONE] must succeed"));

        let mut reasoning = String::new();
        let mut content = String::new();
        let mut finished_calls = Vec::new();
        let mut finish_reason = None;

        for ev in events {
            match ev {
                LlmEvent::ReasoningDelta(r) => reasoning.push_str(&r),
                LlmEvent::ContentDelta(c) => content.push_str(&c),
                LlmEvent::Finished { reason, tool_calls } => {
                    finish_reason = Some(reason);
                    finished_calls = tool_calls;
                }
                _ => {}
            }
        }

        prop_assert_eq!(reasoning, "Размышление о Джарвисе");
        prop_assert_eq!(content, "Привет, мир!");
        prop_assert_eq!(finish_reason, Some(FinishReason::ToolCalls));
        prop_assert_eq!(finished_calls.len(), 1);
        prop_assert_eq!(&finished_calls[0].id, "call_42");
        prop_assert_eq!(&finished_calls[0].name, "find_note");
        prop_assert_eq!(&finished_calls[0].arguments_json["топик"], "Джарвис");
        prop_assert_eq!(&finished_calls[0].arguments_json["limit"], 3);
    }
}

// 2. Тест: разорванный 2-байтовый и 4-байтовый UTF-8 символ прямо на границе сетевых чанков
//    и сборка фрагментированных JSON tool args.
#[test]
fn split_multibyte_utf8_and_fragmented_tool_json() {
    let payload = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"Тест 🚀 кириллицы\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"run\",\"arguments\":\"{\\\"ключ\\\":\\\"знач\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"ение\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    )
    .as_bytes();

    // Подаём строго по 1 байту, гарантируя разрыв каждого многобайтового UTF-8 символа
    let mut decoder = SseByteStreamDecoder::new(65536, 1048576);
    let mut events = Vec::new();
    for b in payload {
        events.extend(
            decoder
                .push_bytes(std::slice::from_ref(b))
                .expect("1-byte feeding must buffer UTF-8 cleanly"),
        );
    }
    events.extend(decoder.finish_eof().expect("clean finish"));

    let text: String = events
        .iter()
        .filter_map(|e| match e {
            LlmEvent::ContentDelta(s) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Тест 🚀 кириллицы");

    let finished = events
        .into_iter()
        .find_map(|e| match e {
            LlmEvent::Finished { tool_calls, .. } => Some(tool_calls),
            _ => None,
        })
        .expect("must emit Finished");
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].arguments_json["ключ"], "значение");
}

// 3. Тест: ошибка посередине потока (обрыв потока без [DONE] и stream error внутри SSE).
#[tokio::test]
async fn mid_stream_error_and_unexpected_eof_detected() {
    let mock_server = MockServer::start().await;

    // Сценарий А: сервер прислал первую дельту и закрыл соединение без [DONE] и без finish_reason
    let truncated_sse = "data: {\"choices\":[{\"delta\":{\"content\":\"Начало ответа...\"}}]}\n\n";
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(truncated_sse),
        )
        .up_to_n_times(1)
        .mount(&mock_server)
        .await;

    let client = LlamaHttpClient::new(test_llm_config(mock_server.uri())).unwrap();
    let gate = LlmPermitGate::with_llama_client(client.clone());

    let req1 = LlmRequest::new_simple_user("Проверка обрыва", Some(false));
    let mut got_partial = String::new();
    let err1 = gate
        .execute_exclusive(req1, CancellationToken::new(), |ev| {
            if let LlmEvent::ContentDelta(s) = ev {
                got_partial.push_str(s);
            }
        })
        .await
        .expect_err("truncated stream without [DONE] must return Protocol error");

    assert_eq!(got_partial, "Начало ответа...");
    assert!(matches!(err1, LlmError::Protocol(_)));

    // Сценарий Б: сервер в середине SSE-потока присылает объект error (exceed_context_size_error)
    let mid_stream_err_sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"Часть 1\"}}]}\n\n",
        "data: {\"error\":{\"message\":\"Prompt exceeds n_ctx\",\"type\":\"exceed_context_size_error\",\"n_prompt_tokens\":9000,\"n_ctx\":8192}}\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(mid_stream_err_sse),
        )
        .mount(&mock_server)
        .await;

    let req2 = LlmRequest::new_simple_user("Проверка переполнения", Some(false));
    let err2 = gate
        .execute_exclusive(req2, CancellationToken::new(), |_| {})
        .await
        .expect_err("mid-stream error object must fail");

    assert!(matches!(
        err2,
        LlmError::ContextOverflow {
            requested_tokens: Some(9000),
            limit_tokens: Some(8192),
            ..
        }
    ));
}

// 4. Тест: отмена ДО запроса и ВО ВРЕМЯ чтения потока + проверка освобождения permit.
struct SlowMockBackend;

impl LlmBackend for SlowMockBackend {
    fn stream(
        &self,
        _req: LlmRequest,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>>
    {
        Box::pin(async move {
            let s = stream::unfold(0u32, |step| async move {
                match step {
                    0 => Some((Ok(LlmEvent::ContentDelta("Первая часть. ".to_string())), 1)),
                    1 => {
                        tokio::time::sleep(Duration::from_secs(10)).await;
                        Some((Ok(LlmEvent::ContentDelta("Никогда не придёт".to_string())), 2))
                    }
                    _ => None,
                }
            });
            Ok(Box::pin(s) as LlmEventStream)
        })
    }
}

#[tokio::test]
async fn cancellation_before_request_and_during_stream_reading() {
    let gate = Arc::new(LlmPermitGate::new(Arc::new(SlowMockBackend)));

    // 4a. Отмена ДО начала запроса
    let pre_cancelled = CancellationToken::new();
    pre_cancelled.cancel();
    let req_pre = LlmRequest::new_simple_user("Отмена заранее", Some(false));
    let res_pre = gate.execute_exclusive(req_pre, pre_cancelled, |_| {}).await;
    assert_eq!(res_pre, Err(LlmError::Cancelled));
    assert_eq!(gate.available_permits(), 1);

    // 4b. Отмена ВО ВРЕМЯ чтения потока
    let cancel_mid = CancellationToken::new();
    let cancel_trigger = cancel_mid.clone();
    let mut chunks_seen = 0usize;

    let req_mid = LlmRequest::new_simple_user("Отмена в процессе чтения", Some(false));
    let res_mid = gate
        .execute_exclusive(req_mid, cancel_mid, |ev| {
            if let LlmEvent::ContentDelta(_) = ev {
                chunks_seen += 1;
                cancel_trigger.cancel();
            }
        })
        .await;

    assert_eq!(chunks_seen, 1);
    assert_eq!(res_mid, Err(LlmError::Cancelled));
    assert_eq!(gate.available_permits(), 1);
}

// 5. Тест: отсутствующий закрывающий reasoning delimiter (</think>) в SSE-потоке
//    никогда не протекает в ContentDelta и завершается LlmError::Protocol.
#[test]
fn missing_reasoning_delimiter_in_sse_stream_rejected() {
    let raw_sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"<think>Внутреннее рассуждение без закрывающего тега\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );

    let mut decoder = SseByteStreamDecoder::new(65536, 1048576);
    let res = decoder.push_bytes(raw_sse.as_bytes());
    assert!(
        matches!(res, Err(LlmError::Protocol(_))),
        "unterminated <think> at [DONE] must return Protocol error, got: {res:?}"
    );
}

// 6. Тест: неподдерживаемая возможность backend (UnsupportedCapability).
#[test]
fn unsupported_backend_capability_rejected_before_call() {
    let mut caps = LlmCapabilities::default();
    caps.tool_calls = CapabilityState::Unsupported;
    caps.chat_json_schema = CapabilityState::Unsupported;

    let mut req_with_tools = LlmRequest::new_simple_user("Вызови инструмент", Some(false));
    req_with_tools.options.tools = Some(vec![json!({"type": "function"})]);

    let err_tools = caps
        .ensure_request_supported(&req_with_tools)
        .expect_err("must reject unsupported tool_calls");
    assert_eq!(
        err_tools,
        LlmError::UnsupportedCapability("tool_calls".to_string())
    );

    let mut req_with_schema = LlmRequest::new_simple_user("Дай JSON", Some(false));
    req_with_schema.options.json_schema = Some(json!({"type": "object"}));

    let err_schema = caps
        .ensure_request_supported(&req_with_schema)
        .expect_err("must reject unsupported chat_json_schema");
    assert_eq!(
        err_schema,
        LlmError::UnsupportedCapability("chat_json_schema".to_string())
    );
}

// Дополнительно: проверка SseByteStreamDecoder на Bytes-потоке через wiremock
#[tokio::test]
async fn wiremock_full_sse_chat_completion_roundtrip() {
    let mock_server = MockServer::start().await;
    let body_bytes = Bytes::from_static(
        concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Думаю...\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Готово.\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n",
            "data: [DONE]\n\n"
        )
        .as_bytes(),
    );

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_bytes(body_bytes.to_vec()),
        )
        .mount(&mock_server)
        .await;

    let client = LlamaHttpClient::new(test_llm_config(mock_server.uri())).unwrap();
    let gate = LlmPermitGate::with_llama_client(client);

    let req = LlmRequest::new_simple_user("Проверка", Some(true));
    let mut content = String::new();
    let mut reasoning = String::new();

    let metrics = gate
        .execute_exclusive(req, CancellationToken::new(), |ev| match ev {
            LlmEvent::ContentDelta(c) => content.push_str(c),
            LlmEvent::ReasoningDelta(r) => reasoning.push_str(r),
            _ => {}
        })
        .await
        .expect("roundtrip must succeed");

    assert_eq!(reasoning, "Думаю...");
    assert_eq!(content, "Готово.");
    assert_eq!(metrics.prompt_tokens, Some(10));
    assert_eq!(metrics.completion_tokens, Some(5));
    assert!(metrics.time_to_first_sentence_ms.is_some());
}