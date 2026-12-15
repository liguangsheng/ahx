use crate::{
    AgentConfig, AgentEvent, ChatMessage, CompletionRequest, Model, ModelError, Role, SessionId,
    ToolCall, ToolContext, ToolError, ToolRegistry, TurnResult, Usage,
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
    history: Vec<ChatMessage>,
}

impl Agent {
    pub fn new(model: impl Model + 'static, tools: ToolRegistry, config: AgentConfig) -> Self {
        // 顺序与 Pi 一致：基础提示词、工具说明、追加段。空段不留空行。
        let prompt = std::iter::once(config.system_prompt.as_str())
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
            history: vec![ChatMessage::system(prompt)],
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

    pub fn history(&self) -> &[ChatMessage] {
        &self.history[1..]
    }

    pub fn clear_history(&mut self) {
        self.history.truncate(1);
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
        messages.push(ChatMessage::user(input));
        let mut usage = None;

        for round in 0..=self.config.max_tool_rounds {
            emit(AgentEvent::ModelThinking { round: round + 1 });
            let request = CompletionRequest {
                messages: &messages,
                tools: self.tools.definitions(),
                temperature: self.config.temperature,
            };
            let response = self
                .model
                .complete(request, &mut |text| {
                    emit(AgentEvent::TextDelta(text.to_owned()));
                })
                .await?;
            if let Some(reason @ ("length" | "content_filter")) = response.finish_reason.as_deref()
            {
                return Err(ModelError::Response(format!("incomplete reply: {reason}")).into());
            }
            if let Some(next) = response.usage {
                let total = usage.get_or_insert_with(Usage::default);
                total.prompt_tokens += next.prompt_tokens;
                total.completion_tokens += next.completion_tokens;
                total.total_tokens += next.total_tokens;
            }

            let message = response.message;
            validate(&message)?;
            if !message.content.is_empty() {
                emit(AgentEvent::AssistantMessage {
                    content: message.content.clone(),
                });
            }
            if message.tool_calls.is_empty() {
                let response = message.content.clone();
                messages.push(message);
                self.history = messages;
                return Ok(TurnResult {
                    response,
                    usage,
                    rounds: round + 1,
                });
            }
            if round == self.config.max_tool_rounds {
                return Err(AgentError::MaxToolRounds(round));
            }

            let mut results = Vec::new();
            for call in &message.tool_calls {
                results.push(self.execute(call, &mut emit).await);
            }
            messages.push(message);
            messages.extend(results);
        }
        unreachable!("the last round cannot call tools")
    }

    async fn execute(&self, call: &ToolCall, emit: &mut impl FnMut(AgentEvent)) -> ChatMessage {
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
        let success = result.is_ok();
        let (content, details) = match result {
            Ok(output) => (output.content, output.details),
            // 工具失败由 success 标识，模型拿到的是错误文本本身，不包 JSON。
            Err(error) => (error.to_string(), None),
        };
        emit(AgentEvent::ToolCallFinished {
            call_id: call.id.clone(),
            name: call.name.clone(),
            content: content.clone(),
            details,
            success,
            duration_ms: started.elapsed().as_millis(),
        });
        ChatMessage::tool(&call.id, &call.name, content)
    }
}

fn validate(message: &ChatMessage) -> Result<(), ModelError> {
    if message.role != Role::Assistant
        || (message.tool_calls.is_empty() && message.content.trim().is_empty())
    {
        return Err(ModelError::Response(
            "expected an assistant reply or tool call".into(),
        ));
    }
    let mut ids = HashSet::new();
    for call in &message.tool_calls {
        if call.id.trim().is_empty() || call.name.trim().is_empty() || !ids.insert(&call.id) {
            return Err(ModelError::Response(
                "invalid or duplicate tool call".into(),
            ));
        }
    }
    Ok(())
}
