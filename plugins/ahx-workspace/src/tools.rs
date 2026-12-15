use crate::driver::{ListResult, ReadResult, SearchResult, Workspace, WriteResult};
use ahx_core::{Tool, ToolContext, ToolDefinition, ToolError, ToolOutput, async_trait};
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
    serde_json::from_value(input).map_err(|error| ToolError::InvalidInput(error.to_string()))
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
                "Read a UTF-8 file (up to 1 MiB). Output shows file text directly; pass offset from the continuation hint to read more.",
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

    async fn execute(&self, input: Value, _: ToolContext) -> Result<ToolOutput, ToolError> {
        let workspace = Arc::clone(&self.workspace);
        let action = self.action;
        tokio::task::spawn_blocking(move || match action {
            Action::List => {
                let List { path } = parse(input)?;
                workspace
                    .list(&path.unwrap_or_else(|| ".".into()))
                    .map(list_output)
                    .map_err(tool_error)
            }
            Action::Read => {
                let Read { path, offset } = parse(input)?;
                workspace
                    .read(&path, offset)
                    .map(read_output)
                    .map_err(tool_error)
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
                workspace
                    .search(
                        &path.unwrap_or_else(|| ".".into()),
                        &query,
                        case_sensitive,
                        max,
                    )
                    .map(search_output)
                    .map_err(tool_error)
            }
            Action::Write => {
                let Write { path, content } = parse(input)?;
                workspace
                    .write(&path, &content)
                    .map(write_output)
                    .map_err(tool_error)
            }
        })
        .await
        .map_err(|error| ToolError::Failed(error.to_string()))?
    }
}

fn tool_error(error: io::Error) -> ToolError {
    match error.kind() {
        io::ErrorKind::PermissionDenied => ToolError::PermissionDenied(error.to_string()),
        io::ErrorKind::InvalidInput => ToolError::InvalidInput(error.to_string()),
        _ => ToolError::Failed(error.to_string()),
    }
}

fn list_output(result: ListResult) -> ToolOutput {
    let mut content = result.entries.join("\n");
    if content.is_empty() {
        content.push_str("(directory is empty)");
    }
    if result.truncated {
        content.push_str("\n\n[Listing truncated after 256 entries.]");
    }
    ToolOutput {
        content,
        details: Some(json!({
            "path": result.path,
            "entries": result.entries,
            "truncated": result.truncated,
        })),
    }
}

fn read_output(result: ReadResult) -> ToolOutput {
    let mut content = result.content.clone();
    if let Some(next_offset) = result.next_offset {
        content.push_str(&format!(
            "\n\n[Showing characters {}-{} of {}. Use offset={} to continue.]",
            result.offset + 1,
            result.offset + result.content.chars().count(),
            result.total_chars,
            next_offset,
        ));
    }
    ToolOutput {
        content,
        details: Some(json!({
            "path": result.path,
            "content": result.content,
            "offset": result.offset,
            "total_chars": result.total_chars,
            "next_offset": result.next_offset,
        })),
    }
}

fn search_output(result: SearchResult) -> ToolOutput {
    let mut content = result
        .matches
        .iter()
        .map(|item| format!("{}:{}: {}", item.path, item.line, item.text))
        .collect::<Vec<_>>()
        .join("\n");
    if content.is_empty() {
        content.push_str(if result.truncated {
            "No matches found before search was truncated."
        } else {
            "No matches found."
        });
    } else if result.truncated {
        content
            .push_str("\n\n[Search results truncated; narrow the search or increase max_results.]");
    }
    ToolOutput {
        content,
        details: Some(json!({
            "matches": result.matches.iter().map(|item| json!({
                "path": item.path,
                "line": item.line,
                "text": item.text,
            })).collect::<Vec<_>>(),
            "truncated": result.truncated,
        })),
    }
}

fn write_output(result: WriteResult) -> ToolOutput {
    ToolOutput {
        content: format!("Wrote {} ({} bytes).", result.path, result.bytes),
        details: Some(json!({"path": result.path, "bytes": result.bytes})),
    }
}
