use ahx_host::{ImageContent, goals};
use anyhow::{Context, Result, bail};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use crate::app::InitialPrompt;

/// Resolve Pi-style `@file` arguments into the first user prompt. Images stay binary
/// attachments; text files are included with a path marker, matching Pi's CLI behavior.
pub(crate) fn prepare_initial_prompts(
    piped_input: Option<String>,
    arguments: Vec<String>,
    cwd: &Path,
) -> Result<Vec<InitialPrompt>> {
    let mut file_text = String::new();
    let mut images = Vec::new();
    let mut messages = Vec::new();

    for argument in arguments {
        let Some(file_argument) = argument.strip_prefix('@') else {
            messages.push(argument);
            continue;
        };
        if file_argument.is_empty() {
            bail!("@file path is empty");
        }
        let path = resolve_file_path(file_argument, cwd);
        let absolute = path
            .canonicalize()
            .with_context(|| format!("File not found: {}", path.display()))?;
        let bytes = fs::read(&absolute)
            .with_context(|| format!("Could not read file {}", absolute.display()))?;
        if bytes.is_empty() {
            continue;
        }
        match ImageContent::from_bytes(&bytes)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("Could not process image {}", absolute.display()))?
        {
            Some(image) => {
                file_text.push_str(&format!("<file name=\"{}\"></file>\n", absolute.display()));
                images.push(image);
            }
            None => {
                let text = String::from_utf8(bytes).with_context(|| {
                    format!("Could not read file {} as UTF-8 text", absolute.display())
                })?;
                let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
                file_text.push_str(&format!(
                    "<file name=\"{}\">\n{text}\n</file>\n",
                    absolute.display()
                ));
            }
        }
    }

    let mut prompts: Vec<_> = messages
        .into_iter()
        .map(|content| InitialPrompt {
            content,
            images: Vec::new(),
        })
        .collect();
    let mut prefix = String::new();
    if let Some(piped) = piped_input.filter(|text| !text.is_empty()) {
        prefix.push_str(&piped);
    }
    if !file_text.is_empty() {
        if !prefix.is_empty() {
            prefix.push_str("\n\n");
        }
        prefix.push_str(&file_text);
    }
    if !prefix.is_empty() {
        if let Some(first) = prompts.first_mut() {
            let content = std::mem::take(&mut first.content);
            first.content = if content.is_empty() {
                prefix
            } else if sets_goal(&content) {
                // 命令写在最前面才认得出来。
                format!("{content}\n\n{prefix}")
            } else {
                format!("{prefix}\n\n{content}")
            };
        } else {
            prompts.push(InitialPrompt {
                content: prefix,
                images: Vec::new(),
            });
        }
    }
    if !images.is_empty() {
        if prompts.is_empty() {
            prompts.push(InitialPrompt {
                content: "Please inspect the attached image(s).".into(),
                images,
            });
        } else {
            prompts[0].images = images;
        }
    }
    Ok(prompts)
}

/// 是不是要设下目标；条件太长的也算，之后会报错。
fn sets_goal(content: &str) -> bool {
    use goals::Command;
    matches!(Command::read(content), Some(Ok(Command::Set(_)) | Err(_)))
}

fn resolve_file_path(path: &str, cwd: &Path) -> PathBuf {
    let path = path.strip_prefix("file://").unwrap_or(path);
    if path == "~" {
        return dirs::home_dir().unwrap_or_default();
    }
    if let Some(relative) = path.strip_prefix("~/") {
        return dirs::home_dir().unwrap_or_default().join(relative);
    }
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

/// 存成临时文件，退出后也留着：会话里还记着它的路径。
pub(crate) fn keep_image(bytes: &[u8], extension: &str) -> Result<PathBuf> {
    let mut file = tempfile::Builder::new()
        .prefix("ahx-clipboard-")
        .suffix(&format!(".{extension}"))
        .tempfile()?;
    file.write_all(bytes)?;
    Ok(file.keep()?.1)
}

/// 用外部编辑器改一段文字，返回改完的内容。
/// 命令按空白拆开，例如 `code --wait` 会执行 `code --wait <临时文件>`。
pub(crate) async fn edit(command: &str, text: &str) -> Result<String> {
    let draft = tempfile::Builder::new()
        .prefix("ahx-")
        .suffix(".md")
        .tempfile()?;
    fs::write(draft.path(), text)?;
    let mut words = command.split_whitespace();
    let status = tokio::process::Command::new(words.next().unwrap_or_default())
        .args(words)
        .arg(draft.path())
        .status()
        .await
        .map_err(|_| anyhow::anyhow!("Failed to launch external editor: {command}"))?;
    if !status.success() {
        let reason = status
            .code()
            .map_or_else(|| status.to_string(), |code| format!("code {code}"));
        bail!("External editor exited with {reason}; prompt unchanged");
    }

    let edited = fs::read_to_string(draft.path())?;
    let edited = edited.strip_prefix('\u{feff}').unwrap_or(&edited);
    Ok(edited.strip_suffix('\n').unwrap_or(edited).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[cfg(unix)]
    #[tokio::test]
    async fn an_external_editor_changes_the_prompt() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempdir().unwrap();
        let editor = root.path().join("editor");
        let script = "#!/bin/sh\nprintf '%s\\n' \"$1 $(cat \"$2\")\" > \"$2\"\n";
        fs::write(&editor, script).unwrap();
        fs::set_permissions(&editor, fs::Permissions::from_mode(0o755)).unwrap();

        let command = format!("{} --wait", editor.display());
        assert_eq!(
            edit(&command, "两行\n草稿").await.unwrap(),
            "--wait 两行\n草稿"
        );

        let failed = edit("false", "草稿").await.unwrap_err();
        assert!(failed.to_string().contains("exited with code 1"));
        let missing = edit("/no/such/editor", "草稿").await.unwrap_err();
        assert!(missing.to_string().contains("Failed to launch"));
    }

    #[test]
    fn file_arguments_mix_text_images_stdin_and_multiple_messages() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("notes.txt"), "notes body").unwrap();
        let image = [
            0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0, 0, 0, 0,
        ];
        fs::write(root.path().join("image.png"), image).unwrap();
        let prompts = prepare_initial_prompts(
            Some("stdin prefix".into()),
            vec![
                "@notes.txt".into(),
                "first question".into(),
                "@image.png".into(),
                "second".into(),
            ],
            root.path(),
        )
        .unwrap();
        assert_eq!(prompts.len(), 2);
        assert!(
            prompts[0]
                .content
                .starts_with("stdin prefix\n\n<file name=\"")
        );
        assert!(prompts[0].content.contains("notes body"));
        assert_eq!(prompts[0].content.matches("<file name=").count(), 2);
        assert_eq!(prompts[0].images.len(), 1);
        assert_eq!(prompts[0].images[0].mime_type, "image/png");
        assert_eq!(prompts[0].images[0].data, "iVBORw0KGgoAAAAA");
        assert_eq!(prompts[1].content, "second");
        assert!(prompts[1].images.is_empty());
    }

    #[test]
    fn a_goal_stays_in_front_of_what_comes_with_it() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("spec.md"), "the spec").unwrap();
        let first = |message: &str| {
            let arguments = vec!["@spec.md".into(), message.into()];
            let prompts = prepare_initial_prompts(Some("piped".into()), arguments, root.path());
            prompts.unwrap().remove(0).content
        };
        let content = first("/goal follow the spec");
        assert!(
            content.starts_with("/goal follow the spec\n\npiped\n\n<file name=\""),
            "{content}"
        );
        assert!(content.contains("the spec\n</file>"), "{content}");
        // 太长的也是，之后才报得出错。
        let long = format!("/goal {}", "x".repeat(8_001));
        assert!(first(&long).starts_with(&long));
        // 不然就成了设下一个叫 clear 的目标。
        assert!(first("/goal clear").starts_with("piped"));
    }

    #[test]
    fn file_argument_rejects_missing_and_unsupported_binary_files() {
        let root = tempdir().unwrap();
        let error =
            prepare_initial_prompts(None, vec!["@missing.png".into()], root.path()).unwrap_err();
        assert!(error.to_string().contains("File not found"));
        fs::write(root.path().join("binary.bin"), [0, 1, 2, 255]).unwrap();
        let error =
            prepare_initial_prompts(None, vec!["@binary.bin".into()], root.path()).unwrap_err();
        assert!(error.to_string().contains("UTF-8 text"));
    }
}
