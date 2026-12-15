use crate::driver::Workspace;
use ahx_core::{Tool, ToolContext, ToolDefinition, ToolError, async_trait};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{io, path::PathBuf, sync::Arc};

#[derive(Clone, Copy)]
pub(super) enum Action {
    List,
    Read,
    Search,
    Write,
}

pub(super) struct FileTool {
    action: Action,
    workspace: Arc<Workspace>,
}

impl FileTool {
    pub(super) fn new(action: Action, workspace: Arc<Workspace>) -> Self {
        Self { action, workspace }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    path: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    path: PathBuf,
    #[serde(default)]
    offset: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    path: Option<PathBuf>,
    query: String,
    #[serde(default)]
    case_sensitive: bool,
    max_results: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Write {
    path: PathBuf,
    content: String,
}

fn parse<T: DeserializeOwned>(input: Value) -> Result<T, ToolError> {
    serde_json::from_value(input).map_err(|e| ToolError::InvalidInput(e.to_string()))
}

#[async_trait]
impl Tool for FileTool {
    fn definition(&self) -> ToolDefinition {
        let path = json!({"type":"string", "description":"Workspace-relative path"});
        let (name, description, properties, required) = match self.action {
            Action::List => (
                "ls",
                "List up to 256 entries. Default: workspace root.",
                json!({"path":path}),
                json!([]),
            ),
            Action::Read => (
                "read",
                "Read a UTF-8 file (up to 1 MiB). Pass next_offset as offset to continue.",
                json!({"path":path, "offset":{"type":"integer", "minimum":0}}),
                json!(["path"]),
            ),
            Action::Search => (
                "grep",
                "Recursively search UTF-8 files for literal text. Returns line numbers and previews.",
                json!({"path":path, "query":{"type":"string","minLength":1},
                    "case_sensitive":{"type":"boolean"},
                    "max_results":{"type":"integer","minimum":1,"maximum":100}}),
                json!(["query"]),
            ),
            Action::Write => (
                "write",
                "Create or replace a whole UTF-8 file (up to 1 MiB). Creates parent directories.",
                json!({"path":path,"content":{"type":"string"}}),
                json!(["path", "content"]),
            ),
        };
        ToolDefinition {
            name: name.into(),
            description: description.into(),
            parameters: json!({"type":"object", "properties":properties, "required":required, "additionalProperties":false}),
        }
    }

    async fn execute(&self, input: Value, _: ToolContext) -> Result<Value, ToolError> {
        let workspace = Arc::clone(&self.workspace);
        let action = self.action;
        tokio::task::spawn_blocking(move || {
            match action {
                Action::List => {
                    let List { path } = parse(input)?;
                    workspace.list(&path.unwrap_or_else(|| ".".into()))
                }
                Action::Read => {
                    let Read { path, offset } = parse(input)?;
                    workspace.read(&path, offset)
                }
                Action::Search => {
                    let Search {
                        path,
                        query,
                        case_sensitive,
                        max_results,
                    } = parse(input)?;
                    let max = max_results.unwrap_or(40);
                    if query.is_empty() || !(1..=100).contains(&max) {
                        return Err(ToolError::InvalidInput(
                            "expected a query and max_results in 1..=100".into(),
                        ));
                    }
                    workspace.search(
                        &path.unwrap_or_else(|| ".".into()),
                        &query,
                        case_sensitive,
                        max,
                    )
                }
                Action::Write => {
                    let Write { path, content } = parse(input)?;
                    workspace.write(&path, &content)
                }
            }
            .map_err(|error| match error.kind() {
                io::ErrorKind::PermissionDenied => ToolError::PermissionDenied(error.to_string()),
                io::ErrorKind::InvalidInput => ToolError::InvalidInput(error.to_string()),
                _ => ToolError::Failed(error.to_string()),
            })
        })
        .await
        .map_err(|e| ToolError::Failed(e.to_string()))?
    }
}
