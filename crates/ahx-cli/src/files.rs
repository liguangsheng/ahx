use ahx_host::ImageContent;
use anyhow::{Context, Result, bail};
use std::{fs, path::Path};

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
            first.content = if first.content.is_empty() {
                prefix
            } else {
                format!("{prefix}\n\n{}", first.content)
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

fn resolve_file_path(path: &str, cwd: &Path) -> std::path::PathBuf {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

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
