use crate::driver::{EditResult, ListResult, ReadResult, SearchResult, Workspace, WriteResult};
use crate::edit_diff::EditBlock;
use ahx_core::{Tool, ToolContext, ToolDefinition, ToolError, ToolOutput, async_trait};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{io, path::PathBuf, sync::Arc};

#[derive(Clone, Copy)]
pub(super) enum Action {
    Edit,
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
    offset: Option<f64>,
    #[serde(default)]
    limit: Option<f64>,
}

#[derive(Deserialize)]
struct EditEntry {
    #[serde(rename = "oldText")]
    old_text: String,
    #[serde(rename = "newText")]
    new_text: String,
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

/// 同 Pi 的 prepareArguments：接受 JSON 字符串、单个 edit 对象和顶层的 oldText/newText 旧写法。
fn prepare_edit_arguments(input: Value) -> Value {
    let Value::Object(mut args) = input else {
        return input;
    };
    match args.get("edits").cloned() {
        Some(Value::String(text)) => {
            if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                match parsed {
                    array @ Value::Array(_) => {
                        args.insert("edits".into(), array);
                    }
                    single if is_single_edit(&single) => {
                        args.insert("edits".into(), Value::Array(vec![single]));
                    }
                    _ => {}
                }
            }
        }
        Some(single) if is_single_edit(&single) => {
            args.insert("edits".into(), Value::Array(vec![single]));
        }
        _ => {}
    }

    let legacy = match (args.get("oldText"), args.get("newText")) {
        (Some(Value::String(old)), Some(Value::String(new))) => Some((old.clone(), new.clone())),
        _ => None,
    };
    if let Some((old_text, new_text)) = legacy {
        let mut edits = match args.remove("edits") {
            Some(Value::Array(items)) => items,
            _ => Vec::new(),
        };
        edits.push(json!({"oldText": old_text, "newText": new_text}));
        args.remove("oldText");
        args.remove("newText");
        args.insert("edits".into(), Value::Array(edits));
    }
    Value::Object(args)
}

fn is_single_edit(value: &Value) -> bool {
    matches!(
        value,
        Value::Object(fields)
            if fields.get("oldText").is_some_and(Value::is_string)
                && fields.get("newText").is_some_and(Value::is_string)
    )
}

fn parse_edit_arguments(input: &Value) -> Result<(PathBuf, Vec<EditBlock>), ToolError> {
    let Value::Object(fields) = input else {
        return Err(ToolError::InvalidInput("expected an object".into()));
    };
    let path = fields
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidInput("missing field `path`".into()))?;
    let Some(Value::Array(items)) = fields.get("edits") else {
        return Err(invalid_edits());
    };
    if items.is_empty() {
        return Err(invalid_edits());
    }
    let edits = items
        .iter()
        .map(|item| {
            serde_json::from_value::<EditEntry>(item.clone()).map(|edit| EditBlock {
                old_text: edit.old_text,
                new_text: edit.new_text,
            })
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| ToolError::InvalidInput(error.to_string()))?;
    Ok((PathBuf::from(path), edits))
}

fn invalid_edits() -> ToolError {
    ToolError::Direct(
        "Edit tool input is invalid. edits must contain at least one replacement.".into(),
    )
}

#[async_trait]
impl Tool for FileTool {
    fn definition(&self) -> ToolDefinition {
        let path =
            json!({"type":"string", "description":"Workspace-relative, absolute, or ~/ path"});
        let (name, description, properties, required, parameters_extra) = match self.action {
            Action::Edit => (
                "edit",
                "Edit a single file using exact text replacement. Every edits[].oldText must match a unique, non-overlapping region of the original file. If two changes affect the same block or nearby lines, merge them into one edit instead of emitting overlapping edits. Do not include large unchanged regions just to connect distant changes.",
                json!({
                    "path": {"type":"string", "description":"Path to the file to edit (relative or absolute)"},
                    "edits": {
                        "type":"array",
                        "description":"One or more targeted replacements. Each edit is matched against the original file, not incrementally. Do not include overlapping or nested edits. If two changes touch the same block or nearby lines, merge them into one edit instead.",
                        "items": {
                            "type":"object",
                            "required":["oldText","newText"],
                            "properties": {
                                "oldText": {"type":"string", "description":"Exact text for one targeted replacement. It must be unique in the original file and must not overlap with any other edits[].oldText in the same call."},
                                "newText": {"type":"string", "description":"Replacement text for this targeted edit."}
                            }
                        }
                    }
                }),
                json!(["path", "edits"]),
                false,
            ),
            Action::List => (
                "ls",
                "List up to 256 entries. Default: workspace root.",
                json!({"path":path}),
                json!([]),
                true,
            ),
            Action::Read => (
                "read",
                "Read the contents of a file. Supports text files and images (jpg, png, gif, webp, bmp). Images are sent as attachments. For text files, output is truncated to 2000 lines or 50KB (whichever is hit first). Use offset/limit for large files. When you need the full file, continue with offset until complete.",
                json!({"path":{"type":"string", "description":"Path to the file to read (relative or absolute)"}, "offset":{"type":"number", "description":"Line number to start reading from (1-indexed)"}, "limit":{"type":"number", "description":"Maximum number of lines to read"}}),
                json!(["path"]),
                false,
            ),
            Action::Search => (
                "grep",
                "Recursively search UTF-8 files for literal text. Returns line numbers and previews.",
                json!({"path":path, "query":{"type":"string","minLength":1},
                    "case_sensitive":{"type":"boolean"},
                    "max_results":{"type":"integer","minimum":1,"maximum":100}}),
                json!(["query"]),
                true,
            ),
            Action::Write => (
                "write",
                "Write content to a file. Creates the file if it doesn't exist, overwrites if it does. Automatically creates parent directories.",
                json!({"path":{"type":"string", "description":"Path to the file to write (relative or absolute)"}, "content":{"type":"string", "description":"Content to write to the file"}}),
                json!(["path", "content"]),
                false,
            ),
        };
        let mut parameters = json!({"type":"object", "properties":properties, "required":required});
        if parameters_extra {
            parameters["additionalProperties"] = json!(false);
        }
        ToolDefinition {
            name: name.into(),
            description: description.into(),
            parameters,
        }
    }

    async fn execute(&self, input: Value, _: ToolContext) -> Result<ToolOutput, ToolError> {
        let workspace = Arc::clone(&self.workspace);
        let action = self.action;
        tokio::task::spawn_blocking(move || match action {
            Action::Edit => {
                let input = prepare_edit_arguments(input);
                let (path, edits) = parse_edit_arguments(&input)?;
                workspace
                    .edit(&path, &edits)
                    .map(edit_output)
                    .map_err(|error| ToolError::Direct(error.to_string()))
            }
            Action::List => {
                let List { path } = parse(input)?;
                workspace
                    .list(&path.unwrap_or_else(|| ".".into()))
                    .map(list_output)
                    .map_err(tool_error)
            }
            Action::Read => {
                let Read {
                    path,
                    offset,
                    limit,
                } = parse(input)?;
                workspace
                    .read(&path, offset, limit)
                    .map(read_output)
                    .map_err(|error| ToolError::Direct(error.to_string()))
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
                    .map_err(|error| ToolError::Direct(error.to_string()))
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
            "truncated": result.truncated,
        })),
    }
}

fn read_output(result: ReadResult) -> ToolOutput {
    ToolOutput {
        content: result.content,
        details: result.truncation,
    }
}

fn edit_output(result: EditResult) -> ToolOutput {
    ToolOutput {
        content: result.content,
        details: Some(result.details),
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
        details: Some(json!({"truncated": result.truncated})),
    }
}

fn write_output(result: WriteResult) -> ToolOutput {
    ToolOutput {
        content: format!("Successfully wrote to {}", result.path),
        details: None,
    }
}
