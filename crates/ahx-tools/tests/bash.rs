//! bash 工具的回归测试；期望值来自 Pi 1.9.0（`tests/fixtures/pi_bash.json`，由 Node 生成）。

use ahx_core::{SessionId, ToolContext, ToolRegistry, async_trait};
use ahx_tools::{CommandRules, Shell};
use serde_json::{Value, json};
use std::{path::Path, process::Command, sync::Arc, time::Duration};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

fn registry(shell_path: Option<&Path>, prefix: Option<&str>) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry
        .register_tools(
            Shell::new(shell_path.map(Path::to_path_buf), prefix.map(str::to_owned)).tools(),
        )
        .unwrap();
    registry
}

fn context(root: &Path, cancellation: CancellationToken) -> ToolContext {
    ToolContext::with_cancellation(SessionId::new_v4(), root.to_path_buf(), cancellation)
}

fn checksum(text: &str) -> u64 {
    text.bytes()
        .fold(0u32, |sum, byte| sum.wrapping_add(u32::from(byte))) as u64
}

/// 夹具里的内容摘要：长度、校验和、首尾片段。
fn digest(text: &str) -> Value {
    let charset: Vec<char> = text.chars().collect();
    let head: String = charset.iter().take(120).collect();
    let tail: String = charset
        .iter()
        .rev()
        .take(200)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    json!({
        "length": text.len(),
        "checksum": checksum(text),
        "head": head,
        "tail": tail,
    })
}

fn normalize(text: &str, root: &Path, log: Option<&str>) -> String {
    let mut text = text.replace(&root.display().to_string(), "<ROOT>");
    if let Some(log) = log {
        text = text.replace(log, "<LOG>");
    }
    text
}

/// 把实际 details 压成夹具形状：截断内容换成摘要，临时文件路径换成占位符。
fn normalize_details(details: &Value, log: Option<&str>) -> Value {
    let mut details = details.clone();
    if let Some(truncation) = details.get_mut("truncation")
        && let Some(content) = truncation.get("content").and_then(Value::as_str)
    {
        truncation["content"] = digest(content);
    }
    if let (Some(path), Some(log)) = (details.get("fullOutputPath").cloned(), log)
        && path.as_str() == Some(log)
    {
        details["fullOutputPath"] = json!("<LOG>");
    }
    details
}

fn temp_log(details: Option<&Value>) -> Option<String> {
    details
        .and_then(|details| details.get("fullOutputPath"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

#[tokio::test]
async fn bash_matches_pi_fixture() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/pi_bash.json")).unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    assert!(cases.len() >= 18);

    let probe = registry(None, None);
    let definition = probe
        .definitions()
        .iter()
        .find(|definition| definition.name == "bash")
        .unwrap();
    assert_eq!(
        json!({
            "name": definition.name,
            "description": definition.description,
            "parameters": definition.parameters,
        }),
        fixture["schema"],
        "bash 的 schema 与 Pi 不一致"
    );

    let mut failures = Vec::new();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let root = tempdir().unwrap();
        let registry = registry(None, case["prefix"].as_str());
        let tool = registry.get("bash").unwrap();
        let input = match case.get("timeout").and_then(Value::as_f64) {
            Some(timeout) => json!({"command": case["command"], "timeout": timeout}),
            None => json!({"command": case["command"]}),
        };
        let result = tool
            .execute(input, context(root.path(), CancellationToken::new()))
            .await;

        match (&result, case.get("error"), case["isError"].as_bool()) {
            (Err(error), Some(expected), _) => {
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
            (Err(error), None, Some(true)) => {
                let log: Option<&str> = None;
                let actual = digest(&normalize(&error.to_string(), root.path(), log));
                if actual != case["output"] {
                    failures.push(format!(
                        "{name}: 失败文本不符\n  Pi:  {}\n  ahx: {actual}",
                        case["output"]
                    ));
                }
            }
            (Ok(output), None, _) => {
                let log = temp_log(output.details.as_ref());
                let actual = digest(&normalize(&output.content, root.path(), log.as_deref()));
                if actual != case["output"] {
                    failures.push(format!(
                        "{name}: 输出不符\n  Pi:  {}\n  ahx: {actual}",
                        case["output"]
                    ));
                }
                let actual_details = output
                    .details
                    .as_ref()
                    .map(|details| normalize_details(details, log.as_deref()));
                let expected_details = match case["details"] {
                    Value::Null => None,
                    ref value => Some(value.clone()),
                };
                if actual_details != expected_details {
                    failures.push(format!(
                        "{name}: details 不符\n  Pi:  {}\n  ahx: {}",
                        case["details"],
                        serde_json::to_string(&actual_details).unwrap_or_default()
                    ));
                }
                if let Some(expected_bytes) = case["fullOutputBytes"].as_u64() {
                    let size = log
                        .as_deref()
                        .and_then(|path| std::fs::metadata(path).ok())
                        .map(|metadata| metadata.len());
                    if size != Some(expected_bytes) {
                        failures.push(format!(
                            "{name}: 临时全文大小 {size:?}，期望 {expected_bytes}"
                        ));
                    }
                }
                if let Some(path) = log {
                    let _ = std::fs::remove_file(path);
                }
            }
            _ => failures.push(format!("{name}: 成功与失败不一致：{result:?}")),
        }
    }

    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[tokio::test]
async fn user_commands_share_the_prefix_and_stream_output() {
    let root = tempdir().unwrap();
    let mut streamed = String::new();
    let run = Shell::new(None, Some("word=hello".into()))
        .run(root.path(), "echo $word; exit 3", None, &mut |chunk| {
            streamed.push_str(chunk);
        })
        .await
        .unwrap();
    assert_eq!((run.output.trim(), run.exit_code), ("hello", Some(3)));
    assert_eq!(streamed, "hello\n");
}

#[tokio::test]
async fn merges_stdout_and_stderr() {
    let root = tempdir().unwrap();
    let registry = registry(None, None);
    let output = registry
        .get("bash")
        .unwrap()
        .execute(
            json!({"command": "echo out; echo err 1>&2; echo out2"}),
            context(root.path(), CancellationToken::new()),
        )
        .await
        .unwrap();
    let mut lines: Vec<&str> = output.content.lines().collect();
    lines.sort_unstable();
    assert_eq!(lines, ["err", "out", "out2"]);
    assert!(output.details.is_none());
}

#[cfg(unix)]
fn group_alive(pgid: u32) -> bool {
    Command::new("sh")
        .arg("-c")
        .arg(format!("kill -0 -{pgid} 2>/dev/null"))
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(unix)]
async fn wait_for_group_exit(pgid: u32) -> bool {
    for _ in 0..40 {
        if !group_alive(pgid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[cfg(unix)]
fn wait_for_pgid_file(path: &Path) -> u32 {
    for _ in 0..100 {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(pgid) = text.trim().parse()
        {
            return pgid;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("命令没有写出 pgid");
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_kills_the_process_group() {
    let root = tempdir().unwrap();
    let pgid_file = root.path().join("pgid");
    let cancellation = CancellationToken::new();
    let registry = registry(None, None);
    let command = format!("echo $$ > {}; sleep 30", pgid_file.display());
    let token = cancellation.clone();
    let working = root.path().to_path_buf();
    let handle = tokio::spawn(async move {
        registry
            .get("bash")
            .unwrap()
            .execute(json!({"command": command}), context(&working, token))
            .await
    });
    let pgid = tokio::task::spawn_blocking({
        let pgid_file = pgid_file.clone();
        move || wait_for_pgid_file(&pgid_file)
    })
    .await
    .unwrap();
    let started = std::time::Instant::now();
    cancellation.cancel();
    let result = handle.await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(2), "取消耗时过长");
    assert_eq!(result.unwrap_err().to_string(), "Command aborted");
    assert!(wait_for_group_exit(pgid).await, "进程组 {pgid} 仍在运行");
}

#[cfg(unix)]
#[tokio::test]
async fn timeout_kills_the_process_group() {
    let root = tempdir().unwrap();
    let pgid_file = root.path().join("pgid");
    let command = format!("echo $$ > {}; sleep 30", pgid_file.display());
    let started = std::time::Instant::now();
    let input = json!({"command": command, "timeout": 0.3});
    let registry = registry(None, None);
    let handle = tokio::spawn({
        let working = root.path().to_path_buf();
        async move {
            registry
                .get("bash")
                .unwrap()
                .execute(input, context(&working, CancellationToken::new()))
                .await
        }
    });
    let pgid = tokio::task::spawn_blocking({
        let pgid_file = pgid_file.clone();
        move || wait_for_pgid_file(&pgid_file)
    })
    .await
    .unwrap();
    let result = handle.await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "超时取消耗时过长"
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "Command timed out after 0.3 seconds"
    );
    assert!(wait_for_group_exit(pgid).await, "进程组 {pgid} 仍在运行");
}

/// `echo no` 不让执行，`echo wait` 一直不答复，别的执行完带上一句话。
struct Rules;

#[async_trait]
impl CommandRules for Rules {
    async fn before_run(&self, command: &str, _: &ToolContext) -> Result<Option<String>, String> {
        match command {
            "echo no" => Err("not this one".into()),
            "echo wait" => std::future::pending().await,
            _ => Ok(Some("said".into())),
        }
    }
}

#[tokio::test]
async fn commands_go_through_the_rules_first() {
    let root = tempdir().unwrap();
    let mut registry = ToolRegistry::new();
    let shell = Shell::default().with_rules(Some(Arc::new(Rules)));
    registry.register_tools(shell.tools()).unwrap();
    let bash = registry.get("bash").unwrap();
    let run = async |command: &str, cancellation: CancellationToken| {
        let context = context(root.path(), cancellation);
        let result = bash.execute(json!({"command":command}), context).await;
        result
            .map(|output| output.content)
            .map_err(|error| error.to_string())
    };

    let token = CancellationToken::new();
    assert_eq!(
        run("echo no", token.clone()).await,
        Err("not this one".into())
    );
    assert_eq!(
        run("echo yes", token.clone()).await,
        Ok("yes\n\n\n[said]".into())
    );
    let failed = run("exit 3", token.clone()).await.unwrap_err();
    assert!(failed.ends_with("exited with code 3\n\n[said]"), "{failed}");

    // 等答复的时候中断，马上结束。
    let (waited, ()) = tokio::join!(run("echo wait", token.clone()), async { token.cancel() });
    assert_eq!(waited, Err("Command aborted".into()));

    // 用户自己执行的不过这一道。
    let own = shell.run(root.path(), "echo no", None, &mut |_| {}).await;
    assert_eq!(own.unwrap().output, "no\n");
}
