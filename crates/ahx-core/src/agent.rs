use crate::{
    AgentConfig, AgentEvent, AssistantMessage, CompletionRequest, Message, Model, ModelError,
    SessionId, StopReason, ToolCall, ToolContext, ToolError, ToolRegistry, ToolResultMessage,
    TurnResult, Usage, UserMessage,
};
use std::collections::HashSet;
use std::time::Instant;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AgentError {
    #[error("input is empty")]
    EmptyInput,
    #[error(transparent)]
    Model(#[from] ModelError),
    #[error("maximum tool rounds exceeded: {0}")]
    MaxToolRounds(usize),
}

pub struct Agent {
    model: Box<dyn Model>,
    tools: ToolRegistry,
    config: AgentConfig,
    session_id: SessionId,
    system_prompt: String,
    history: Vec<Message>,
}

impl Agent {
    pub fn new(model: impl Model + 'static, tools: ToolRegistry, config: AgentConfig) -> Self {
        let system_prompt = std::iter::once(config.system_prompt.as_str())
            .chain(tools.system_prompts().iter().map(String::as_str))
            .chain(config.append_system_prompt.as_deref())
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        Self {
            model: Box::new(model),
            tools,
            config,
            session_id: SessionId::new_v4(),
            system_prompt,
            history: Vec::new(),
        }
    }

    pub fn model_name(&self) -> &str {
        self.model.name()
    }

    /// 换模型不清历史：已提交的对话原样交给新模型。`&mut self` 保证只在两轮之间发生。
    pub fn set_model(
        &mut self,
        model: impl Model + 'static,
        temperature: Option<f32>,
        max_tool_rounds: usize,
    ) {
        self.model = Box::new(model);
        self.config.temperature = temperature;
        self.config.max_tool_rounds = max_tool_rounds;
    }

    pub fn tools(&self) -> &ToolRegistry {
        &self.tools
    }

    pub fn history(&self) -> &[Message] {
        &self.history
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
        self.session_id = SessionId::new_v4();
    }

    /// 取消时丢弃 future。已执行工具的外部副作用不在会话事务内。
    pub async fn run_turn(
        &mut self,
        input: &str,
        mut emit: impl FnMut(AgentEvent) + Send,
    ) -> Result<TurnResult, AgentError> {
        if input.trim().is_empty() {
            return Err(AgentError::EmptyInput);
        }
        let mut messages = self.history.clone();
        messages.push(Message::User(UserMessage {
            content: input.to_owned(),
        }));
        let mut usage = Usage::default();

        for round in 0..=self.config.max_tool_rounds {
            emit(AgentEvent::ModelThinking { round: round + 1 });
            let request = CompletionRequest {
                system_prompt: &self.system_prompt,
                messages: &messages,
                tools: self.tools.definitions(),
                temperature: self.config.temperature,
            };
            let message = self
                .model
                .complete(request, &mut |text| {
                    emit(AgentEvent::TextDelta(text.to_owned()));
                })
                .await?;
            validate(&message)?;
            if message.stop_reason == StopReason::Length {
                return Err(ModelError::Response("incomplete reply: length".into()).into());
            }
            let text = message.text();
            if !text.is_empty() {
                emit(AgentEvent::AssistantMessage {
                    content: text.clone(),
                });
            }
            usage.input += message.usage.input;
            usage.output += message.usage.output;
            usage.total_tokens += message.usage.total_tokens;

            let calls: Vec<_> = message.tool_calls().cloned().collect();
            if calls.is_empty() {
                messages.push(Message::Assistant(message));
                self.history = messages;
                return Ok(TurnResult {
                    response: text,
                    usage,
                    rounds: round + 1,
                });
            }
            if round == self.config.max_tool_rounds {
                return Err(AgentError::MaxToolRounds(round));
            }

            let mut results = Vec::new();
            for call in &calls {
                results.push(self.execute(call, &mut emit).await);
            }
            messages.push(Message::Assistant(message));
            messages.extend(results.into_iter().map(Message::ToolResult));
        }
        unreachable!("the last round cannot call tools")
    }

    async fn execute(
        &self,
        call: &ToolCall,
        emit: &mut impl FnMut(AgentEvent),
    ) -> ToolResultMessage {
        emit(AgentEvent::ToolCallStarted {
            call_id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
        });
        let started = Instant::now();
        let context = ToolContext {
            session_id: self.session_id,
            working_dir: self.config.working_dir.clone(),
        };
        let result = match self.tools.get(&call.name) {
            Some(tool) => tool.execute(call.arguments.clone(), context).await,
            None => Err(ToolError::InvalidInput(format!(
                "unknown tool '{}'",
                call.name
            ))),
        };
        let result = match result {
            Ok(output) => ToolResultMessage {
                tool_call_id: call.id.clone(),
                tool_name: call.name.clone(),
                content: output.content,
                details: output.details,
                is_error: false,
            },
            Err(error) => ToolResultMessage {
                tool_call_id: call.id.clone(),
                tool_name: call.name.clone(),
                content: error.to_string(),
                details: None,
                is_error: true,
            },
        };
        emit(AgentEvent::ToolCallFinished {
            call_id: result.tool_call_id.clone(),
            name: result.tool_name.clone(),
            content: result.content.clone(),
            details: result.details.clone(),
            success: !result.is_error,
            duration_ms: started.elapsed().as_millis(),
        });
        result
    }
}

fn validate(message: &AssistantMessage) -> Result<(), ModelError> {
    if message.tool_calls().next().is_none() && message.text().trim().is_empty() {
        return Err(ModelError::Response(
            "expected an assistant reply or tool call".into(),
        ));
    }
    let mut ids = HashSet::new();
    for call in message.tool_calls() {
        if call.id.trim().is_empty() || call.name.trim().is_empty() || !ids.insert(&call.id) {
            return Err(ModelError::Response(
                "invalid or duplicate tool call".into(),
            ));
        }
    }
    if message.stop_reason == StopReason::ToolUse && message.tool_calls().next().is_none() {
        return Err(ModelError::Response(
            "tool-use stop reason without a tool call".into(),
        ));
    }
    Ok(())
}
