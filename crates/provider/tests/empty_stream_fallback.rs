//! §24 P3: a graceful `message_stop` carrying zero content (the DeepSeek
//! overload shape) must fall back to a non-streaming request instead of
//! surfacing as a bare `assistant stream produced no content` error. The old
//! `if saw_stop` early-return let this exact shape straight through, which is
//! what a real session hit. A local TCP endpoint plays the server: streaming
//! requests get an empty-but-graceful SSE stream, and the fallback's
//! non-streaming request gets a real answer.

use std::time::Duration;

use provider::{AnthropicStreamClient, CredentialSource, ProviderProfile, ProviderProtocol};
use runtime::{AgentEvent, ApiClient, ApiRequest, ConversationMessage};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SSE_EMPTY: &str = "event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"t\",\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\
\n\
event: message_stop\n\
data: {\"type\":\"message_stop\"}\n\
\n";

const NON_STREAM_BODY: &str = "{\"id\":\"m2\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"recovered\"}],\"model\":\"t\",\"stop_reason\":\"end_turn\",\"stop_sequence\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":2}}";

/// Serve requests until the fallback's non-streaming one shows up: streaming
/// requests are answered with the graceful empty SSE stream (a transport
/// retry between the two shapes is tolerated), the non-streaming one gets a
/// complete message.
async fn serve_two_shapes() -> std::net::SocketAddr {
    use tokio::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.expect("connection");
            let body = read_request(&mut socket).await;
            // The non-streaming fallback may omit the `stream` key entirely
            // (serde skips default values), so absence of `stream:true` is
            // the fallback signature, not the presence of `stream:false`.
            if !body.contains("\"stream\":true") {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    NON_STREAM_BODY.len()
                );
                socket
                    .write_all(head.as_bytes())
                    .await
                    .expect("write json head");
                socket
                    .write_all(NON_STREAM_BODY.as_bytes())
                    .await
                    .expect("write json body");
                let _ = socket.shutdown().await;
                return;
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                SSE_EMPTY.len()
            );
            socket
                .write_all(head.as_bytes())
                .await
                .expect("write sse head");
            socket
                .write_all(SSE_EMPTY.as_bytes())
                .await
                .expect("write sse body");
            let _ = socket.shutdown().await;
        }
    });
    addr
}

/// Read a request until the `"stream":` judgement point is visible in the
/// body. Chunked bodies carry no Content-Length, so the exact framing does
/// not matter — the mock only needs to tell the two request shapes apart.
async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let read = tokio::time::timeout(Duration::from_secs(5), socket.read(&mut chunk))
            .await
            .expect("read should not stall")
            .expect("read request");
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        // End of headers plus a settled body chunk: stream requests name it,
        // non-streaming ones may omit the key — read until headers close and
        // at least one body byte arrived, then judge.
        let text = String::from_utf8_lossy(&buffer);
        // Headers close with a blank line; a settled body chunk is one that
        // ends in `}`. Stream requests name `"stream":true`; non-streaming
        // ones may omit the key entirely.
        let headers_done = text.contains("\r\n\r\n");
        if headers_done && (text.contains("\"stream\":true") || text.ends_with('}')) {
            break;
        }
    }
    String::from_utf8_lossy(&buffer).to_string()
}

#[tokio::test(flavor = "current_thread")]
async fn graceful_empty_stream_falls_back_to_non_streaming() {
    let addr = serve_two_shapes().await;
    let profile = ProviderProfile {
        protocol: ProviderProtocol::Anthropic,
        base_url: format!("http://{addr}"),
        api_key: "test-key".to_string(),
        auth_token: None,
        model: "t".to_string(),
        max_tokens: 8192,
        reasoning_effort: None,
        context_window: None,
        sampling: api::SamplingParams::default(),
        credential_source: CredentialSource::Missing,
    };
    let mut client = AnthropicStreamClient::from_profile(&profile, false);
    let mut stream = client
        .stream(ApiRequest {
            system_prompt: vec!["t".to_string()],
            messages: vec![ConversationMessage::user_text("hi")],
            tools: Vec::new(),
        })
        .expect("stream should start");

    let mut saw_text = false;
    let mut saw_stop = false;
    while let Some(event) = tokio::time::timeout(Duration::from_secs(10), stream.recv())
        .await
        .expect("event should arrive in time")
    {
        match event {
            AgentEvent::TextDelta(text) => {
                assert_eq!(text, "recovered", "fallback text must flow");
                saw_text = true;
            }
            AgentEvent::MessageStop => saw_stop = true,
            AgentEvent::Error { message, .. } => {
                panic!("no error expected: the fallback must cover the empty stream: {message}")
            }
            _ => {}
        }
    }
    assert!(saw_text, "the fallback text must reach the caller");
    assert!(saw_stop, "the fallback turn must close with a MessageStop");
}
