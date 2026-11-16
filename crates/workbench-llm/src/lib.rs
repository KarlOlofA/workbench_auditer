//! The one thing the checks need from a model: answer a prompt with JSON that matches a schema.
//!
//! `Model` is the seed of the agent adapter (PRO-228/229): checks depend on the trait, and
//! `Anthropic` is the first implementation. Tests use their own fake implementations.
#![forbid(unsafe_code)]

use std::time::Duration;

use serde_json::{Value, json};

pub struct JsonRequest {
    pub system: String,
    pub prompt: String,
    /// JSON Schema the answer must match. Every object needs `additionalProperties: false`.
    pub schema: Value,
    pub max_tokens: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LlmError {
    /// The model could not be reached (network, rate limit, server error). Retrying later may work.
    Unavailable(String),
    /// The request was refused or rejected (bad key, invalid request, safety refusal).
    Rejected(String),
    /// The model answered, but not with usable JSON.
    BadOutput(String),
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LlmError::Unavailable(m) => write!(f, "model unavailable: {m}"),
            LlmError::Rejected(m) => write!(f, "request rejected: {m}"),
            LlmError::BadOutput(m) => write!(f, "unusable model output: {m}"),
        }
    }
}

pub trait Model {
    /// Model id, recorded with every verdict and part of the verdict cache key.
    fn id(&self) -> &str;
    fn complete_json(&self, request: &JsonRequest) -> Result<Value, LlmError>;
}

const API_VERSION: &str = "2026-10-21";
const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
const MAX_ATTEMPTS: u32 = 3;
/// Server-side fallback on safety refusals, for the models that support it.
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
const FALLBACK_MODELS: [&str; 5] = ["claude-sonnet-5-5", "claude-opus-5-5", "claude-opus-5", "claude-fable-5-2", "claude-fable-5-1"];

/// Anthropic Messages API with structured JSON output. Reads `ANTHROPIC_API_KEY` and,
/// optionally, `ANTHROPIC_BASE_URL`.
pub struct Anthropic {
    model: String,
    effort: String,
    key: String,
    base_url: String,
    http: reqwest::blocking::Client,
}

impl Anthropic {
    pub fn from_env(model: &str, effort: &str) -> Result<Self, String> {
        let key = std::env::var("ANTHROPIC_API_KEY").ok().filter(|k| !k.trim().is_empty());
        let key = key.ok_or("ANTHROPIC_API_KEY is not set (use --no-llm to run only the checks that need no model)")?;
        let base_url = std::env::var("ANTHROPIC_BASE_URL").unwrap_or_else(|_| DEFAULT_BASE_URL.into());
        let http = reqwest::blocking::Client::builder().timeout(Duration::from_secs(600)).build().map_err(|e| e.to_string())?;
        Ok(Anthropic { model: model.into(), effort: effort.into(), key, base_url, http })
    }

    fn body(&self, request: &JsonRequest) -> Value {
        let mut body = json!({
            "model": self.model,
            "max_tokens": request.max_tokens,
            "system": request.system,
            "messages": [{ "role": "user", "content": request.prompt }],
            "output_config": {
                "effort": self.effort,
                "format": { "type": "json_schema", "schema": request.schema },
            },
        });
        if self.uses_fallback() {
            body["fallbacks"] = json!("default");
        }
        body
    }

    fn uses_fallback(&self) -> bool {
        FALLBACK_MODELS.contains(&self.model.as_str())
    }

    fn send_once(&self, body: &Value) -> Result<Value, LlmError> {
        let mut req = self
            .http
            .post(format!("{}/v1/messages", self.base_url.trim_end_matches('/')))
            .header("x-api-key", &self.key)
            .header("anthropic-version", API_VERSION)
            .json(body);
        if self.uses_fallback() {
            req = req.header("anthropic-beta", FALLBACK_BETA);
        }
        let resp = req.send().map_err(|e| LlmError::Unavailable(e.to_string()))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| LlmError::Unavailable(e.to_string()))?;
        if status.as_u16() == 429 || status.is_server_error() {
            return Err(LlmError::Unavailable(format!("HTTP {status}: {text}")));
        }
        if !status.is_success() {
            return Err(LlmError::Rejected(format!("HTTP {status}: {text}")));
        }
        serde_json::from_str(&text).map_err(|e| LlmError::BadOutput(format!("response is not JSON: {e}")))
    }
}

impl Model for Anthropic {
    fn id(&self) -> &str {
        &self.model
    }

    fn complete_json(&self, request: &JsonRequest) -> Result<Value, LlmError> {
        let body = self.body(request);
        let mut attempt = 1;
        let response = loop {
            match self.send_once(&body) {
                Err(LlmError::Unavailable(_)) if attempt < MAX_ATTEMPTS => {
                    std::thread::sleep(Duration::from_secs(2u64.pow(attempt)));
                    attempt += 1;
                }
                other => break other?,
            }
        };
        answer_json(&response)
    }
}

/// Pulls the JSON answer out of a Messages API response.
fn answer_json(response: &Value) -> Result<Value, LlmError> {
    match response["stop_reason"].as_str() {
        Some("refusal") => return Err(LlmError::Rejected(format!("model refused: {}", response["stop_details"]))),
        Some("max_tokens") => return Err(LlmError::BadOutput("answer was cut off at max_tokens".into())),
        _ => {}
    }
    let text: String =
        response["content"].as_array().into_iter().flatten().filter(|block| block["type"] == "text").filter_map(|block| block["text"].as_str()).collect();
    serde_json::from_str(&text).map_err(|e| LlmError::BadOutput(format!("answer is not JSON: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answer_json_skips_thinking_blocks() {
        let response = json!({
            "stop_reason": "end_turn",
            "content": [{ "type": "thinking", "thinking": "" }, { "type": "text", "text": "{\"verdict\":\"satisfied\"}" }],
        });
        assert_eq!(answer_json(&response).unwrap(), json!({ "verdict": "satisfied" }));
    }

    #[test]
    fn answer_json_reports_refusal_and_truncation() {
        let refusal = json!({ "stop_reason": "refusal", "stop_details": { "category": "cyber" }, "content": [] });
        assert!(matches!(answer_json(&refusal), Err(LlmError::Rejected(_))));
        let cut = json!({ "stop_reason": "max_tokens", "content": [{ "type": "text", "text": "{" }] });
        assert!(matches!(answer_json(&cut), Err(LlmError::BadOutput(_))));
    }

    #[test]
    fn body_has_structured_output_and_no_sampling_params() {
        let model = Anthropic {
            model: "claude-sonnet-5-5".into(),
            effort: "medium".into(),
            key: "k".into(),
            base_url: DEFAULT_BASE_URL.into(),
            http: reqwest::blocking::Client::new(),
        };
        let body = model.body(&JsonRequest { system: "s".into(), prompt: "p".into(), schema: json!({ "type": "object" }), max_tokens: 100 });
        assert_eq!(body["output_config"]["format"]["type"], "json_schema");
        assert_eq!(body["fallbacks"], "default");
        assert!(body.get("temperature").is_none());
    }
}
