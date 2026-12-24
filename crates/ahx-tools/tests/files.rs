use ahx_core::{SessionId, ToolRegistry};
use ahx_tools::{FileRules, FileTools, Revision};
use serde_json::json;
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use tempfile::tempdir;

fn registry(root: &std::path::Path) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry
        .register_tools(FileTools::new(root, None).unwrap().tools())
        .unwrap();
    registry
}

#[test]
fn offers_six_tools_named_like_pi() {
    let root = tempdir().unwrap();
    let registry = registry(root.path());
    assert_eq!(
        registry.names(),
        ["ls", "read", "grep", "write", "edit", "find"]
    );
    let offered: Vec<_> = registry
        .definitions()
        .iter()
        .map(|def| def.name.as_str())
        .collect();
    assert_eq!(offered, ["ls", "read", "grep", "write", "edit", "find"]);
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

/// 覆盖文本文件时，结果里带上改了哪里，给界面显示；写法同 edit。
#[tokio::test]
async fn overwriting_a_text_file_tells_what_changed() {
    let root = tempdir().unwrap();
    let registry = registry(root.path());
    let numbered = |lines: std::ops::Range<usize>| -> String {
        lines.map(|line| format!("line {line}\n")).collect()
    };
    let long = numbered(1..21)
        .replace("line 3\n", "")
        .replace("line 17", "LINE 17");
    for (before, after, expected) in [
        (
            Some("a\nb\nc\n"),
            "a\nx\nc\nd\n",
            Some(" 1 a\n-2 b\n+2 x\n 3 c\n+4 d"),
        ),
        (Some("same\n"), "same\n", Some("")),
        (Some(""), "a\n", Some("+1 a")),
        // 只换了换行风格、去掉 BOM，不算改了内容。
        (
            Some("\u{feff}a\r\nb\r\n"),
            "a\nc\n",
            Some(" 1 a\n-2 b\n+2 c"),
        ),
        (
            Some(numbered(1..21).as_str()),
            long.as_str(),
            Some(
                "  1 line 1\n  2 line 2\n- 3 line 3\n  4 line 4\n  5 line 5\n  6 line 6\n  7 line 7\n    \
                 ...\n 13 line 13\n 14 line 14\n 15 line 15\n 16 line 16\n-17 line 17\n+16 LINE 17\n \
                 18 line 18\n 19 line 19\n 20 line 20",
            ),
        ),
        (None, "new\n", None),
        // 换掉的太多。
        (
            Some(numbered(0..1500).as_str()),
            &numbered(2000..3500),
            None,
        ),
    ] {
        let path = root.path().join("file.txt");
        match before {
            Some(text) => std::fs::write(&path, text).unwrap(),
            None => std::fs::remove_file(&path).unwrap(),
        }
        let input = json!({"path": "file.txt", "content": after});
        let output = registry.get("write").unwrap().execute(input, context());
        let details = output.await.unwrap().details;
        let expected = expected.map(|diff| json!({ "diff": diff }));
        assert_eq!(details, expected, "{after:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), after);
    }

    // 不是文本、不是普通文件，都照常写。
    std::fs::write(root.path().join("binary"), [0xff, 0x00, 0xfe]).unwrap();
    for path in ["binary", "/dev/null"] {
        let input = json!({"path": path, "content": "text"});
        let output = registry.get("write").unwrap().execute(input, context());
        assert_eq!(output.await.unwrap().details, None, "{path}");
    }
}

/// 期望值来自 Pi 1.9.0 的 write 工具（`tests/fixtures/pi_write.json`，由 Node 生成）。
/// 覆盖时带的 `details` 是有意不同的地方，由上面的测试检查。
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
async fn read_returns_images_as_attachments() {
    let root = tempdir().unwrap();
    std::fs::write(
        root.path().join("image.png"),
        [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'],
    )
    .unwrap();
    let output = registry(root.path())
        .get("read")
        .unwrap()
        .execute(json!({"path":"image.png"}), context())
        .await
        .unwrap();
    assert_eq!(output.content, "Read image file [image/png]");
    assert_eq!(output.images.len(), 1);
    assert_eq!(output.images[0].mime_type, "image/png");
    assert!(!output.images[0].data.is_empty());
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

/// 夹具树：隐藏文件、被 .gitignore 忽略的文件、二进制文件、长行、中文与 .git 目录。
fn search_tree(root: &std::path::Path) {
    let files: &[(&str, &str)] = &[
        (".gitignore", "ignored.txt\n"),
        ("a.txt", "needle here\nsecond needle line\n"),
        ("src/b.ts", "NEEDLE upper\nneedle lower\n"),
        (".hidden/c.txt", "needle in hidden\n"),
        ("ignored.txt", "ignored needle\n"),
        ("中文.txt", "needle中文行\n中文needle\n"),
        ("sub/deep/d.md", "no match\n"),
        (".git/x/g.txt", "needle in git dir\n"),
        ("empty.txt", ""),
    ];
    for (name, text) in files {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    std::fs::write(
        root.join("long.txt"),
        format!("needle {}\n", "x".repeat(600)),
    )
    .unwrap();
    std::fs::write(root.join("bin.dat"), b"bin\0needle\n").unwrap();
    std::fs::create_dir_all(root.join("emptydir")).unwrap();
}

fn search_checksum(text: &str) -> u64 {
    text.bytes()
        .fold(0u32, |sum, byte| sum.wrapping_add(u32::from(byte))) as u64
}

fn search_digest(text: &str) -> serde_json::Value {
    let chars: Vec<char> = text.chars().collect();
    let head: String = chars.iter().take(160).collect();
    let tail: String = chars
        .iter()
        .rev()
        .take(160)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    json!({
        "length": text.len(),
        "checksum": search_checksum(text),
        "head": head,
        "tail": tail,
    })
}

/// 拆出正文与末尾提示；grep/find 的正文行排序后再比（rg/fd 顺序不稳定）。
fn split_search_output(text: &str, sort_lines: bool) -> (serde_json::Value, String) {
    let mut body = text;
    let mut notices = String::new();
    if text.ends_with(']')
        && let Some(marker) = text.rfind("\n\n[")
    {
        body = &text[..marker];
        notices = text[marker + 2..].to_owned();
    }
    let owned;
    if sort_lines {
        let mut lines: Vec<&str> = body.split('\n').collect();
        lines.sort_unstable();
        owned = lines.join("\n");
        body = &owned;
    }
    (search_digest(body), notices)
}

fn normalize_search_details(details: &serde_json::Value) -> serde_json::Value {
    let mut details = details.clone();
    if let Some(truncation) = details.get_mut("truncation")
        && let Some(content) = truncation
            .get("content")
            .and_then(serde_json::Value::as_str)
    {
        truncation["content"] = search_digest(content);
    }
    details
}

/// 期望值来自 Pi 1.9.0 的 ls/grep/find（`tests/fixtures/pi_search.json`，由 Node 生成）。
#[tokio::test]
async fn search_tools_match_pi_fixture() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/pi_search.json")).unwrap();
    let root = tempdir().unwrap();
    search_tree(root.path());
    let registry = registry(root.path());

    for tool in ["ls", "grep", "find"] {
        let definition = registry
            .definitions()
            .iter()
            .find(|definition| definition.name == tool)
            .unwrap();
        assert_eq!(
            json!({
                "name": definition.name,
                "description": definition.description,
                "parameters": definition.parameters,
            }),
            fixture["schema"][tool],
            "{tool} 的 schema 与 Pi 不一致"
        );
    }

    let mut failures = Vec::new();
    for case in fixture["cases"].as_array().unwrap() {
        let tool = case["tool"].as_str().unwrap();
        let name = format!("{tool}/{}", case["name"].as_str().unwrap());
        let result = registry
            .get(tool)
            .unwrap()
            .execute(case["input"].clone(), context())
            .await;
        match (&result, case.get("error")) {
            (Err(error), Some(expected)) => {
                let expected = expected
                    .as_str()
                    .unwrap()
                    .replace("<ROOT>", &root.path().display().to_string());
                if error.to_string() != expected {
                    failures.push(format!(
                        "{name}: 报错不符\n  Pi:  {expected}\n  ahx: {error}"
                    ));
                }
            }
            (Ok(output), None) => {
                let (body, notices) = split_search_output(&output.content, tool != "ls");
                if body != case["output"]["body"] {
                    failures.push(format!(
                        "{name}: 正文不符\n  Pi:  {}\n  ahx: {body}",
                        case["output"]["body"]
                    ));
                }
                if notices != case["output"]["notices"].as_str().unwrap() {
                    failures.push(format!(
                        "{name}: 提示不符\n  Pi:  {}\n  ahx: {notices}",
                        case["output"]["notices"]
                    ));
                }
                let actual = output.details.as_ref().map(normalize_search_details);
                let expected = match case["details"] {
                    serde_json::Value::Null => None,
                    ref value => Some(value.clone()),
                };
                if actual != expected {
                    failures.push(format!(
                        "{name}: details 不符\n  Pi:  {}\n  ahx: {}",
                        case["details"],
                        serde_json::to_string(&actual).unwrap_or_default()
                    ));
                }
            }
            _ => failures.push(format!("{name}: 成功与失败不一致：{result:?}")),
        }
    }

    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[tokio::test]
async fn ls_marks_entry_limit_in_text_and_details() {
    let root = tempdir().unwrap();
    for name in ["a", "b", "c", "d"] {
        std::fs::write(root.path().join(name), "").unwrap();
    }
    let result = registry(root.path())
        .get("ls")
        .unwrap()
        .execute(json!({"limit":2}), context())
        .await
        .unwrap();
    assert_eq!(
        result.content,
        "a\nb\n\n[2 entries limit reached. Use limit=4 for more]"
    );
    assert_eq!(result.details.as_ref().unwrap()["entryLimitReached"], 2);

    let all = registry(root.path())
        .get("ls")
        .unwrap()
        .execute(json!({}), context())
        .await
        .unwrap();
    assert_eq!(all.content, "a\nb\nc\nd");
    assert!(all.details.is_none());
}

#[tokio::test]
async fn find_reports_result_limit_with_sorted_results() {
    let root = tempdir().unwrap();
    for name in ["a.ts", "b.ts", "c.ts"] {
        std::fs::write(root.path().join(name), "").unwrap();
    }
    let result = registry(root.path())
        .get("find")
        .unwrap()
        .execute(json!({"pattern":"*.ts", "limit":2}), context())
        .await
        .unwrap();
    assert_eq!(
        result.content,
        "a.ts\nb.ts\n\n[2 results limit reached. Use limit=4 for more, or refine pattern]"
    );
    assert_eq!(result.details.as_ref().unwrap()["resultLimitReached"], 2);

    let none = registry(root.path())
        .get("find")
        .unwrap()
        .execute(json!({"pattern":"*.zzz"}), context())
        .await
        .unwrap();
    assert_eq!(none.content, "No files found matching pattern");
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

/// 管着名叫 `kept.md` 的文件：不能是空的，写进去时末尾多一行。问过它什么都记下来。
#[derive(Default)]
struct Kept(Mutex<Vec<String>>);

impl Kept {
    fn asked(&self, session: SessionId, path: &Path, what: String) -> bool {
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(path.is_absolute() && session == SessionId::max());
        self.0.lock().unwrap().push(format!("{name} {what}"));
        name == "kept.md"
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

impl FileRules for Kept {
    fn on_read(&self, session: SessionId, path: &Path, text: Option<&str>) -> Option<String> {
        let kept = self.asked(session, path, format!("{text:?}"));
        kept.then(|| "Read with care.".into())
    }

    fn on_write(
        &self,
        session: SessionId,
        path: &Path,
        text: &str,
        whole: bool,
    ) -> Result<Option<Revision>, String> {
        if !self.asked(session, path, format!("{text:?} {whole}")) {
            return Ok(None);
        }
        if text.is_empty() {
            return Err("It cannot be empty".into());
        }
        Ok(Some(Revision {
            text: format!("{text}kept\n"),
            remark: Some("One line was added.".into()),
        }))
    }
}

#[tokio::test]
async fn rules_see_what_is_read_and_change_what_is_written() {
    let root = tempdir().unwrap();
    let kept = Arc::new(Kept::default());
    let files = FileTools::new(root.path(), Some(Arc::clone(&kept) as _)).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register_tools(files.tools()).unwrap();
    let context = || ahx_core::ToolContext::new(SessionId::max(), root.path().to_path_buf());
    let run = async |name: &str, input| registry.get(name).unwrap().execute(input, context()).await;
    let on_disk = |path: &str| std::fs::read_to_string(root.path().join(path)).unwrap();

    let input = json!({"path":"kept.md", "content":"one\ntwo\n"});
    let written = run("write", input).await.unwrap();
    assert_eq!(
        written.content,
        "Successfully wrote to kept.md\n\n[One line was added.]"
    );
    assert_eq!(on_disk("kept.md"), "one\ntwo\nkept\n");
    assert_eq!(kept.take(), [r#"kept.md "one\ntwo\n" true"#]);

    let read = run("read", json!({"path":"kept.md"})).await.unwrap();
    assert_eq!(read.content, "one\ntwo\nkept\n\n\n[Read with care.]");
    for part in [
        json!({"path":"kept.md", "limit":1}),
        json!({"path":"kept.md", "offset":2}),
    ] {
        let read = run("read", part).await.unwrap();
        assert!(read.content.ends_with("\n\n[Read with care.]"));
    }
    let seen = [
        r#"kept.md Some("one\ntwo\nkept\n")"#,
        "kept.md None",
        "kept.md None",
    ];
    assert_eq!(kept.take(), seen);

    // 改动里只有模型改的；它看到的行数不受影响。
    let edits = json!([{"oldText":"one", "newText":"ONE"}]);
    let edited = run("edit", json!({"path":"kept.md", "edits":edits}))
        .await
        .unwrap();
    assert!(
        edited
            .content
            .ends_with("in kept.md.\n\n[One line was added.]")
    );
    let diff = edited.details.unwrap()["diff"].as_str().unwrap().to_owned();
    assert!(diff.contains("ONE") && !diff.contains("+4"), "{diff}");
    assert_eq!(on_disk("kept.md"), "ONE\ntwo\nkept\nkept\n");
    assert_eq!(kept.take(), [r#"kept.md "ONE\ntwo\nkept\n" false"#]);

    // 整个覆盖时，和真正写进去的比。
    let input = json!({"path":"kept.md", "content":"ONE\ntwo\n"});
    let diff = run("write", input).await.unwrap().details.unwrap()["diff"].clone();
    assert_eq!(diff, " 1 ONE\n 2 two\n 3 kept\n-4 kept");

    for path in ["kept.md", "new/kept.md"] {
        let refused = run("write", json!({"path":path, "content":""})).await;
        assert_eq!(refused.unwrap_err().to_string(), "It cannot be empty");
    }
    assert_eq!(on_disk("kept.md"), "ONE\ntwo\nkept\n");
    assert!(!root.path().join("new").exists());

    let input = json!({"path":"other.md", "content":""});
    let written = run("write", input).await.unwrap();
    assert_eq!(written.content, "Successfully wrote to other.md");
    let read = run("read", json!({"path":"other.md"})).await.unwrap();
    assert_eq!(read.content, "");
}

fn context() -> ahx_core::ToolContext {
    ahx_core::ToolContext::new(ahx_core::SessionId::new_v4(), std::env::temp_dir())
}
