mod reply;

use ahx_core::{
    ChatMessage, CompletionRequest, CompletionResponse, Model, ModelError, Role, TextSink,
    async_trait,
};
use eventsource_stream::Eventsource;
use futures::TryStreamExt;
use reply::Reply;
use reqwest::{Client, Url, header, redirect};
use serde_json::{Value, json};
use std::time::Duration;

pub struct OpenAiConfig {
    pub base_url: String,
    pub api_key: Option<String>,
    pub model: String,
    pub display_name: Option<String>,
    pub timeout: Duration,
    pub stream: bool,
}

pub struct OpenAiCompatible {
    client: Client,
    endpoint: Url,
    config: OpenAiConfig,
}

impl OpenAiCompatible {
    pub fn new(config: OpenAiConfig) -> Result<Self, ModelError> {
        let mut endpoint = Url::parse(&config.base_url)
            .map_err(|e| ModelError::Request(format!("invalid API base URL: {e}")))?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
        {
            return Err(ModelError::Request(
                "expected an HTTP(S) base URL without credentials, query or fragment".into(),
            ));
        }
        endpoint.set_path(&format!(
            "{}/chat/completions",
            endpoint.path().trim_end_matches('/')
        ));
        let client = Client::builder()
            .timeout(config.timeout)
            .redirect(redirect::Policy::none())
            .build()
            .map_err(transport)?;
        Ok(Self {
            client,
            endpoint,
            config,
        })
    }

    fn body(&self, request: CompletionRequest<'_>) -> Value {
        let mut body = json!({
            "model": self.config.model,
            "stream": self.config.stream,
            "messages": request.messages.iter().map(wire_message).collect::<Vec<_>>(),
        });
        if self.config.stream {
            body["stream_options"] = json!({"include_usage":true});
        }
        if let Some(t) = request.temperature {
            body["temperature"] = json!(t);
        }
        if !request.tools.is_empty() {
            body["tools"] = request
                .tools
                .iter()
                .map(|definition| json!({"type":"function", "function":definition}))
                .collect();
        }
        body
    }
}

fn wire_message(message: &ChatMessage) -> Value {
    let mut wire = json!({"role":message.role, "content":message.content});
    if message.role == Role::Tool {
        wire["tool_call_id"] = json!(message.tool_call_id);
    }
    if !message.tool_calls.is_empty() {
        if message.content.is_empty() {
            wire["content"] = Value::Null;
        }
        wire["tool_calls"] = message
            .tool_calls
            .iter()
            .map(|call| {
                json!({
                    "type":"function", "id":call.id,
                    "function":{"name":call.name, "arguments":call.arguments.to_string()}
                })
            })
            .collect();
    }
    wire
}

#[async_trait]
impl Model for OpenAiCompatible {
    fn name(&self) -> &str {
        self.config
            .display_name
            .as_deref()
            .unwrap_or(&self.config.model)
    }

    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        on_text: &mut TextSink<'_>,
    ) -> Result<CompletionResponse, ModelError> {
        let mut post = self
            .client
            .post(self.endpoint.clone())
            .json(&self.body(request));
        if let Some(key) = &self.config.api_key {
            post = post.bearer_auth(key);
        }
        let response = post.send().await.map_err(transport)?;
        let status = response.status();
        if !status.is_success() {
            let error = response.json::<Value>().await.unwrap_or_default();
            let detail = error["error"]["message"].as_str().unwrap_or_default();
            return Err(ModelError::Api(format!(
                "HTTP {status}: {}",
                detail.chars().take(512).collect::<String>()
            )));
        }

        let is_sse = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        let mut reply = Reply::default();
        if is_sse {
            let mut stream = response.bytes_stream().eventsource();
            while let Some(event) = stream
                .try_next()
                .await
                .map_err(|e| ModelError::Request(e.to_string()))?
            {
                if event.data.trim() == "[DONE]" {
                    return reply.finish();
                }
                reply.push(&event.data, on_text)?;
            }
            if !reply.has_finished() {
                return Err(ModelError::Response(
                    "stream interrupted before completion".into(),
                ));
            }
        } else {
            reply.push(&response.text().await.map_err(transport)?, on_text)?;
        }
        reply.finish()
    }
}

fn transport(error: reqwest::Error) -> ModelError {
    ModelError::Request(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_name_does_not_change_wire_model_id() {
        let model = OpenAiCompatible::new(OpenAiConfig {
            base_url: "http://localhost:8000/v1".into(),
            api_key: None,
            model: "vendor/model-id".into(),
            display_name: Some("Friendly Model Name".into()),
            timeout: Duration::from_secs(10),
            stream: true,
        })
        .unwrap();
        assert_eq!(Model::name(&model), "Friendly Model Name");
        let body = model.body(CompletionRequest {
            messages: &[],
            tools: &[],
            temperature: None,
        });
        assert_eq!(body["model"], "vendor/model-id");
    }
}
