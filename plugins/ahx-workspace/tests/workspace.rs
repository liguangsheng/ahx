use ahx_core::ToolRegistry;
use ahx_workspace::WorkspacePlugin;
use serde_json::json;
use tempfile::tempdir;

fn registry(root: &std::path::Path) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry
        .register_plugin(WorkspacePlugin::new(root).unwrap())
        .unwrap();
    registry
}

#[test]
fn plugin_offers_five_tools_named_like_pi() {
    let root = tempdir().unwrap();
    let registry = registry(root.path());
    assert_eq!(registry.names(), ["ls", "read", "grep", "write", "edit"]);
    let offered: Vec<_> = registry
        .definitions()
        .iter()
        .map(|def| def.name.as_str())
        .collect();
    assert_eq!(offered, ["ls", "read", "grep", "write", "edit"]);
}

/// 期望值来自 Pi 1.9.0 的 edit 工具（`tests/fixtures/pi_edit.json`，由 Node 生成）。
#[tokio::test]
async fn edit_matches_pi_fixture() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/pi_edit.json")).unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    assert!(cases.len() > 40);

    let definition = fixture["schema"].clone();
    let schema_root = tempdir().unwrap();
    let schema_registry = registry(schema_root.path());
    let actual = schema_registry
        .definitions()
        .iter()
        .find(|def| def.name == "edit")
        .unwrap();
    assert_eq!(
        serde_json::json!({
            "name": actual.name,
            "description": actual.description,
            "parameters": actual.parameters,
        }),
        definition,
        "edit 的 schema 与 Pi 不一致"
    );

    let mut failures = Vec::new();

    for case in cases {
        let name = case["name"].as_str().unwrap();
        let root = tempdir().unwrap();
        for (file, text) in case["files"].as_object().unwrap() {
            let path = root.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text.as_str().unwrap()).unwrap();
        }
        let result = registry(root.path())
            .get("edit")
            .unwrap()
            .execute(case["input"].clone(), context())
            .await;

        match (&result, case.get("error")) {
            (Err(error), Some(expected)) => {
                if error.to_string() != expected.as_str().unwrap() {
                    failures.push(format!(
                        "{name}: 报错不符\n  Pi:  {expected}\n  ahx: {error}"
                    ));
                }
            }
            (Ok(output), None) => {
                if output.content != case["content"].as_str().unwrap() {
                    failures.push(format!(
                        "{name}: 结果文本不符\n  Pi:  {}\n  ahx: {}",
                        case["content"], output.content
                    ));
                }
                if output.details.as_ref() != case.get("details") {
                    failures.push(format!(
                        "{name}: details 不符\n  Pi:  {}\n  ahx: {}",
                        case["details"],
                        output.details.clone().unwrap_or_default()
                    ));
                }
            }
            _ => failures.push(format!("{name}: 成功与失败不一致：{result:?}")),
        }

        for (file, expected) in case["after"].as_object().unwrap() {
            let actual = std::fs::read(root.path().join(file)).unwrap();
            let expected = expected.as_str().unwrap().as_bytes();
            if actual != expected {
                failures.push(format!(
                    "{name}: {file} 字节不符\n  Pi:  {expected:?}\n  ahx: {actual:?}"
                ));
            }
        }
    }

    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[tokio::test]
async fn read_tools_access_files_outside_workspace_and_write_can_be_deselected() {
    let root = tempdir().unwrap();
    std::fs::write(root.path().join("note.txt"), "hello agent").unwrap();

    // 只读由宿主选择：插件仍注册 write，取消选中后模型看不到也调不到。
    let mut registry = registry(root.path());
    registry.retain(|name| name != "write");
    assert!(registry.get("write").is_none());
    assert!(registry.definitions().iter().all(|def| def.name != "write"));

    let output = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":"note.txt"}), context())
        .await
        .unwrap();
    assert_eq!(output.content, "hello agent");
    assert!(output.details.is_none());

    let file_text = "{\"content\":\"not a preview field\"}\nquoted: \"text\"\\path";
    std::fs::write(root.path().join("literal.json"), file_text).unwrap();
    let raw = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":"literal.json"}), context())
        .await
        .unwrap();
    assert_eq!(raw.content, file_text);
    assert!(raw.details.is_none());
}

#[tokio::test]
async fn write_tool_creates_parents_and_overwrites() {
    let root = tempdir().unwrap();
    let registry = registry(root.path());

    let output = registry
        .get("write")
        .unwrap()
        .execute(json!({"path":"nested/out.txt","content":"new"}), context())
        .await
        .unwrap();
    assert_eq!(output.content, "Successfully wrote to nested/out.txt");
    assert!(output.details.is_none());
    assert_eq!(
        std::fs::read_to_string(root.path().join("nested/out.txt")).unwrap(),
        "new"
    );
}

/// 期望值来自 Pi 1.9.0 的 write 工具（`tests/fixtures/pi_write.json`，由 Node 生成）。
#[tokio::test]
async fn write_matches_pi_fixture() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/pi_write.json")).unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    assert!(cases.len() >= 9);

    let schema_root = tempdir().unwrap();
    let schema_registry = registry(schema_root.path());
    let actual = schema_registry
        .definitions()
        .iter()
        .find(|def| def.name == "write")
        .unwrap();
    assert_eq!(
        serde_json::json!({
            "name": actual.name,
            "description": actual.description,
            "parameters": actual.parameters,
        }),
        fixture["schema"],
        "write 的 schema 与 Pi 不一致"
    );

    let mut failures = Vec::new();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let root = tempdir().unwrap();
        for (file, text) in case["files"].as_object().unwrap() {
            let path = root.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text.as_str().unwrap()).unwrap();
        }
        let result = registry(root.path())
            .get("write")
            .unwrap()
            .execute(case["input"].clone(), context())
            .await;
        let root_text = root.path().display().to_string();
        match (&result, case.get("error")) {
            (Err(error), Some(expected)) => {
                let expected = expected.as_str().unwrap().replace("<ROOT>", &root_text);
                if error.to_string() != expected {
                    failures.push(format!(
                        "{name}: 报错不符\n  Pi:  {expected}\n  ahx: {error}"
                    ));
                }
            }
            (Ok(output), None) => {
                if output.content != case["content"].as_str().unwrap() {
                    failures.push(format!(
                        "{name}: 结果文本不符\n  Pi:  {}\n  ahx: {}",
                        case["content"], output.content
                    ));
                }
                if output.details.is_some() != !case["details"].is_null() {
                    failures.push(format!("{name}: details 不符"));
                }
            }
            _ => failures.push(format!("{name}: 成功与失败不一致：{result:?}")),
        }
        for (file, expected) in case["after"].as_object().unwrap() {
            let actual = std::fs::read(root.path().join(file)).unwrap();
            if actual != expected.as_str().unwrap().as_bytes() {
                failures.push(format!("{name}: {file} 内容不符"));
            }
        }
        for entry in case["tree"].as_array().unwrap() {
            let path = root.path().join(entry.as_str().unwrap());
            if !path.exists() {
                failures.push(format!("{name}: 缺少 {}", path.display()));
            }
        }
    }

    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[tokio::test]
async fn workspace_tools_can_read_and_write_project_prompt_files() {
    let root = tempdir().unwrap();
    std::fs::create_dir(root.path().join(".ahx")).unwrap();
    let prompt = root.path().join(".ahx/SYSTEM.md");
    std::fs::write(&prompt, "project prompt").unwrap();
    let registry = registry(root.path());

    let listing = registry
        .get("ls")
        .unwrap()
        .execute(json!({}), context())
        .await
        .unwrap();
    assert!(listing.content.contains(".ahx/"));

    let read = registry
        .get("read")
        .unwrap()
        .execute(json!({"path": ".ahx/SYSTEM.md"}), context())
        .await
        .unwrap();
    assert_eq!(read.content, "project prompt");

    registry
        .get("write")
        .unwrap()
        .execute(
            json!({"path": ".ahx/SYSTEM.md", "content": "updated"}),
            context(),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(prompt).unwrap(), "updated");
}

#[tokio::test]
async fn read_matches_pi_schema_and_text_pagination() {
    const TOTAL_LINES: usize = 3_000;
    let root = tempdir().unwrap();
    let lines = (1..=TOTAL_LINES)
        .map(|line| format!("line {line:04}"))
        .collect::<Vec<_>>();
    std::fs::write(root.path().join("lines.txt"), lines.join("\n") + "\n").unwrap();
    let registry = registry(root.path());
    let definition = registry
        .definitions()
        .iter()
        .find(|definition| definition.name == "read")
        .unwrap();
    assert_eq!(
        definition.description,
        "Read the contents of a file. Supports text files and images (jpg, png, gif, webp, bmp). Images are sent as attachments. For text files, output is truncated to 2000 lines or 50KB (whichever is hit first). Use offset/limit for large files. When you need the full file, continue with offset until complete."
    );
    assert_eq!(
        definition.parameters,
        json!({
            "type": "object",
            "properties": {
                "path": {"type":"string", "description":"Path to the file to read (relative or absolute)"},
                "offset": {"type":"number", "description":"Line number to start reading from (1-indexed)"},
                "limit": {"type":"number", "description":"Maximum number of lines to read"}
            },
            "required": ["path"]
        })
    );

    let first = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":"lines.txt"}), context())
        .await
        .unwrap();
    assert!(first.content.starts_with("line 0001\nline 0002\n"));
    assert!(
        first
            .content
            .ends_with("[Showing lines 1-2000 of 3001. Use offset=2001 to continue.]")
    );
    let truncation = &first.details.as_ref().unwrap()["truncation"];
    assert_eq!(truncation["truncatedBy"], "lines");
    assert_eq!(truncation["totalLines"], 3000);
    assert_eq!(truncation["totalBytes"], 30000);
    assert_eq!(truncation["outputLines"], 2000);
    assert_eq!(truncation["outputBytes"], 19999);
    assert_eq!(truncation["firstLineExceedsLimit"], false);

    let second = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":"lines.txt", "offset":2001}), context())
        .await
        .unwrap();
    assert!(second.content.starts_with("line 2001\n"));
    assert!(second.content.ends_with("line 3000\n"));
    assert!(second.details.is_none());

    let beyond_end = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":"lines.txt", "offset":3002}), context())
        .await
        .unwrap_err();
    assert_eq!(
        beyond_end.to_string(),
        "Offset 3002 is beyond end of file (3001 lines total)"
    );
}

#[tokio::test]
async fn read_matches_pi_long_lines_offsets_unicode_and_crlf() {
    let root = tempdir().unwrap();
    std::fs::write(
        root.path().join("long.txt"),
        "x".repeat(60 * 1024) + "\nsecond\n",
    )
    .unwrap();
    std::fs::write(root.path().join("unicode.txt"), "甲乙\n你好🌍\n尾\n").unwrap();
    std::fs::write(root.path().join("crlf.txt"), "first\r\n中文\r\nlast\r\n").unwrap();
    let registry = registry(root.path());

    let long = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":"long.txt"}), context())
        .await
        .unwrap();
    assert_eq!(
        long.content,
        "[Line 1 is 60.0KB, exceeds 50.0KB limit. Use bash: sed -n '1p' long.txt | head -c 51200]"
    );
    assert_eq!(
        long.details.as_ref().unwrap()["truncation"]["firstLineExceedsLimit"],
        true
    );

    let offset = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":"long.txt", "offset":4}), context())
        .await;
    assert!(offset.is_err());
    assert!(
        offset
            .unwrap_err()
            .to_string()
            .contains("Offset 4 is beyond end of file")
    );

    for (path, expected) in [
        ("unicode.txt", "甲乙\n你好🌍\n尾\n"),
        ("crlf.txt", "first\r\n中文\r\nlast\r\n"),
    ] {
        let result = registry
            .get("read")
            .unwrap()
            .execute(json!({"path":path}), context())
            .await
            .unwrap();
        assert_eq!(result.content, expected);
        assert!(result.details.is_none());
    }
}

#[tokio::test]
async fn read_truncates_at_pi_byte_limit_on_line_boundaries() {
    let root = tempdir().unwrap();
    let first = "a".repeat(20_000);
    let second = "中".repeat(12_000);
    let text = format!("{first}\n{second}\ntail\n");
    std::fs::write(root.path().join("bytes.txt"), text).unwrap();
    let result = registry(root.path())
        .get("read")
        .unwrap()
        .execute(json!({"path":"bytes.txt"}), context())
        .await
        .unwrap();

    assert!(result.content.starts_with(&first));
    assert!(
        result
            .content
            .ends_with("[Showing lines 1-1 of 4 (50.0KB limit). Use offset=2 to continue.]")
    );
    assert_eq!(
        result.details.as_ref().unwrap()["truncation"],
        json!({
            "content": first,
            "truncated": true,
            "truncatedBy": "bytes",
            "totalLines": 3,
            "totalBytes": 56007,
            "outputLines": 1,
            "outputBytes": 20000,
            "lastLinePartial": false,
            "firstLineExceedsLimit": false,
            "maxLines": 2000,
            "maxBytes": 51200
        })
    );
}

#[tokio::test]
async fn read_errors_match_pi_file_errors() {
    let root = tempdir().unwrap();
    std::fs::create_dir(root.path().join("folder")).unwrap();
    let registry = registry(root.path());

    let missing = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":"missing.txt"}), context())
        .await
        .unwrap_err();
    assert_eq!(
        missing.to_string(),
        format!(
            "ENOENT: no such file or directory, access '{}/missing.txt'",
            root.path().display()
        )
    );

    let directory = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":"folder"}), context())
        .await
        .unwrap_err();
    assert_eq!(
        directory.to_string(),
        "EISDIR: illegal operation on a directory, read"
    );
}

#[tokio::test]
async fn read_reports_images_as_unsupported() {
    let root = tempdir().unwrap();
    std::fs::write(
        root.path().join("image.png"),
        [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'],
    )
    .unwrap();
    let error = registry(root.path())
        .get("read")
        .unwrap()
        .execute(json!({"path":"image.png"}), context())
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "image files are not supported by ahx read"
    );
}

#[tokio::test]
async fn read_returns_file_text_and_a_continuation_hint() {
    let root = tempdir().unwrap();
    let text = "whole line\nsecond line\n";
    std::fs::write(root.path().join("large.txt"), text).unwrap();
    let registry = registry(root.path());

    let first = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":"large.txt"}), context())
        .await
        .unwrap();
    assert_eq!(first.content, text);
    assert!(first.details.is_none());

    let second = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":"large.txt", "offset":1}), context())
        .await
        .unwrap();
    assert_eq!(second.content, text);
    assert!(second.details.is_none());
}

#[tokio::test]
async fn ls_returns_entries_and_marks_truncation_in_text() {
    let root = tempdir().unwrap();
    for index in 0..257 {
        std::fs::write(root.path().join(format!("entry-{index:03}")), "").unwrap();
    }
    let registry = registry(root.path());

    let result = registry
        .get("ls")
        .unwrap()
        .execute(json!({}), context())
        .await
        .unwrap();
    assert_eq!(result.details.as_ref().unwrap()["truncated"], true);
    assert!(result.details.as_ref().unwrap().get("entries").is_none());
    assert!(
        result
            .content
            .ends_with("[Listing truncated after 256 entries.]")
    );
}

#[tokio::test]
async fn grep_formats_matches_and_reports_empty_or_truncated_results() {
    let root = tempdir().unwrap();
    std::fs::create_dir(root.path().join("src")).unwrap();
    std::fs::write(root.path().join("src/lib.rs"), "hit one\nmiss\nhit two\n").unwrap();
    let registry = registry(root.path());

    let result = registry
        .get("grep")
        .unwrap()
        .execute(
            json!({"path":"src", "query":"hit", "max_results":1}),
            context(),
        )
        .await
        .unwrap();
    assert!(result.content.starts_with("src/lib.rs:1: hit one"));
    assert!(result.content.contains("[Search results truncated;"));
    assert_eq!(result.details.as_ref().unwrap()["truncated"], true);
    assert!(result.details.as_ref().unwrap().get("matches").is_none());

    let empty = registry
        .get("grep")
        .unwrap()
        .execute(json!({"path":"src", "query":"absent"}), context())
        .await
        .unwrap();
    assert_eq!(empty.content, "No matches found.");
}

#[tokio::test]
async fn ls_formats_directories_with_a_slash() {
    let root = tempdir().unwrap();
    std::fs::create_dir(root.path().join("folder")).unwrap();
    std::fs::write(root.path().join("file.txt"), "").unwrap();
    let registry = registry(root.path());

    let result = registry
        .get("ls")
        .unwrap()
        .execute(json!({}), context())
        .await
        .unwrap();
    assert_eq!(result.content, "file.txt\nfolder/");
}

#[tokio::test]
async fn workspace_tools_accept_absolute_and_symlink_paths() {
    let root = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, "secret").unwrap();
    let registry = registry(root.path());

    let absolute = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":secret}), context())
        .await
        .unwrap();
    assert_eq!(absolute.content, "secret");

    let output = registry
        .get("write")
        .unwrap()
        .execute(
            json!({"path":outside.path().join("nested/out.txt"), "content":"outside"}),
            context(),
        )
        .await
        .unwrap();
    assert_eq!(
        output.content,
        format!(
            "Successfully wrote to {}/nested/out.txt",
            outside.path().display()
        )
    );
    assert_eq!(
        std::fs::read_to_string(outside.path().join("nested/out.txt")).unwrap(),
        "outside"
    );

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();
        let linked = registry
            .get("read")
            .unwrap()
            .execute(json!({"path":"link/secret.txt"}), context())
            .await
            .unwrap();
        assert_eq!(linked.content, "secret");
    }
}

fn context() -> ahx_core::ToolContext {
    ahx_core::ToolContext::new(ahx_core::SessionId::new_v4(), std::env::temp_dir())
}
