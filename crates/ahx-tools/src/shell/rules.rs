use super::{Shell, driver::ExecError};
use crate::remarked;
use ahx_core::{ToolContext, ToolError, ToolOutput, async_trait};

/// 有些命令执行之前要先过一道，例如推送和部署要用户同意。由宿主交给 [`Shell`]；哪些归它管由它自己认。
/// 只管模型要执行的，用户自己用 `!` 执行的不过。
#[async_trait]
pub trait CommandRules: Send + Sync {
    /// 模型要执行 `command`，这时还没有开始。`Err` 是不执行的理由，模型会看到；
    /// 可以执行时，返回的话接在结果后面。这里可以等，中断时不等它答复就放下。
    async fn before_run(
        &self,
        command: &str,
        context: &ToolContext,
    ) -> Result<Option<String>, String>;
}

/// 可以执行了，连同要接在结果后面的话。
#[must_use]
pub struct Permit(Option<String>);

impl Permit {
    /// 命令执行得怎么样都接上。
    pub fn remark(self, result: Result<ToolOutput, ToolError>) -> Result<ToolOutput, ToolError> {
        match result {
            Ok(mut output) => {
                output.content = remarked(output.content, self.0);
                Ok(output)
            }
            Err(ToolError::Direct(text)) => Err(ToolError::Direct(remarked(text, self.0))),
            Err(error) => Err(error),
        }
    }
}

impl Shell {
    /// 模型要执行 `command`，能不能执行。每个会执行命令的工具都要先问它。
    pub async fn permit(&self, command: &str, context: &ToolContext) -> Result<Permit, ToolError> {
        let Some(rules) = &self.rules else {
            return Ok(Permit(None));
        };
        tokio::select! {
            biased;
            () = context.cancellation_token().cancelled() => {
                Err(ToolError::Direct(ExecError::Aborted.to_string()))
            }
            answer = rules.before_run(command, context) => {
                answer.map(Permit).map_err(ToolError::Direct)
            }
        }
    }
}
