//! M3 — embedding client.
//!
//! Thin wrapper over the local embedding llama-server's OpenAI-compatible
//! `/v1/embeddings` endpoint.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Deserialize;

#[derive(Deserialize)]
struct EmbeddingsResponse {
    data: Vec<EmbeddingItem>,
}

#[derive(Deserialize)]
struct EmbeddingItem {
    index: usize,
    embedding: Vec<f32>,
}

/// Why an embedding request did not return vectors. The two cases call for
/// opposite reactions while indexing: a refused input can be shortened or left
/// out, but a server that is not answering must never be mistaken for one.
#[derive(Debug, Clone, PartialEq)]
pub enum EmbedError {
    /// The server answered and refused these inputs (too many tokens, say).
    Rejected(String),
    /// No usable answer: the server is down, still loading, timed out, or
    /// replied with something that is not an embedding response.
    Unavailable(String),
    /// The caller asked to stop while the request was in flight.
    Cancelled,
}

impl std::fmt::Display for EmbedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EmbedError::Rejected(reason) | EmbedError::Unavailable(reason) => f.write_str(reason),
            EmbedError::Cancelled => f.write_str("embedding cancelled"),
        }
    }
}

/// How often a cancel is noticed while an embedding request is in flight.
const CANCEL_POLL: Duration = Duration::from_millis(40);

fn cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

/// Wait for `fut`, or give up as soon as `cancel` is set. Dropping the
/// request is what lets Stop interrupt a long embedding instead of waiting
/// for the server to finish it.
async fn wait_or_cancel<T>(
    fut: impl std::future::Future<Output = T>,
    cancel: Option<&AtomicBool>,
) -> Result<T, EmbedError> {
    tokio::pin!(fut);
    loop {
        if cancelled(cancel) {
            return Err(EmbedError::Cancelled);
        }
        tokio::select! {
            biased;
            out = &mut fut => return Ok(out),
            _ = tokio::time::sleep(CANCEL_POLL) => {}
        }
    }
}

/// Embed `inputs` (in order) using the embedding server on `port`, saying
/// which kind of failure it was.
pub async fn try_embed(port: u16, inputs: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
    try_embed_until(port, inputs, None).await
}

/// Like `try_embed`, but returns `Cancelled` as soon as `cancel` is set and
/// drops the HTTP request so the server is not waited out.
pub async fn try_embed_until(
    port: u16,
    inputs: &[String],
    cancel: Option<&AtomicBool>,
) -> Result<Vec<Vec<f32>>, EmbedError> {
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    if cancelled(cancel) {
        return Err(EmbedError::Cancelled);
    }
    let client = reqwest::Client::new();
    let resp = wait_or_cancel(
        client
            .post(format!("http://127.0.0.1:{port}/v1/embeddings"))
            .json(&serde_json::json!({ "input": inputs }))
            .timeout(Duration::from_secs(300))
            .send(),
        cancel,
    )
    .await?
    .map_err(|e| EmbedError::Unavailable(format!("embedding request failed: {e}")))?;
    let status = resp.status();
    if !status.is_success() {
        let body = wait_or_cancel(resp.text(), cancel)
            .await?
            .unwrap_or_default();
        let reason = format!("embedding server returned {status}: {body}");
        // 503 is llama-server still loading its model: not a verdict on the input.
        return Err(if status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            EmbedError::Unavailable(reason)
        } else {
            EmbedError::Rejected(reason)
        });
    }
    let mut parsed: EmbeddingsResponse = wait_or_cancel(resp.json(), cancel)
        .await?
        .map_err(|e| EmbedError::Unavailable(format!("bad embedding response: {e}")))?;
    if parsed.data.len() != inputs.len() {
        return Err(EmbedError::Unavailable(format!(
            "embedding count mismatch: sent {}, got {}",
            inputs.len(),
            parsed.data.len()
        )));
    }
    parsed.data.sort_by_key(|d| d.index);
    Ok(parsed.data.into_iter().map(|d| d.embedding).collect())
}

/// Embed `inputs` (in order) using the embedding server on `port`.
pub async fn embed(port: u16, inputs: &[String]) -> Result<Vec<Vec<f32>>, String> {
    try_embed(port, inputs).await.map_err(|e| e.to_string())
}

#[derive(Deserialize)]
struct TokenizeResponse {
    tokens: Vec<serde_json::Value>,
}

/// How many tokens `input` takes on the server on `port`, special tokens
/// included. `None` when the server does not say.
pub async fn count_tokens(client: &reqwest::Client, port: u16, input: &str) -> Option<usize> {
    let resp = client
        .post(format!("http://127.0.0.1:{port}/tokenize"))
        .json(&serde_json::json!({ "content": input, "add_special": true }))
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let parsed: TokenizeResponse = resp.json().await.ok()?;
    (!parsed.tokens.is_empty()).then_some(parsed.tokens.len())
}

/// Embed a single string.
pub async fn embed_one(port: u16, input: &str) -> Result<Vec<f32>, String> {
    let mut v = embed(port, &[input.to_string()]).await?;
    v.pop().ok_or_else(|| "empty embedding response".to_string())
}

/// Shorten `input` by halves, keeping a leading prefix such as
/// `search_query: ` on every piece. Used when a question is too long to embed.
pub fn shortened_inputs(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut n = input.chars().count();
    while n > 240 {
        n /= 2;
        out.push(truncate_chars(input, n).to_string());
    }
    out
}

/// Split `input` into pieces of about `piece` characters, on a space when
/// there is one. The query prefix stays on the first piece only.
pub fn split_input(input: &str, piece: usize) -> Vec<String> {
    let piece = piece.max(80);
    if input.chars().count() <= piece {
        return vec![input.to_string()];
    }
    let mut out = Vec::new();
    let mut rest = input;
    while !rest.is_empty() {
        if rest.chars().count() <= piece {
            out.push(rest.to_string());
            break;
        }
        let mut cut = truncate_chars(rest, piece).len();
        if let Some(at) = rest[..cut].rfind(|c: char| c.is_whitespace()) {
            if at >= cut / 2 {
                cut = at;
            }
        }
        if cut == 0 {
            cut = rest.chars().next().map(|c| c.len_utf8()).unwrap_or(rest.len());
        }
        out.push(rest[..cut].trim_end().to_string());
        rest = rest[cut..].trim_start();
    }
    out.retain(|part| !part.is_empty());
    out
}

fn truncate_chars(text: &str, max: usize) -> &str {
    match text.char_indices().nth(max) {
        Some((at, _)) => &text[..at],
        None => text,
    }
}

fn average_vectors(vectors: &[Vec<f32>]) -> Option<Vec<f32>> {
    let dim = vectors.first()?.len();
    if dim == 0 || vectors.iter().any(|v| v.len() != dim) {
        return None;
    }
    let mut avg = vec![0.0; dim];
    for vector in vectors {
        for (slot, value) in avg.iter_mut().zip(vector) {
            *slot += *value;
        }
    }
    let n = vectors.len() as f32;
    for slot in &mut avg {
        *slot /= n;
    }
    Some(avg)
}

/// Embed a search question. If the server refuses it as too long, the text
/// is shortened and then split rather than failing the question.
pub async fn embed_for_search(port: u16, input: &str) -> Result<Vec<f32>, String> {
    match try_embed(port, &[input.to_string()]).await {
        Ok(mut vectors) => vectors.pop().ok_or_else(|| "empty embedding response".to_string()),
        Err(EmbedError::Rejected(reason)) => {
            for shorter in shortened_inputs(input) {
                match try_embed(port, &[shorter]).await {
                    Ok(mut vectors) => {
                        if let Some(vector) = vectors.pop() {
                            return Ok(vector);
                        }
                    }
                    Err(EmbedError::Unavailable(err)) => return Err(err),
                    Err(EmbedError::Cancelled) => return Err("embedding cancelled".into()),
                    Err(EmbedError::Rejected(_)) => {}
                }
            }
            let mut kept = Vec::new();
            for piece in split_input(input, 400) {
                match try_embed(port, &[piece]).await {
                    Ok(mut vectors) => {
                        if let Some(vector) = vectors.pop() {
                            kept.push(vector);
                        }
                    }
                    Err(EmbedError::Unavailable(err)) => return Err(err),
                    Err(EmbedError::Cancelled) => return Err("embedding cancelled".into()),
                    Err(EmbedError::Rejected(_)) => {}
                }
            }
            average_vectors(&kept).ok_or(reason)
        }
        Err(err) => Err(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::Arc;

    fn serve(handler: Arc<dyn Fn(&str) -> (u16, String) + Send + Sync>) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let handler = handler.clone();
                std::thread::spawn(move || {
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    let (head_end, length) = loop {
                        let Ok(n) = stream.read(&mut buf) else { return };
                        if n == 0 {
                            return;
                        }
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&raw[..at]).to_lowercase();
                            let length = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            break (at + 4, length);
                        }
                    };
                    while raw.len() < head_end + length {
                        let Ok(n) = stream.read(&mut buf) else { return };
                        if n == 0 {
                            return;
                        }
                        raw.extend_from_slice(&buf[..n]);
                    }
                    let body = String::from_utf8_lossy(&raw[head_end..head_end + length]).into_owned();
                    let (status, answer) = handler(&body);
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                        answer.len()
                    );
                });
            }
        });
        port
    }

    fn vectors_for(body: &str) -> String {
        let request: serde_json::Value = serde_json::from_str(body).unwrap();
        let count = request["input"].as_array().map(Vec::len).unwrap_or(0);
        let data: Vec<_> = (0..count)
            .map(|i| serde_json::json!({ "index": i, "embedding": [0.1, 0.2, 0.3, 0.4] }))
            .collect();
        serde_json::json!({ "data": data }).to_string()
    }

    #[test]
    fn long_search_text_is_shortened_and_split() {
        let digits = format!("search_query: {}", "1234567890".repeat(200));
        let shorter = shortened_inputs(&digits);
        assert!(shorter.len() >= 2);
        assert!(shorter[0].chars().count() < digits.chars().count());
        assert!(shorter.iter().all(|part| part.starts_with("search_query:")));
        let pieces = split_input(&digits, 400);
        assert!(pieces.len() > 1);
        assert!(pieces.iter().all(|part| part.chars().count() <= 400));
        assert_eq!(split_input("short", 400), vec!["short".to_string()]);
    }

    #[tokio::test]
    async fn a_refused_long_question_is_embedded_from_shorter_text() {
        let port = serve(Arc::new(|body| {
            let request: serde_json::Value = serde_json::from_str(body).unwrap();
            let input = request["input"][0].as_str().unwrap_or("");
            if input.chars().count() > 500 {
                (500, r#"{"error":{"message":"input is too large to process"}}"#.into())
            } else {
                (200, vectors_for(body))
            }
        }));
        let question = format!("search_query: {}", "9".repeat(1800));
        let vector = embed_for_search(port, &question).await.expect("shortened search");
        assert_eq!(vector.len(), 4);
    }

    #[tokio::test]
    async fn cancel_drops_an_embedding_request_in_flight() {
        let port = serve(Arc::new(|body| {
            std::thread::sleep(Duration::from_secs(3));
            (200, vectors_for(body))
        }));
        let cancel = AtomicBool::new(false);
        let started = std::time::Instant::now();
        let stop = async {
            tokio::time::sleep(Duration::from_millis(120)).await;
            cancel.store(true, Ordering::Relaxed);
        };
        let inputs = ["slow".into()];
        let embed = try_embed_until(port, &inputs, Some(&cancel));
        let (result, _) = tokio::join!(embed, stop);
        assert_eq!(result, Err(EmbedError::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(2), "cancel waited for the whole request");
    }
}
