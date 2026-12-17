//! 出错退出：只打印报错与原因链，不带栈回溯，退出码 1；参数错误仍由 clap 以退出码 2 处理。

use std::process::{Command, Output, Stdio};

// 在进入全屏之前就会失败的启动：不需要终端，也不会连接模型。
fn ahx(args: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_ahx"))
        .args([
            "--base-url",
            "http://127.0.0.1:1/v1",
            "--model",
            "m",
            "--api-key",
            "k",
        ])
        .arg("--workspace")
        .arg(workspace.path())
        .args(args)
        .arg("probe")
        // 隔离用户的 ~/.ahx 与 AHX_* 变量，并强制打开回溯，确认输出里仍然没有它。
        .env_clear()
        .env("HOME", home.path())
        .env("AHX_HOME", home.path())
        .env("RUST_BACKTRACE", "1")
        .env("RUST_LIB_BACKTRACE", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn startup_error_prints_without_backtrace() {
    let output = ahx(&["--tools", "nope"]);
    let text = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(text.contains("--tools：未知工具 'nope'"), "{text}");
    assert!(!text.to_lowercase().contains("backtrace"), "{text}");
}

#[test]
fn error_chain_keeps_context_and_cause_without_backtrace() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("settings.json");
    std::fs::write(&config, r#"{"model": [}"#).unwrap();
    let output = ahx(&["--config", config.to_str().unwrap()]);
    let text = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    // 外层说明和底层原因写在同一条里，同界面中的 {error:#}；不是 Debug 格式的 "Caused by"。
    assert!(text.contains("解析设置文件"), "{text}");
    assert!(text.contains("expected value"), "{text}");
    assert!(!text.contains("Caused by"), "{text}");
    assert!(!text.to_lowercase().contains("backtrace"), "{text}");
}

#[test]
fn argument_errors_still_exit_with_two() {
    let output = ahx(&["--no-such-flag"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
}
