//! Providers speaking the OpenAI chat completions protocol, which covers hosted
//! services as well as local servers such as Ollama, LM Studio and vLLM.

use std::time::Duration;

use serde_json::{Value, json};

use crate::assistant::{Message, Provider, Role};

pub struct OpenAiCompatible {
    base_url: String,
    model: String,
    api_key: Option<String>,
}

impl OpenAiCompatible {
    pub fn new(
        base_url: impl Into<String>,
        model: impl Into<String>,
        api_key: Option<String>,
    ) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            model: model.into(),
            api_key: api_key.filter(|k| !k.is_empty()),
        }
    }

    /// Reads `UE_AI_BASE_URL`, `UE_AI_MODEL` and the optional `UE_AI_API_KEY`.
    /// Nothing is sent anywhere unless the first two are set.
    pub fn from_env() -> Result<Self, String> {
        let get = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        match (get("UE_AI_BASE_URL"), get("UE_AI_MODEL")) {
            (Some(url), Some(model)) => Ok(Self::new(url, model, get("UE_AI_API_KEY"))),
            _ => Err("no AI provider configured: set UE_AI_BASE_URL (e.g. \
                      http://localhost:11434/v1) and UE_AI_MODEL, plus UE_AI_API_KEY if needed"
                .into()),
        }
    }
}

impl Provider for OpenAiCompatible {
    fn complete(&self, system: &str, messages: &[Message]) -> Result<String, String> {
        let local = ["http://localhost", "http://127.0.0.1", "http://[::1]"]
            .iter()
            .any(|p| self.base_url.starts_with(p));
        if self.api_key.is_some() && self.base_url.starts_with("http://") && !local {
            return Err("refusing to send an API key over unencrypted http".into());
        }
        let mut chat = vec![json!({ "role": "system", "content": system })];
        chat.extend(messages.iter().map(|m| {
            let role = match m.role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            json!({ "role": role, "content": m.text })
        }));
        let body = json!({ "model": self.model, "messages": chat }).to_string();

        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(180)))
            .http_status_as_error(false)
            .build()
            .into();
        let mut request = agent
            .post(format!("{}/chat/completions", self.base_url))
            .header("Content-Type", "application/json");
        if let Some(key) = &self.api_key {
            request = request.header("Authorization", format!("Bearer {key}"));
        }
        let mut response = request
            .send(body)
            .map_err(|e| format!("cannot reach the AI provider: {e}"))?;
        let status = response.status();
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|e| e.to_string())?;
        if !status.is_success() {
            let detail: String = text.chars().take(300).collect();
            return Err(format!("AI provider answered {status}: {detail}"));
        }
        let value: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        value["choices"][0]["message"]["content"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "the AI provider sent no message".into())
    }

    fn name(&self) -> String {
        self.model.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    /// Answers one request with `body` and returns what was received.
    fn server(status: &str, body: &str) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut received = Vec::new();
            let mut chunk = [0; 4096];
            loop {
                let n = stream.read(&mut chunk).unwrap();
                received.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&received);
                if let Some((head, sent)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|l| {
                            l.to_lowercase()
                                .strip_prefix("content-length: ")?
                                .parse()
                                .ok()
                        })
                        .unwrap_or(0usize);
                    if sent.len() >= length {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            stream.write_all(response.as_bytes()).unwrap();
            String::from_utf8_lossy(&received).into_owned()
        });
        (url, handle)
    }

    #[test]
    fn speaks_the_chat_completions_protocol() {
        let (url, handle) = server("200 OK", r#"{"choices":[{"message":{"content":"box a"}}]}"#);
        let provider = OpenAiCompatible::new(url, "test-model", Some("secret".into()));
        let messages = [Message {
            role: Role::User,
            text: "hi".into(),
        }];
        assert_eq!(provider.complete("sys", &messages).unwrap(), "box a");
        let received = handle.join().unwrap();
        assert!(
            received.starts_with("POST /v1/chat/completions"),
            "{received}"
        );
        assert!(
            received
                .to_lowercase()
                .contains("authorization: bearer secret")
        );
        assert!(received.contains("\"model\":\"test-model\""));

        let (url, handle) = server("401 Unauthorized", "bad key");
        let error = OpenAiCompatible::new(url, "m", None)
            .complete("s", &messages)
            .unwrap_err();
        handle.join().unwrap();
        assert!(
            error.contains("401") && error.contains("bad key"),
            "{error}"
        );
    }

    #[test]
    fn keys_are_never_sent_in_clear_to_remote_hosts() {
        let provider = OpenAiCompatible::new("http://example.com/v1", "m", Some("k".into()));
        assert!(
            provider
                .complete("s", &[])
                .unwrap_err()
                .contains("refusing")
        );
    }
}
