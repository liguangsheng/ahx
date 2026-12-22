use super::CompactionError;
use crate::{
    AgentEvent, AssistantMessage, CancellationToken, CompactionReason, CompletionRequest, Message,
    Model, RetryConfig, StopReason, ThinkingLevel, Usage, UserMessage,
    retry::{self, CallFailure, RetrySchedule},
};

pub(crate) struct SummaryOptions {
    pub turn_prefix: bool,
    pub thinking_level: ThinkingLevel,
    pub reason: CompactionReason,
    pub session_id: crate::SessionId,
}

pub(crate) async fn summarize(
    model: &dyn Model,
    prompt: &str,
    options: SummaryOptions,
    retry: &RetryConfig,
    cancellation: &CancellationToken,
    emit: &mut (impl FnMut(AgentEvent) + Send),
) -> Result<(String, Usage), CompactionError> {
    let messages = [Message::User(UserMessage {
        content: prompt.to_owned(),
    })];
    let max_output_tokens = summary_output_limit(model, prompt);
    let mut retries = RetrySchedule::new(retry);
    loop {
        if cancellation.is_cancelled() {
            if retries.attempt() > 0 {
                emit(AgentEvent::SummarizationRetryFinished);
            }
            return Err(CompactionError::Cancelled);
        }
        let request = CompletionRequest {
            system_prompt: super::SUMMARIZATION_SYSTEM_PROMPT,
            messages: &messages,
            tools: &[],
            temperature: None,
            thinking_level: options.thinking_level,
            max_output_tokens: Some(max_output_tokens),
            session_id: Some(options.session_id.to_string()),
        };
        let mut on_text = |_: &str| {};
        let response = tokio::select! {
            biased;
            _ = cancellation.cancelled() => {
                if retries.attempt() > 0 { emit(AgentEvent::SummarizationRetryFinished); }
                return Err(CompactionError::Cancelled);
            }
            response = model.complete(request, &mut on_text) => response,
        };
        let failure = match &response {
            Ok(reply) => CallFailure::from_reply(reply),
            Err(error) => Some(CallFailure::from_error(error)),
        };
        if let Some(failure) = &failure
            && let Some(delay_ms) = retries.next_delay_ms(failure)
        {
            emit(AgentEvent::SummarizationRetryScheduled {
                attempt: retries.attempt(),
                max_attempts: retries.max_attempts(),
                delay_ms,
                error_message: failure.message().to_owned(),
            });
            if !retry::wait(delay_ms, cancellation).await {
                emit(AgentEvent::SummarizationRetryFinished);
                return Err(CompactionError::Cancelled);
            }
            emit(AgentEvent::SummarizationRetryStarted {
                reason: options.reason,
            });
            continue;
        }
        if retries.attempt() > 0 {
            emit(AgentEvent::SummarizationRetryFinished);
        }
        let response = response.map_err(|error| CompactionError::Failed(error.to_string()))?;
        return validate_response(response, options.turn_prefix);
    }
}

fn summary_output_limit(model: &dyn Model, prompt: &str) -> u64 {
    let tokens = |text: &str| -> i128 { (text.encode_utf16().count() as i128 * 2 + 6) / 7 };
    let input = tokens(super::SUMMARIZATION_SYSTEM_PROMPT) + tokens(prompt);
    let ceiling = i128::from(model.max_output_tokens());
    if model.context_window() == 0 {
        return ceiling.max(1) as u64;
    }
    let margin = 4_096i128.max((input * 15 + 99) / 100);
    let mut room = i128::from(model.context_window()) - input - margin;
    if room < 32_768 {
        room = 32_768.min(i128::from(model.context_window()) - input - 4_096);
    }
    ceiling.min(room.max(1)) as u64
}

fn validate_response(
    response: AssistantMessage,
    turn_prefix: bool,
) -> Result<(String, Usage), CompactionError> {
    let label = if turn_prefix {
        "Turn prefix summarization"
    } else {
        "Summarization"
    };
    match response.stop_reason {
        StopReason::Error => {
            return Err(CompactionError::Failed(format!(
                "{label} failed: {}",
                response.error_message.as_deref().unwrap_or("Unknown error")
            )));
        }
        StopReason::Length => {
            return Err(CompactionError::Failed(format!(
                "{label} failed: generation hit the token cap and the summary is incomplete"
            )));
        }
        StopReason::Aborted => return Err(CompactionError::Cancelled),
        _ => {}
    }
    if response.tool_calls().next().is_some() {
        return Err(CompactionError::Failed(format!(
            "{label} attempted to call a tool"
        )));
    }
    let text = response
        .content
        .iter()
        .filter_map(|block| match block {
            crate::ContentBlock::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok((text, response.usage))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Limits {
        window: u64,
        max_tokens: u64,
    }

    #[crate::async_trait]
    impl Model for Limits {
        fn name(&self) -> &str {
            "limits"
        }
        fn context_window(&self) -> u64 {
            self.window
        }
        fn max_output_tokens(&self) -> u64 {
            self.max_tokens
        }
        async fn complete(
            &self,
            _: CompletionRequest<'_>,
            _: &mut crate::TextSink<'_>,
        ) -> Result<AssistantMessage, crate::ModelError> {
            panic!("output limit calculation never calls a model")
        }
    }

    #[test]
    fn summary_output_limits_match_pi_node_fixture() {
        let cases: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/pi_summary_output_limits.json"
        ))
        .unwrap();
        for case in cases.as_array().unwrap() {
            let model = Limits {
                window: case["window"].as_u64().unwrap(),
                max_tokens: case["maxTokens"].as_u64().unwrap(),
            };
            let prompt = "x".repeat(case["chars"].as_u64().unwrap() as usize);
            assert_eq!(
                summary_output_limit(&model, &prompt),
                case["expected"].as_u64().unwrap(),
                "{case}"
            );
        }
    }
}
