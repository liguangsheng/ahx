use super::driver::{EditResult, ListResult, ReadResult, Workspace, WriteResult};
use super::edit_diff::EditBlock;
use super::search::{self, FindRequest, GrepRequest, Output as SearchOutput};
use ahx_core::{Tool, ToolContext, ToolDefinition, ToolError, ToolOutput, ToolPrompt, async_trait};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Copy)]
pub(super) enum Action {
    Edit,
    Find,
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
    #[serde(default)]
    limit: Option<f64>,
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
    pattern: String,
    #[serde(default)]
    path: Option<PathBuf>,
    #[serde(default)]
    glob: Option<String>,
    #[serde(default, rename = "ignoreCase")]
    ignore_case: bool,
    #[serde(default)]
    literal: bool,
    #[serde(default)]
    context: Option<f64>,
    #[serde(default)]
    limit: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Find {
    pattern: String,
    #[serde(default)]
    path: Option<PathBuf>,
    #[serde(default)]
    limit: Option<f64>,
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
            Action::Find => (
                "find",
                "Search for files by glob pattern. Returns matching file paths relative to the search directory. Respects .gitignore. Output is truncated to 1000 results or 50KB (whichever is hit first).",
                json!({
                    "pattern": {"type":"string", "description":"Glob pattern relative to the search directory, e.g. 'src/**/*.ts'. Without '/', e.g. '*.ts', it matches file names at any depth"},
                    "path": {"type":"string", "description":"Directory to search in (default: current directory)"},
                    "limit": {"type":"number", "description":"Maximum number of results (default: 1000)"}
                }),
                json!(["pattern"]),
                false,
            ),
            Action::List => (
                "ls",
                "List directory contents. Returns entries sorted alphabetically, with '/' suffix for directories. Includes dotfiles. Output is truncated to 500 entries or 50KB (whichever is hit first).",
                json!({
                    "path": {"type":"string", "description":"Directory to list (default: current directory)"},
                    "limit": {"type":"number", "description":"Maximum number of entries to return (default: 500)"}
                }),
                json!([]),
                false,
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
                "Search file contents for a pattern. Returns matching lines with file paths and line numbers. Respects .gitignore. Output is truncated to 100 matches or 50KB (whichever is hit first). Long lines are truncated to 500 chars.",
                json!({
                    "pattern": {"type":"string", "description":"Search pattern (regex or literal string)"},
                    "path": {"type":"string", "description":"Directory or file to search (default: current directory)"},
                    "glob": {"type":"string", "description":"Filter files by glob pattern relative to path, e.g. 'src/**/*.ts'. Without '/', e.g. '*.ts', it matches file names at any depth"},
                    "ignoreCase": {"type":"boolean", "description":"Case-insensitive search (default: false)"},
                    "literal": {"type":"boolean", "description":"Treat pattern as literal string instead of regex (default: false)"},
                    "context": {"type":"number", "description":"Number of lines to show before and after each match (default: 0)"},
                    "limit": {"type":"number", "description":"Maximum number of matches to return (default: 100)"}
                }),
                json!(["pattern"]),
                false,
            ),
            Action::Write => (
                "write",
                "Write content to a file. Creates the file if it doesn't exist, overwrites if it does. Automatically creates parent directories.",
                json!({"path":{"type":"string", "description":"Path to the file to write (relative or absolute)"}, "content":{"type":"string", "description":"Content to write to the file"}}),
                json!(["path", "content"]),
                false,
            ),
        };
        let mut parameters = json!({"type":"object", "properties":properties});
        if !required.as_array().is_some_and(Vec::is_empty) {
            parameters["required"] = required;
        }
        if parameters_extra {
            parameters["additionalProperties"] = json!(false);
        }
        ToolDefinition {
            name: name.into(),
            description: description.into(),
            parameters,
        }
    }

    fn prompt(&self) -> ToolPrompt {
        let (snippet, guidelines): (&str, &[&str]) = match self.action {
            Action::List => ("List directory contents", &[]),
            Action::Read => (
                "Read file contents",
                &["Use read to examine files instead of cat or sed."],
            ),
            Action::Search => (
                "Search file contents for patterns (respects .gitignore)",
                &[],
            ),
            Action::Write => (
                "Create or overwrite files",
                &["Use write only for new files or complete rewrites."],
            ),
            Action::Edit => (
                "Make precise file edits with exact text replacement, including multiple disjoint edits in one call",
                &[
                    "Use edit for targeted changes. Batch changes to one file in a single call.",
                    "Each edits[].oldText must exactly and uniquely match the original file. Keep matches short and non-overlapping; merge nearby changes without including large unchanged regions.",
                ],
            ),
            Action::Find => ("Find files by glob pattern (respects .gitignore)", &[]),
        };
        ToolPrompt {
            snippet: Some(snippet.into()),
            guidelines: guidelines.iter().map(|rule| (*rule).to_owned()).collect(),
        }
    }

    async fn execute(&self, input: Value, context: ToolContext) -> Result<ToolOutput, ToolError> {
        let workspace = Arc::clone(&self.workspace);
        let (action, session) = (self.action, context.session_id);
        let mutation_guard = match action {
            Action::Edit => {
                let prepared = prepare_edit_arguments(input.clone());
                let (path, _) = parse_edit_arguments(&prepared)?;
                Some(lock_file_mutation(&workspace, &path, &context).await?)
            }
            Action::Write => {
                let request: Write = parse(input.clone())?;
                Some(lock_file_mutation(&workspace, &request.path, &context).await?)
            }
            _ => None,
        };
        tokio::task::spawn_blocking(move || {
            let _mutation_guard = mutation_guard;
            match action {
                Action::Edit => {
                    let input = prepare_edit_arguments(input);
                    let (path, edits) = parse_edit_arguments(&input)?;
                    workspace
                        .edit(session, &path, &edits)
                        .map(edit_output)
                        .map_err(|error| ToolError::Direct(error.to_string()))
                }
                Action::Find => {
                    let Find {
                        pattern,
                        path,
                        limit,
                    } = parse(input)?;
                    let resolved = workspace
                        .resolve(&path.unwrap_or_else(|| ".".into()))
                        .map_err(|error| ToolError::Direct(error.to_string()))?;
                    search::find(
                        &resolved,
                        FindRequest {
                            pattern: &pattern,
                            limit,
                        },
                    )
                    .map(search_output)
                    .map_err(|error| ToolError::Direct(error.to_string()))
                }
                Action::List => {
                    let List { path, limit } = parse(input)?;
                    workspace
                        .list(&path.unwrap_or_else(|| ".".into()), limit)
                        .map(list_output)
                        .map_err(|error| ToolError::Direct(error.to_string()))
                }
                Action::Read => {
                    let Read {
                        path,
                        offset,
                        limit,
                    } = parse(input)?;
                    workspace
                        .read(session, &path, offset, limit)
                        .map(read_output)
                        .map_err(|error| ToolError::Direct(error.to_string()))
                }
                Action::Search => {
                    let Search {
                        pattern,
                        path,
                        glob,
                        ignore_case,
                        literal,
                        context,
                        limit,
                    } = parse(input)?;
                    let resolved = workspace
                        .resolve(&path.unwrap_or_else(|| ".".into()))
                        .map_err(|error| ToolError::Direct(error.to_string()))?;
                    search::grep(
                        &resolved,
                        GrepRequest {
                            pattern: &pattern,
                            glob: glob.as_deref(),
                            ignore_case,
                            literal,
                            context,
                            limit,
                        },
                    )
                    .map(search_output)
                    .map_err(|error| ToolError::Direct(error.to_string()))
                }
                Action::Write => {
                    let Write { path, content } = parse(input)?;
                    workspace
                        .write(session, &path, content)
                        .map(write_output)
                        .map_err(|error| ToolError::Direct(error.to_string()))
                }
            }
        })
        .await
        .map_err(|error| ToolError::Failed(error.to_string()))?
    }
}

async fn lock_file_mutation(
    workspace: &Workspace,
    path: &Path,
    context: &ToolContext,
) -> Result<tokio::sync::OwnedMutexGuard<()>, ToolError> {
    let queue = workspace
        .mutation_queue(path)
        .map_err(|error| ToolError::Direct(error.to_string()))?;
    tokio::select! {
        biased;
        _ = context.cancellation_token().cancelled() => {
            Err(ToolError::Direct("Operation aborted".into()))
        }
        guard = queue.lock_owned() => Ok(guard),
    }
}
fn list_output(result: ListResult) -> ToolOutput {
    ToolOutput {
        content: result.content,
        images: Vec::new(),
        details: result.details,
    }
}

fn read_output(result: ReadResult) -> ToolOutput {
    let images = result.image.into_iter().collect();
    ToolOutput {
        content: result.content,
        images,
        details: result.truncation,
    }
}

fn search_output(result: SearchOutput) -> ToolOutput {
    ToolOutput {
        content: result.content,
        images: Vec::new(),
        details: result.details,
    }
}

fn edit_output(result: EditResult) -> ToolOutput {
    ToolOutput {
        content: result.content,
        images: Vec::new(),
        details: Some(result.details),
    }
}

fn write_output(result: WriteResult) -> ToolOutput {
    ToolOutput {
        content: result.content,
        images: Vec::new(),
        details: result.details,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ahx_core::{CancellationToken, SessionId};
    use tempfile::tempdir;

    #[tokio::test]
    async fn write_waits_for_the_shared_file_mutation_queue() {
        let root = tempdir().unwrap();
        let workspace = Arc::new(Workspace::open(root.path(), None).unwrap());
        let path = root.path().join("shared.txt");
        let queue = workspace.mutation_queue(&path).unwrap();
        let held = queue.lock_owned().await;
        let tool = FileTool::new(Action::Write, Arc::clone(&workspace));
        let context = ToolContext::new(SessionId::nil(), root.path().to_path_buf());
        let tool_task = tokio::spawn(async move {
            tool.execute(json!({"path":"shared.txt", "content":"written"}), context)
                .await
        });

        tokio::task::yield_now().await;
        assert!(
            !path.exists(),
            "write must wait while the same-file lock is held"
        );
        drop(held);
        let output = tokio::time::timeout(std::time::Duration::from_secs(1), tool_task)
            .await
            .expect("write should resume when the lock is released")
            .unwrap()
            .unwrap();
        assert_eq!(output.content, "Successfully wrote to shared.txt");
        assert_eq!(std::fs::read_to_string(path).unwrap(), "written");
    }

    #[tokio::test]
    async fn cancelled_write_waiting_for_file_lock_does_not_mutate_file() {
        let root = tempdir().unwrap();
        let workspace = Arc::new(Workspace::open(root.path(), None).unwrap());
        let path = root.path().join("shared.txt");
        let queue = workspace.mutation_queue(&path).unwrap();
        let held = queue.lock_owned().await;
        let tool = FileTool::new(Action::Write, Arc::clone(&workspace));
        let cancellation = CancellationToken::new();
        let context = ToolContext::with_cancellation(
            SessionId::nil(),
            root.path().to_path_buf(),
            cancellation.clone(),
        );
        let tool_task = tokio::spawn(async move {
            tool.execute(
                json!({"path":"shared.txt", "content":"must not be written"}),
                context,
            )
            .await
        });

        tokio::task::yield_now().await;
        cancellation.cancel();
        let error = tokio::time::timeout(std::time::Duration::from_secs(1), tool_task)
            .await
            .expect("cancelled lock wait should finish promptly")
            .unwrap()
            .unwrap_err();
        assert_eq!(error.to_string(), "Operation aborted");
        drop(held);
        assert!(!path.exists());
    }
}
