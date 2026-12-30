//! M3 — embedding client.
//!
//! Thin wrapper over the local embedding llama-server's OpenAI-compatible
//! `/v1/embeddings` endpoint.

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
}

impl std::fmt::Display for EmbedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EmbedError::Rejected(reason) | EmbedError::Unavailable(reason) => f.write_str(reason),
        }
    }
}

/// Embed `inputs` (in order) using the embedding server on `port`, saying
/// which kind of failure it was.
pub async fn try_embed(port: u16, inputs: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("http://127.0.0.1:{port}/v1/embeddings"))
        .json(&serde_json::json!({ "input": inputs }))
        .timeout(std::time::Duration::from_secs(300))
        .send()
        .await
        .map_err(|e| EmbedError::Unavailable(format!("embedding request failed: {e}")))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let reason = format!("embedding server returned {status}: {body}");
        // 503 is llama-server still loading its model: not a verdict on the input.
        return Err(if status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            EmbedError::Unavailable(reason)
        } else {
            EmbedError::Rejected(reason)
        });
    }
    let mut parsed: EmbeddingsResponse = resp
        .json()
        .await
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
        .timeout(std::time::Duration::from_secs(30))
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
